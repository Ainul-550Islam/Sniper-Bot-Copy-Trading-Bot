//! Exit path for Module 2: manage TP/SL/trailing/max-hold on mirrored
//! positions, and sell when a whale we copied exits.
//!
//! [`sell_position`] is a free function so the background sweeper, the
//! mirrored-exit stage of the pipeline (`CopyBot::mirror_exit` in
//! `event.rs`) and the reconciler's auto-exit can call it with the
//! infrastructure they already hold. Every sell carries the hardened
//! deterministic exit id from [`crate::intent::exit_intent_id`] (position
//! id, mint, open time and the exact sell) and the unchanged `copy-exit-*`
//! label, and goes through the same executor / execution ledger /
//! write-ahead intent journal / ownership permit as before TASK 3.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use solana_sdk::pubkey::Pubkey;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use bot_core::error::{BotError, BotResult};
use bot_core::events::AppEvent;
use bot_core::maths;
use bot_core::models::{
    BotModule, ExecutionMode, Position, PositionSide, PositionStatus, Trade, TradeSource, Venue,
};
use bot_core::risk::{ExitRule, RiskEngine};
use bot_core::state::{PositionMark, Shared};

use solana_kit::consts::WSOL_MINT;
use solana_kit::execute::{exec_policy_from_config, ExecStatus, Executor};
use solana_kit::jupiter::{Jupiter, QuoteRequest};
use solana_kit::layout::LayoutStore;
use solana_kit::pump::{self, BondingCurveState, BuildOptions, CurveRefusal, PumpContext};
use solana_kit::rpc::Rpc;
use solana_kit::tokens::Wallet;
use solana_kit::tx::TxRequest;

use crate::intent::{exit_intent_id, exit_label, ExitRoute};

/// Sweep interval for mirrored positions.
const SWEEP_INTERVAL: Duration = Duration::from_secs(4);
/// Decimals of a pump.fun curve mint. This is a PROTOCOL invariant, not a
/// guess: every pump.fun mint is created with 6 decimals. A graduated token
/// routed through the aggregator is an arbitrary SPL mint and its decimals
/// are read from the chain instead (see `base_decimals_for`).
pub(crate) const PUMP_CURVE_DECIMALS: u8 = 6;

/// Outcome of a copy exit attempt; an ambiguous live broadcast must not be
/// represented as a settled sale or blindly retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitOutcome {
    /// No quantity was available to sell.
    Noop,
    /// A confirmed or non-live modeled exit was booked.
    Filled,
    /// A live broadcast may have landed; the position is unchanged locally.
    Ambiguous {
        /// Deterministic execution intent for reconciliation.
        intent_id: String,
        /// Broadcast signature, when available.
        signature: Option<String>,
    },
}

/// Background manager for the copy module's open positions.
pub struct ExitSweeper {
    state: Shared,
    rpc: Rpc,
    wallet: Arc<Wallet>,
    layouts: Arc<RwLock<LayoutStore>>,
    executor: Executor,
    risk: RiskEngine,
    jupiter: Jupiter,
    /// Write-ahead intent journal (§I crash point C); exits move money too.
    intents: Option<Arc<dyn bot_core::recovery::IntentSink>>,
    /// Distributed execution ownership (Prompt 3 §F); exits claim
    /// one key per position across rules and exit paths.
    ownership: Option<Arc<bot_core::ownership::OwnershipRegistry>>,
    /// Tenant context (PROMPT 4/10 §C): when present, every exit this
    /// sweeper sells is stamped with the tenant identity and the
    /// executor carries the tenant broadcast guard. `None` = operator
    /// mode, unchanged.
    tenant: Option<solana_kit::tenant_signing_context::TenantSigningContext>,
    /// Tenant fee-projection sink (batch 33): the sweeper's direct-curve exits
    /// record the acting tenant's assessed fee projection, like the mirror.
    fee_projection: Option<Arc<dyn crate::platform_fee::CopyFeeProjection>>,
    journal: Option<Arc<dyn crate::recovery::CopyStore>>,
    unresolved_latch: Arc<std::sync::atomic::AtomicBool>,
}

/// One journaled broadcast: the sink plus the pre-built intent record.
type Journal<'a> = Option<(
    &'a Arc<dyn bot_core::recovery::IntentSink>,
    bot_core::db::repo::IntentRecord,
)>;

impl ExitSweeper {
    /// Build a sweeper. The executor/risk/jupiter are created here so the
    /// sweeper is self-contained on its own task.
    pub async fn new(
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        layouts: Arc<RwLock<LayoutStore>>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        intents: Option<Arc<dyn bot_core::recovery::IntentSink>>,
        ownership: Option<Arc<bot_core::ownership::OwnershipRegistry>>,
    ) -> Self {
        let cfg = state.config_snapshot().await;
        let mut executor =
            Executor::new(rpc.clone(), wallet.clone(), exec_policy_from_config(&cfg))
                .with_fee_policy(solana_kit::execute::fee_policy_from_config(&cfg));
        // Landing router (`[landing]`), batch 16 — exits move money too.
        executor = solana_kit::execute::attach_landing(executor, &cfg);
        if let Some(reg) = &signers {
            executor = executor.with_signer_registry(Arc::clone(reg));
        }
        let risk = RiskEngine::new(state.clone());
        ExitSweeper {
            state,
            rpc,
            wallet,
            layouts,
            executor,
            risk,
            jupiter: Jupiter::new(),
            intents,
            ownership,
            tenant: None,
            fee_projection: None,
            journal: None,
            unresolved_latch: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Attach the tenant fee-projection sink (batch 33). Without it the
    /// sweeper records no fee projection; operator mode is unchanged.
    pub fn set_fee_projection(
        &mut self,
        projection: Option<Arc<dyn crate::platform_fee::CopyFeeProjection>>,
    ) {
        self.fee_projection = projection;
    }

    /// Replace the sweeper's Jupiter client (batch 35). The sweeper marks
    /// graduated positions and sells them through this client, so a scripted
    /// quote server can be injected for offline proof. Production default is
    /// unchanged (`Jupiter::new()`).
    pub fn set_jupiter(&mut self, jupiter: Jupiter) {
        self.jupiter = jupiter;
    }

    /// Attach the bot's journal and local safety latch. A standalone sweeper
    /// without a journal refuses live exits rather than assuming a clear scan.
    pub fn with_journal_guard(
        mut self,
        journal: Arc<dyn crate::recovery::CopyStore>,
        latch: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.journal = Some(journal);
        self.unresolved_latch = latch;
        self
    }

    /// Bind the sweeper to ONE tenant (PROMPT 4/10 §C): attach the final
    /// tenant broadcast guard to the sweeper's own executor and remember
    /// the identity for stamping. The guard's wallet must be this
    /// sweeper's wallet; on mismatch the sweeper is unusable (fail
    /// closed — the caller must not run it unguarded).
    pub fn with_tenant_context(
        mut self,
        guard: Arc<solana_kit::tenant_broadcast_guard::TenantBroadcastGuard>,
    ) -> BotResult<Self> {
        self.executor = self.executor.with_tenant_guard(Arc::clone(&guard))?;
        self.tenant = Some(guard.context().clone());
        Ok(self)
    }

    /// Run the sweeper until aborted.
    pub async fn run(&mut self) {
        info!("copy exit sweeper started");
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = self.state.wait_shutdown() => {
                    info!("copy exit sweeper stopping (shutdown)");
                    break;
                }
            }
            if let Err(e) = self.sweep_once().await {
                warn!(error = %e, "copy exit sweep failed");
                self.state
                    .record_error(BotModule::Copy, &format!("exit sweep: {e}"))
                    .await;
            }
            self.state.heartbeat(BotModule::Copy).await;
        }
    }

    /// One pass over every open copy position.
    pub async fn sweep_once(&mut self) -> BotResult<()> {
        let positions = self.state.open_positions_for(BotModule::Copy).await;
        if positions.is_empty() {
            return Ok(());
        }
        let kill = self.state.kill_switch();
        let cfg = self.state.config_snapshot().await;
        // Refresh the executor policy each pass (picks up mode/gate changes).
        self.executor.set_policy(exec_policy_from_config(&cfg));
        let fees = solana_kit::execute::fee_policy_from_config(&cfg);
        if *self.executor.fee_policy() != fees {
            self.executor.set_fee_policy(fees);
        }

        for mut position in positions {
            if !kill {
                match mark_price_sol(&self.rpc, &self.jupiter, &position.symbol).await {
                    Ok(mark) if mark.is_finite() && mark > 0.0 => {
                        // A035: `position` is a snapshot taken BEFORE the RPC
                        // round trip above. A mirrored fill, a partial exit or
                        // the reconciler may have rewritten it since. The mark
                        // is therefore written through a VERSION GUARD that
                        // compares and swaps under one lock, instead of
                        // upserting this whole stale clone over live state.
                        match self
                            .state
                            .mark_position_versioned(&position.id, position.version, mark)
                            .await
                        {
                            PositionMark::Applied(live) => {
                                position = live;
                                self.state
                                    .set_unrealized(BotModule::Copy, position.unrealised())
                                    .await;
                            }
                            PositionMark::Stale(live) => {
                                // The price observation is still valid, so
                                // rebase ONCE against the live version. Only
                                // the mark fields move; qty, cost and status
                                // stay whatever the other writer committed.
                                debug!(
                                    position = %position.id,
                                    expected_version = position.version,
                                    live_version = live.version,
                                    "copy mark rebased onto a newer position version"
                                );
                                let live_version = live.version;
                                match self
                                    .state
                                    .mark_position_versioned(&live.id, live_version, mark)
                                    .await
                                {
                                    PositionMark::Applied(fresh) => {
                                        position = fresh;
                                        self.state
                                            .set_unrealized(BotModule::Copy, position.unrealised())
                                            .await;
                                    }
                                    PositionMark::Stale(newer) => {
                                        // Two writers raced us twice: do not
                                        // fight them. Decide on the live
                                        // record, mark unchanged.
                                        position = newer;
                                    }
                                    PositionMark::Closed(closed) => {
                                        position = closed;
                                    }
                                    PositionMark::NotFound => continue,
                                    PositionMark::Invalid => {
                                        position = live;
                                    }
                                }
                            }
                            PositionMark::Closed(closed) => {
                                // Closed while we were fetching a price: a
                                // trailing mark on a closed record is
                                // meaningless and no exit may be attempted.
                                debug!(position = %closed.id, "copy position closed before mark; skipping");
                                continue;
                            }
                            PositionMark::NotFound => continue,
                            PositionMark::Invalid => {
                                debug!(symbol = %position.symbol, "non-positive mark, holding")
                            }
                        }
                    }
                    Ok(_) => debug!(symbol = %position.symbol, "non-positive mark, holding"),
                    Err(e) => debug!(symbol = %position.symbol, error = %e, "could not mark"),
                }
            }

            let decision = self.risk.check_exit(&position, position.last_mark).await;
            if !decision.should_exit {
                continue;
            }
            // A kill switch makes `execution_mode()` report Simulate, but
            // the protective-exit executor can still be configured Live.
            // Guard whichever path can actually submit a live exit.
            if self.executor.policy().mode == ExecutionMode::Live
                || self.state.execution_mode().await == ExecutionMode::Live
            {
                let journal_clear = if self
                    .unresolved_latch
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    false
                } else if let Some(store) = &self.journal {
                    let lookback = cfg.copy.recovery_lookback_hours.max(1);
                    match store
                        .events_since(Utc::now() - chrono::Duration::hours(lookback), 10_000)
                        .await
                    {
                        Some(events) if events.len() < 10_000 => !events.iter().any(|e| {
                            e.side == "sell"
                                && e.stage == "AMBIGUOUS"
                                && (e.position_id.as_deref() == Some(position.id.as_str())
                                    || e.position_id.is_none())
                        }),
                        _ => false,
                    }
                } else {
                    false
                };
                if !journal_clear {
                    warn!(position = %position.id, "copy exit journal incomplete or unresolved; sweep exit blocked");
                    self.state
                        .record_error(
                            BotModule::Copy,
                            "copy sweep exit blocked: journal incomplete or unresolved ambiguity",
                        )
                        .await;
                    continue;
                }
            }
            info!(
                symbol = %position.symbol,
                rule = ?decision.rule,
                reason = %decision.reason,
                "copy exit rule fired"
            );
            // One lease per position across sweeper, mirror and recovery exits.
            // A lease is not durable proof of a previous broadcast's outcome.
            let rule_str = decision.rule.map(|r| r.as_str()).unwrap_or("manual");
            let mut permit = match bot_core::ownership::Permit::acquire(
                self.ownership.as_deref(),
                crate::intent::exit_claim_id(&position.id),
                "exit",
                "copy",
                rule_str,
                &position.symbol,
            )
            .await
            {
                Ok(p) => p,
                Err(e) => {
                    warn!(
                        position = %position.id,
                        rule = rule_str,
                        error = %e,
                        "copy exit ownership unavailable — failing closed this round (retry next sweep)"
                    );
                    continue;
                }
            };
            if !permit.proceed() {
                debug!(position = %position.id, rule = rule_str, "copy exit owned by another replica — skipping");
                continue;
            }

            let result = sell_position(
                &self.state,
                &self.rpc,
                &self.jupiter,
                &self.wallet,
                &mut self.executor,
                self.tenant.as_ref(),
                self.fee_projection.as_ref(),
                &self.layouts,
                &self.risk,
                &position,
                decision.fraction,
                &decision.reason,
                decision.rule,
                self.intents.as_ref(),
                &mut permit,
            )
            .await;
            match result {
                Err(e) => {
                    // A pre-broadcast error releases; finished permits are no-ops.
                    permit.finish(false).await;
                    warn!(symbol = %position.symbol, error = %e, "copy exit sell failed");
                    self.state
                        .record_error(BotModule::Copy, &format!("exit {}: {e}", position.symbol))
                        .await;
                }
                Ok(ExitOutcome::Ambiguous {
                    intent_id,
                    signature,
                }) => {
                    // Journal the unresolved exit DURABLY. Two reasons, neither
                    // of which is "the only thing stopping a double sale":
                    // `sell_position` already refuses while the execution
                    // ledger holds a live exit for this wallet+mint, and the
                    // server rehydrates that ledger at startup.
                    // (1) Reconciliation reads the COPY JOURNAL, not the
                    // ledger, for `UnresolvedExit`. Without this row a
                    // sweeper-originated ambiguity is invisible to it: no
                    // finding names the position and auto-exit stays armed.
                    // (2) The ledger restore degrades open (`list_open`
                    // unreadable => "duplicate guard starts empty"). This row
                    // is an independent durable input to the live-exit guard
                    // above, so that degraded path is still covered.
                    // The in-process latch alone dies with the process.
                    let journaled = match &self.journal {
                        Some(store) => {
                            store
                                .record_event(sweeper_exit_record(
                                    &position,
                                    &intent_id,
                                    signature.as_deref(),
                                    position.qty * decision.fraction,
                                ))
                                .await
                        }
                        // No durable journal: the latch is the only guard we
                        // have, and it is known to be restart-fragile.
                        None => false,
                    };
                    if !journaled {
                        crate::metrics::count_journal_error("record_event");
                        self.state
                            .record_error(
                                BotModule::Copy,
                                "ambiguous sweeper exit was not journaled; the unresolved-exit guard will not survive a restart",
                            )
                            .await;
                    }
                    self.unresolved_latch
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.state.record_error(BotModule::Copy, "ambiguous sweeper exit requires reconciliation; local live buys and exits blocked").await;
                    warn!(symbol = %position.symbol, %intent_id, ?signature, journaled, "copy exit unresolved; reconciliation required");
                }
                Ok(ExitOutcome::Noop | ExitOutcome::Filled) => {}
            }
        }
        Ok(())
    }
}

/// Best available mark price in SOL per token (curve spot, else Jupiter).
pub async fn mark_price_sol(rpc: &Rpc, jupiter: &Jupiter, mint_str: &str) -> BotResult<f64> {
    let mint = Pubkey::try_from(mint_str)
        .map_err(|e| BotError::invalid(format!("position mint {mint_str}: {e}")))?;
    let curve_addr = pump::bonding_curve_pda(&mint);
    if let Ok(Some(data)) = rpc.get_account_processed(&curve_addr).await {
        if let Ok(curve) = BondingCurveState::parse(&data) {
            if !curve.complete {
                return Ok(maths::pump_spot_price_sol(
                    curve.virtual_sol_reserves,
                    curve.virtual_token_reserves,
                ));
            }
        }
    }
    // The reference is ONE WHOLE TOKEN of THIS mint. A hardcoded 1_000_000
    // assumes 6 decimals: for a 9-decimal mint that quotes 0.001 of a token,
    // so the mark comes back 1000x too small and the sweeper reads a healthy
    // position as a 99.9% loss — then stops it out.
    let decimals = rpc.token_decimals(&mint).await?;
    let quote = jupiter
        .quote(&QuoteRequest::new(
            mint,
            *WSOL_MINT,
            maths::one_whole_token_raw(decimals),
        ))
        .await?;
    Ok(maths::lamports_to_sol(quote.out_amount_u64()?))
}

/// Decimals used to size a copy exit.
///
/// On the bonding curve the mint is a pump.fun mint (6dp by protocol). Once
/// graduated the position is sold through the aggregator against an arbitrary
/// SPL mint, so the decimals come from the chain — guessing 6 there sizes the
/// sell wrong by orders of magnitude, exactly as the sniper's exit notes.
/// An unreadable mint is an error, never a fallback guess.
async fn exit_base_decimals(rpc: &Rpc, mint: &Pubkey, curve_complete: bool) -> BotResult<u8> {
    if !curve_complete {
        return Ok(PUMP_CURVE_DECIMALS);
    }
    rpc.token_decimals(mint).await.map_err(|e| {
        BotError::invalid(format!(
            "mint {mint} decimals unreadable; cannot size the copy exit: {e}"
        ))
    })
}

/// Sell `fraction` of a position, book the PnL, and close or trim it.
///
/// Shared by the sweeper (TP/SL/trailing/max-hold) and the mirror-exit path
/// (whale sold). Routes through the bonding curve while the token is on it,
/// otherwise through Jupiter.
#[allow(clippy::too_many_arguments)]
/// Durable journal row for a RULE-DRIVEN exit whose broadcast outcome is
/// unproven. The sweeper has no leader trade behind it, so `leader` is empty
/// on purpose: reconciliation matches leader activity on `leader`, and this
/// row must feed the unresolved-exit guard WITHOUT being reported as "the
/// leader sold". `event_id` is derived from the per-attempt intent, so
/// re-journaling the same attempt is idempotent.
fn sweeper_exit_record(
    position: &bot_core::models::Position,
    intent_id: &str,
    signature: Option<&str>,
    attempted_qty: f64,
) -> bot_core::db::copy::CopyEventRecord {
    let now = Utc::now();
    bot_core::db::copy::CopyEventRecord {
        event_id: format!("sweep-exit-{intent_id}"),
        leader: String::new(),
        signature: signature.unwrap_or_default().to_string(),
        slot: 0,
        // `Position::symbol` IS the mint address for a Solana position.
        mint: position.symbol.clone(),
        side: "sell".into(),
        venue: position.venue.as_str().to_string(),
        token_amount: attempted_qty,
        sol_amount: 0.0,
        source: "sweeper".into(),
        source_sequence: 0,
        event_at: None,
        observed_at: now,
        stage: "AMBIGUOUS".into(),
        reject_reason: None,
        detail: Some(
            "rule-driven exit broadcast; landing unproven — reconciliation required".into(),
        ),
        intent_id: Some(intent_id.to_string()),
        position_id: Some(position.id.clone()),
        created_at: now,
        updated_at: now,
    }
}

/// Stamp tenant metadata onto a copy request (shared by the exit paths).
/// Never overwrites an explicitly attached meta — the guard judges
/// mismatches, a rewrite would mask them.
fn stamp_copy_request(
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    req: solana_kit::tx::TxRequest,
) -> solana_kit::tx::TxRequest {
    if req.tenant.is_some() {
        return req;
    }
    match tenant {
        Some(ctx) => {
            let meta = solana_kit::tenant_transaction::TenantTransactionMeta::from_context(
                ctx.execution_context(),
                &req.module,
                req.intent_id.as_deref(),
            );
            req.tenant(meta)
        }
        None => req,
    }
}

/// Stamp tenant metadata onto a prebuilt copy transaction.
fn stamp_copy_built(
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    built: solana_kit::tx::BuiltTx,
) -> solana_kit::tx::BuiltTx {
    if built.tenant.is_some() {
        return built;
    }
    match tenant {
        Some(ctx) => {
            let meta = solana_kit::tenant_transaction::TenantTransactionMeta::from_context(
                ctx.execution_context(),
                &built.module,
                Some(built.intent_id.as_str()),
            );
            built.with_tenant(meta)
        }
        None => built,
    }
}

/// Sell `fraction` of one mirrored position through the best available
/// route (curve when incomplete, Jupiter otherwise). The exit is
/// journaled, fenced (ownership permit re-checked immediately before
/// the money-moving branch) and — when a tenant signing context is
/// supplied — stamped with the tenant metadata so the tenant broadcast
/// guard verifies the exit at the executor.
#[allow(clippy::too_many_arguments)]
pub async fn sell_position(
    state: &Shared,
    rpc: &Rpc,
    jupiter: &Jupiter,
    wallet: &Arc<Wallet>,
    executor: &mut Executor,
    // Tenant signing context for this bot (PROMPT 4/10 §C). `None` =
    // operator mode: the request is not stamped and runs unguarded.
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    // Tenant fee-projection sink (batch 33). With a tenant context AND a bound
    // sink, the exit direct-curve seam records the acting tenant's assessed fee
    // projection, exactly as the entry seam does (batch 32). `None` = no
    // projection: operator mode unchanged.
    fee_projection: Option<&Arc<dyn crate::platform_fee::CopyFeeProjection>>,
    layouts: &Arc<RwLock<LayoutStore>>,
    risk: &RiskEngine,
    position: &Position,
    fraction: f64,
    reason: &str,
    rule: Option<ExitRule>,
    intents: Option<&Arc<dyn bot_core::recovery::IntentSink>>,
    permit: &mut bot_core::ownership::Permit,
) -> BotResult<ExitOutcome> {
    // Conservative local protection across exit rules and different fractions:
    // an in-flight exit for the same wallet/mint can already have sold tokens.
    // This read is not an atomic, durable cross-replica reservation.
    if (executor.policy().mode == ExecutionMode::Live
        || state.execution_mode().await == ExecutionMode::Live)
        && bot_core::execution::ledger()
            .open()
            .await
            .iter()
            .any(|record| {
                record.module == "copy"
                    && crate::intent::is_exit_label(&record.label)
                    && record.wallet == wallet.pubkey.to_string()
                    && record.symbol == position.symbol
                    && record.state.is_live()
            })
    {
        return Err(BotError::invalid(
            "unresolved copy exit for wallet and mint; reconcile before another exit",
        ));
    }
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction <= 0.0 || position.qty <= 0.0 {
        permit.finish(false).await;
        return Ok(ExitOutcome::Noop);
    }
    let mint = Pubkey::try_from(position.symbol.as_str())
        .map_err(|e| BotError::invalid(format!("position mint {}: {e}", position.symbol)))?;
    let cfg = state.config_snapshot().await;
    let slippage_pct = cfg.copy.slippage_pct;

    // OBSERVED, not strict: `PumpContext::load` REFUSES a graduated curve, so
    // the aggregator branch below was unreachable and a copy position in a
    // graduated token could never be sold — the sweeper retried a permanent
    // error forever. Graduation is a real market state, not a failure to load.
    // Empty virtual reserves are still refused: there is no price to trade.
    let ctx = PumpContext::load_observed(rpc, &mint, &wallet.pubkey, None).await?;
    if matches!(ctx.curve.refusal(), Some(CurveRefusal::EmptyReserves)) {
        return Err(BotError::solana(format!(
            "bonding curve for {mint} has empty virtual reserves; cannot size the copy exit"
        )));
    }
    // Size the sell in THIS mint's raw units. The venue is known now, so the
    // curve keeps its protocol 6dp and the aggregator path reads the mint.
    let base_decimals = exit_base_decimals(rpc, &mint, ctx.curve.complete).await?;
    let sell_qty_human = position.qty * fraction;
    let sell_raw = maths::to_raw_amount(sell_qty_human, base_decimals);
    if sell_raw == 0 {
        permit.finish(false).await;
        return Ok(ExitOutcome::Noop);
    }
    // Write-ahead intent (§I crash point C), rebuilt per branch because the
    // record is consumed by whichever broadcast actually runs.
    let mk_journal = || -> Journal<'_> {
        intents.map(|s| {
            (
                s,
                crate::copy_intent(
                    state,
                    wallet,
                    &position.symbol,
                    "sell",
                    &sell_raw.to_string(),
                ),
            )
        })
    };
    let intent_id = if !ctx.curve.complete {
        exit_intent_id(position, sell_raw, ExitRoute::Curve)
    } else if cfg.sniper.use_jupiter_fallback {
        exit_intent_id(position, sell_raw, ExitRoute::Jupiter)
    } else {
        return Err(BotError::solana(
            "token graduated and jupiter fallback is off — cannot exit copy position",
        ));
    };
    // Fencing (§E): re-validate ownership immediately before the
    // money-moving branch.
    permit.fence().await?;

    let (quote_sol, signature, venue, status, execution_mode) = if !ctx.curve.complete {
        sell_on_curve(
            state,
            rpc,
            wallet,
            executor,
            tenant,
            fee_projection,
            layouts,
            &ctx,
            &cfg,
            sell_raw,
            slippage_pct,
            mk_journal(),
            &intent_id,
        )
        .await?
    } else if cfg.sniper.use_jupiter_fallback {
        sell_via_jupiter(
            state,
            jupiter,
            executor,
            tenant,
            fee_projection,
            rpc,
            wallet,
            mint,
            sell_raw,
            &cfg,
            mk_journal(),
            &intent_id,
        )
        .await?
    } else {
        return Err(BotError::solana(
            "token graduated and jupiter fallback is off — cannot exit copy position",
        ));
    };

    // Ownership terminal (§I/§M): unproven outcomes hand off to
    // reconciliation; determinate outcomes (incl. unfilled) release.
    let ambiguous = execution_mode == ExecutionMode::Live && status.is_ambiguous();
    permit.finish(ambiguous).await;
    if ambiguous {
        // Keep the original position and accounting untouched: the on-chain
        // sale might or might not have happened and needs reconciliation.
        return Ok(ExitOutcome::Ambiguous {
            intent_id,
            signature,
        });
    }

    let filled = matches!(
        status,
        ExecStatus::Confirmed
            | ExecStatus::Sent
            | ExecStatus::SendUnknown
            | ExecStatus::PaperFilled
    );
    if !filled {
        state.inc_orders_failed(BotModule::Copy).await;
        return Err(BotError::solana(format!(
            "copy exit order did not fill ({status:?})"
        )));
    }
    state.inc_orders_sent(BotModule::Copy).await;

    let price = if sell_qty_human > 0.0 {
        quote_sol / sell_qty_human
    } else {
        position.last_mark
    };

    let trade = Trade {
        id: state.next_persistent_id("t"),
        ts: Utc::now(),
        source: TradeSource::Copy,
        venue,
        mode: execution_mode,
        side: PositionSide::Short,
        symbol: position.symbol.clone(),
        symbol_display: position.symbol_display.clone(),
        amount_in: sell_qty_human,
        amount_out: quote_sol,
        quote_symbol: "SOL".into(),
        price,
        fee: 0.0,
        slippage_bps: (slippage_pct * 100.0).round() as u64,
        signature: signature.clone(),
        position_id: Some(position.id.clone()),
        note: Some(format!(
            "copy exit {} {}",
            rule.map(|r| r.as_str()).unwrap_or("mirror"),
            reason
        )),
        latency_ms: None,
    };
    // TASK 5 — the typed accounting event for this exit fill (same figures
    // as the trade record; the leader-scoped strategy label keeps the
    // exposure attributed to the leader that opened it).
    let ledger_event = bot_core::accounting::fill_event_for_trade(
        &trade,
        wallet.pubkey.to_string(),
        bot_core::global_risk::strategy_label(BotModule::Copy, position.copied_wallet.as_deref()),
        None,
        Some(intent_id.clone()),
    );
    let trade_mode = trade.mode;
    state.record_trade(trade.clone()).await;
    state.events.publish(AppEvent::Fill {
        ts: Utc::now(),
        trade: Box::new(trade),
    });

    let mut realized = 0.0;
    let mut exit_sig = signature.clone();
    state
        .with_position(&position.id, |p| {
            realized = p.apply_sell(sell_qty_human, price, quote_sol);
            p.exit_signature = exit_sig.take();
        })
        .await;
    risk.book_pnl(BotModule::Copy, realized).await;
    // The global ledger is the only mutator of global accounting state; it
    // books the realized slice from its own average cost.
    state
        .submit_ledger_event(BotModule::Copy, ledger_event)
        .await;

    let remaining = position.qty - sell_qty_human;
    if remaining <= f64::EPSILON || fraction >= 1.0 {
        let status = if matches!(
            rule,
            Some(ExitRule::KillSwitch) | Some(ExitRule::StopLoss) | Some(ExitRule::TrailingStop)
        ) {
            PositionStatus::StoppedOut
        } else {
            PositionStatus::Closed
        };
        state.close_position(&position.id, status, reason).await;
        info!(symbol = %position.symbol, realized, reason, "copy position closed");
    } else if let Some(p) = state.position(&position.id).await {
        state.events.publish(AppEvent::PositionUpdate {
            ts: Utc::now(),
            position: Box::new(p),
        });
        info!(symbol = %position.symbol, sold = sell_qty_human, remaining, realized, "copy partial exit");
    }
    // The whole-transaction delta is a diagnostic comparison only, not a
    // replacement for settlement or fee reconciliation.
    crate::balance_observation::audit_copy_balances(
        state,
        rpc,
        trade_mode,
        status,
        signature.as_deref(),
        &wallet.pubkey,
        &mint,
        &intent_id,
        -i128::from(sell_raw),
    )
    .await;
    Ok(ExitOutcome::Filled)
}

/// Sell on the bonding curve. Returns (quote_sol, signature, venue, status).
#[allow(clippy::too_many_arguments)]
async fn sell_on_curve(
    state: &Shared,
    rpc: &Rpc,
    wallet: &Arc<Wallet>,
    executor: &mut Executor,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    fee_projection: Option<&Arc<dyn crate::platform_fee::CopyFeeProjection>>,
    layouts: &Arc<RwLock<LayoutStore>>,
    ctx: &PumpContext,
    cfg: &bot_core::config::Config,
    sell_raw: u64,
    slippage_pct: f64,
    journal: Journal<'_>,
    intent_id: &str,
) -> BotResult<(f64, Option<String>, Venue, ExecStatus, ExecutionMode)> {
    let (amount, min_sol_output) = pump::plan_sell(&ctx.curve, sell_raw, slippage_pct)?;
    let opts = BuildOptions {
        extra_accounts: cfg.sniper.pump_extra_accounts.clone(),
        append_bonding_curve_v2: cfg.sniper.pump_append_bonding_curve_v2,
        ..BuildOptions::default()
    };
    let sell_ix = {
        let store = layouts.read().await;
        pump::build_sell_ix(ctx, &store, &opts, amount, min_sol_output)?
    };
    let mut req = TxRequest::new(exit_label(&ctx.mint.to_string(), ExitRoute::Curve))
        .with_instruction(sell_ix)
        .priority_fee(cfg.execution.priority_fee_micro_lamports)
        .compute_units(cfg.execution.compute_unit_limit)
        // One exit decision → one lifecycle record (duplicate-protected).
        .with_intent_id(intent_id)
        .attributed("copy", ctx.mint.to_string());
    if let Some(fee_ix) = crate::platform_fee::direct_fee_instruction(
        state,
        &wallet.pubkey,
        min_sol_output,
        &cfg.platform_fee,
        intent_id,
    )? {
        req = req.with_instruction(fee_ix);
        crate::platform_fee::freeze_direct_fee_policy(
            state,
            &cfg.platform_fee,
            intent_id,
            cfg.execution.mode,
        )
        .await;
        // Batch 33: record the acting tenant's immutable fee PROJECTION for the
        // exit, tied to the intent-time policy — the same seam as the entry
        // (batch 32). No-op in operator mode; never fails the exit.
        crate::platform_fee::project_tenant_direct_fee(
            state,
            tenant,
            fee_projection,
            &cfg.platform_fee,
            intent_id,
            min_sol_output,
            &wallet.pubkey,
            cfg.execution.mode,
        )
        .await;
    }
    if cfg.execution.use_jito {
        req = req.jito_tip(cfg.execution.jito_tip_lamports);
    }
    let req = stamp_copy_request(tenant, req);
    let result = match journal {
        Some((sink, rec)) => {
            // The logical exit identity is the durable reservation key: the same
            // position/route/size can never be broadcast twice, even across a
            // restart or a second replica.
            bot_core::recovery::with_reserved_intent_disposition(
                Some(sink),
                intent_id,
                rec,
                executor.run(req),
                |r| r.intent_disposition(),
            )
            .await?
        }
        None => executor.run(req).await?,
    };
    crate::platform_fee::audit_confirmed_direct_fee(
        state,
        rpc,
        &wallet.pubkey,
        min_sol_output,
        &cfg.platform_fee,
        intent_id,
        &result,
    )
    .await;
    let quote_sol = maths::lamports_to_sol(min_sol_output);
    let signature = if result.signature.is_empty() {
        None
    } else {
        Some(result.signature.clone())
    };
    Ok((
        quote_sol,
        signature,
        Venue::PumpFun,
        result.status,
        executor.policy().mode,
    ))
}

/// Sell a graduated token through Jupiter (mint → WSOL).
#[allow(clippy::too_many_arguments)]
async fn sell_via_jupiter(
    state: &Shared,
    jupiter: &Jupiter,
    executor: &Executor,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    // Tenant fee-projection sink (batch 34): the Jupiter exit records the
    // acting tenant's assessed fee projection, as the direct-curve exit does
    // (batch 33). `None` = operator mode, no projection.
    fee_projection: Option<&Arc<dyn crate::platform_fee::CopyFeeProjection>>,
    rpc: &Rpc,
    wallet: &Arc<Wallet>,
    mint: Pubkey,
    sell_raw: u64,
    cfg: &bot_core::config::Config,
    journal: Journal<'_>,
    intent_id: &str,
) -> BotResult<(f64, Option<String>, Venue, ExecStatus, ExecutionMode)> {
    let slippage_bps = (cfg.copy.slippage_pct * 100.0).round() as u64;
    let base_request = QuoteRequest::new(mint, *WSOL_MINT, sell_raw).slippage_bps(slippage_bps);
    // The first quote provides SOL units for the dust decision. Token raw
    // units are never treated as lamports.
    let probe = jupiter.quote(&base_request).await?;
    // The probe quote's SOL output is the notional the exit fee is assessed on
    // (token raw units are never lamports).
    let notional_lamports = probe.out_amount_u64()?;
    let request = crate::platform_fee::jupiter_fee_request(
        state,
        rpc,
        base_request,
        notional_lamports,
        &cfg.platform_fee,
        intent_id,
        "copy",
    )
    .await?;
    if request.platform_fee_bps.is_some() {
        // Batch 34: record the acting tenant's immutable fee PROJECTION for the
        // Jupiter exit, tied to the intent-time policy — the same contract as
        // the direct-curve exit (batch 33). No-op in operator mode; never fails
        // the exit.
        crate::platform_fee::project_tenant_jupiter_fee(
            state,
            tenant,
            fee_projection,
            &cfg.platform_fee,
            intent_id,
            notional_lamports,
            &wallet.pubkey,
            cfg.execution.mode,
        )
        .await;
    }
    let quote = jupiter.quote(&request).await?;
    let mut expected_out = quote.out_amount_u64()?;
    let mode = state.execution_mode().await;

    // `outcome` is the executor's verdict once a live broadcast went through
    // the lifecycle (ledger, duplicate guard, expiry-aware confirmation);
    // `None` for paper (nothing built) and simulate-success (nothing sent).
    let outcome: Option<solana_kit::execute::ExecutionResult> = if mode == ExecutionMode::Paper {
        None
    } else {
        let recent = rpc.latest_blockhash(true).await?;
        let (signed_quote, tx, last_valid) = jupiter
            .build_swap(
                wallet,
                &request,
                Some(recent.blockhash),
                Some(cfg.execution.priority_fee_micro_lamports),
            )
            .await?;
        expected_out = signed_quote.out_amount_u64()?;
        if mode == ExecutionMode::Simulate {
            let sim = rpc.simulate(&tx).await?;
            if let Some(err) = sim.value.err {
                return Err(BotError::solana(format!(
                    "jupiter copy exit simulate failed: {err}"
                )));
            }
            None
        } else {
            state.may_broadcast().await?;
            let built = solana_kit::tx::BuiltTx::from_signed(
                exit_label(&mint.to_string(), ExitRoute::Jupiter),
                tx,
                recent.blockhash,
                last_valid.or(Some(recent.last_valid_block_height)),
            )?
            .with_intent_id(intent_id)
            .attributed("copy", mint.to_string());
            let built = stamp_copy_built(tenant, built);
            let result = match journal {
                Some((sink, rec)) => {
                    bot_core::recovery::with_reserved_intent_disposition(
                        Some(sink),
                        intent_id,
                        rec,
                        executor.send_prebuilt(&built),
                        |r| r.intent_disposition(),
                    )
                    .await?
                }
                None => executor.send_prebuilt(&built).await?,
            };
            Some(result)
        }
    };

    // Proof-of-landing decides the status (§I): the executor reports
    // Confirmed only when the signature was observed on chain; an unproven
    // broadcast stays `Sent` (ambiguous) for reconciliation.
    let (signature, status, execution_mode) = match (mode, outcome) {
        (ExecutionMode::Paper, _) => (None, ExecStatus::PaperFilled, ExecutionMode::Paper),
        (_, Some(result)) => (
            (!result.signature.is_empty()).then(|| result.signature.clone()),
            result.status,
            if result.paper {
                executor.policy().mode
            } else {
                ExecutionMode::Live
            },
        ),
        // Simulate-success: counts as filled for bookkeeping, as before.
        (_, None) => (None, ExecStatus::Sent, ExecutionMode::Simulate),
    };
    Ok((
        maths::lamports_to_sol(expected_out),
        signature,
        Venue::Jupiter,
        status,
        execution_mode,
    ))
}

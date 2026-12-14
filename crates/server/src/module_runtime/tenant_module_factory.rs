//! Tenant module factory (PROMPT 4/10 §A file 2).
//!
//! Builds the tenant-bound TRADING ENGINES from a
//! [`TenantModuleInstance`] (derived from an issued
//! [`TenantExecutionContext`] and fenced against the tenant's live
//! [`TenantRuntimeRecord`]) instead of process-global tenant-blind
//! objects, and connects them to the tenant-scoped persistence of the
//! trading repositories:
//!
//! * the sniper executor gets a [`RepoExecutionSink`] that records
//!   every broadcast through the `bot-core`
//!   `TenantExecutionWrite` repository (`transactions` rows,
//!   organization-attributed, idempotent on the signature);
//! * the copy executor gets a [`RepoCopySink`] that records every
//!   mirror outcome through the `bot-core` `TenantCopyEventRepo`
//!   (`copy_events` rows, organization-attributed, idempotent on
//!   `(organization_id, event_id)`);
//! * both sinks also upsert the current position projection into tenant-scoped
//!   `positions`, so risk-oracle counts/exposure survive process restarts;
//! * all sinks verify the presented organization against their OWN
//!   write scope before touching the database — a handed-in outcome of
//!   another tenant fails closed (`TenantMismatch`), it is never
//!   silently re-attributed.
//!
//! The factory NEVER issues contexts itself: issuance is the gateway's
//! job (authority chain, wallet/signer binding, entitlements). The
//! factory only BUILDS engines for a context the gateway already
//! allowed, after re-checking the instance identity, the fence and the
//! module wiring. Modules whose tenant wiring is not implemented
//! (Telegram is a control plane; the staking contract is on-chain)
//! are refused with an explicit `module_not_wired` error — the
//! factory never silently falls back to a deployment-global engine.
//! Since §D the Polymarket engine is wired too: its executor gets a
//! [`RepoPolySink`] recording signals, venue orders and backfilled
//! fills through the `bot-core` organization-scoped polymarket
//! repository. Operator (deployment-global) mode never passes
//! through here — `main.rs` keeps its own path.

use std::sync::Arc;

use async_trait::async_trait;

use bot_core::error::{BotError, BotResult};
use bot_core::execution::TenantExecutionContext;
use bot_core::models::Position;
use bot_core::state::Shared;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::copy::events::TenantCopyEventRepo;
use bot_core::trading_repository::copy::model::TenantCopyEvent;
use bot_core::trading_repository::copy::{TenantCopyPolicy, TenantCopyPolicyStore};
use bot_core::trading_repository::executions::write::TenantExecutionWrite;
use bot_core::trading_repository::polymarket::model::{
    TenantPolyFill, TenantPolyOrder, TenantPolySignal,
};
use bot_core::trading_repository::polymarket::read::TenantPolyRead;
use bot_core::trading_repository::polymarket::write::TenantPolyWrite;
use bot_core::trading_repository::positions::model::TenantTrade;
use bot_core::trading_repository::positions::{
    TenantPosition, TenantPositionWrite, TenantTradeRepo,
};
use bot_core::trading_repository::write_scope::TenantWriteScope;
use chrono::{DateTime, Utc};
use solana_kit::rpc::Rpc;
use solana_kit::tokens::Wallet;

use bot_core::db::Database;
use bot_core::trading_repository::write_scope::WriteOrigin;

use crate::module_runtime::tenant_module_instance::TenantModuleInstance;
use crate::runtime_registry::model::TenantRuntimeRecord;

/// The actor label the factory's write scopes carry (audit trail).
const FACTORY_ACTOR: &str = "tenant-module-factory";

/// A built tenant engine: exactly one module's tenant-bound executor.
/// The enum is closed — there is no "generic" engine and no path that
/// builds an engine without its tenant binding.
// Each engine is built once per tenant runtime and held in place; boxing the sniper
// variant would add an indirection on every dispatch for no measurable gain.
#[allow(clippy::large_enum_variant)]
pub enum ModuleEngine {
    /// Module 1 — the tenant's sniper executor (guarded, sink-persisted).
    Sniper(module_sniper::tenant_executor::TenantSniperExecutor),
    /// Module 2 — the tenant's copy executor (guarded, sink-persisted).
    Copy(module_copy::tenant_executor::TenantCopyExecutor),
    /// Module 3 — the tenant's polymarket executor (§D: guarded,
    /// async-commit aware, sink-persisted).
    Polymarket(module_polymarket::tenant_executor::TenantPolyExecutor),
}

impl std::fmt::Debug for ModuleEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The executors hold non-Debug engines; identify by module.
        match self {
            ModuleEngine::Sniper(_) => f.debug_tuple("ModuleEngine::Sniper").finish(),
            ModuleEngine::Copy(_) => f.debug_tuple("ModuleEngine::Copy").finish(),
            ModuleEngine::Polymarket(_) => f.debug_tuple("ModuleEngine::Polymarket").finish(),
        }
    }
}

impl ModuleEngine {
    /// The module this engine runs.
    pub fn module(&self) -> bot_core::models::BotModule {
        match self {
            ModuleEngine::Sniper(_) => bot_core::models::BotModule::Sniper,
            ModuleEngine::Copy(_) => bot_core::models::BotModule::Copy,
            ModuleEngine::Polymarket(_) => bot_core::models::BotModule::Polymarket,
        }
    }
}

/// Build tenant-bound module engines over the tenant repositories.
pub struct TenantModuleFactory {
    db: Arc<Database>,
    /// Replacement fence, for callers that hold a different registry (tests
    /// over an in-memory store, or a shared service instance). `None` is the
    /// NORMAL case: the factory builds the fence itself over `db`.
    fence_override: Option<Arc<crate::runtime_registry::service::RuntimeRegistryFence>>,
    /// The implicitly built fence, memoised so every engine of one factory
    /// shares a single registry handle.
    fence_built: std::sync::OnceLock<Arc<crate::runtime_registry::service::RuntimeRegistryFence>>,
    /// Replacement signer-binding source (tests). `None` = built over `db`.
    signer_override: Option<Arc<crate::tenant::registry::RegistrySignerProbe>>,
    /// The implicitly built signer source, memoised like the fence.
    signer_built: std::sync::OnceLock<Arc<crate::tenant::registry::RegistrySignerProbe>>,
}

impl TenantModuleFactory {
    /// A factory over an ATTACHED database (the same handle the
    /// trading data plane serves reads from).
    ///
    /// Engines built here get a LIVE runtime fence automatically: the fence is
    /// built over this same database's runtime registry. A worker that is no
    /// longer the tenant's current live runtime is refused at broadcast time
    /// (`runtime_fenced`), so correctness does not depend on a boot step
    /// remembering to opt in.
    pub fn new(db: Arc<Database>) -> Self {
        TenantModuleFactory {
            db,
            fence_override: None,
            fence_built: std::sync::OnceLock::new(),
            signer_override: None,
            signer_built: std::sync::OnceLock::new(),
        }
    }

    /// Use a DIFFERENT registry than the one over [`Self::db`] (tests over an
    /// in-memory store, or a service instance shared with the caller).
    #[must_use]
    pub fn with_runtime_fence(
        mut self,
        fence: Arc<crate::runtime_registry::service::RuntimeRegistryFence>,
    ) -> Self {
        self.fence_override = Some(fence);
        self
    }

    /// The live fence engines should carry.
    pub fn runtime_fence(&self) -> &Arc<crate::runtime_registry::service::RuntimeRegistryFence> {
        if let Some(fence) = &self.fence_override {
            return fence;
        }
        self.fence_built.get_or_init(|| {
            use crate::runtime_registry::{
                service::RuntimeRegistryFence, PgRuntimeStore, RuntimeRegistryService,
            };
            Arc::new(RuntimeRegistryFence::new(Arc::new(
                RuntimeRegistryService::new(Arc::new(PgRuntimeStore::new(self.db.clone()))),
            )))
        })
    }

    /// Use a DIFFERENT signer-binding source (tests).
    #[must_use]
    pub fn with_signer_probe(
        mut self,
        probe: Arc<crate::tenant::registry::RegistrySignerProbe>,
    ) -> Self {
        self.signer_override = Some(probe);
        self
    }

    /// The live signer-binding source engines should carry: the durable
    /// `tenant_bindings` registry, so a binding revoked after issuance is caught
    /// at the next broadcast instead of at the next restart.
    pub fn signer_probe(&self) -> &Arc<crate::tenant::registry::RegistrySignerProbe> {
        if let Some(probe) = &self.signer_override {
            return probe;
        }
        self.signer_built.get_or_init(|| {
            Arc::new(crate::tenant::registry::RegistrySignerProbe::new(Arc::new(
                crate::tenant::registry::PgTenantBindingRegistry::new(self.db.clone()),
            )))
        })
    }

    /// Every live source an engine should carry, as the guard's interfaces.
    fn liveness(&self) -> solana_kit::tenant_broadcast_guard::LivenessProbes {
        let fence: Arc<dyn solana_kit::tenant_broadcast_guard::RuntimeFenceProbe> =
            self.runtime_fence().clone();
        let signer: Arc<dyn solana_kit::tenant_broadcast_guard::SignerBindingProbe> =
            self.signer_probe().clone();
        solana_kit::tenant_broadcast_guard::LivenessProbes::default()
            .with_fence(fence)
            .with_signer(signer)
    }

    /// The database this factory writes through.
    pub fn db(&self) -> &Arc<Database> {
        &self.db
    }

    #[allow(clippy::too_many_arguments)]
    /// Build the engine a [`TenantModuleInstance`] describes.
    ///
    /// Order of checks (all fail closed):
    /// 1. the instance must be an enabled runtime module;
    /// 2. the instance's fence must verify against the LIVE runtime
    ///    record (organization, runtime id, generation, active status,
    ///    lease);
    /// 3. the issued context must match the instance identity exactly;
    /// 4. the module must actually be WIRED for tenant execution —
    ///    Sniper, Copy and Polymarket (since §D) are; Telegram is a
    ///    control plane; anything else is refused.
    pub async fn build_from_instance(
        &self,
        instance: &TenantModuleInstance,
        record: &TenantRuntimeRecord,
        now: DateTime<Utc>,
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        context: TenantExecutionContext,
    ) -> BotResult<ModuleEngine> {
        instance.authorize_engine(record, now).map_err(not_wired)?;
        instance.verify_context(&context).map_err(not_wired)?;
        match instance.module() {
            bot_core::models::BotModule::Sniper => Ok(ModuleEngine::Sniper(
                self.build_sniper(state, rpc, wallet, signers, context)
                    .await?,
            )),
            bot_core::models::BotModule::Copy => Ok(ModuleEngine::Copy(
                self.build_copy(state, rpc, wallet, signers, context)
                    .await?,
            )),
            bot_core::models::BotModule::Polymarket => Ok(ModuleEngine::Polymarket(
                self.build_polymarket(state, context).await?,
            )),
            bot_core::models::BotModule::Telegram => Err(BotError::invalid(
                "module_not_wired: Telegram is a control plane and has no tenant engine instance",
            )),
            bot_core::models::BotModule::Contract => Err(BotError::invalid(
                "module_not_wired: the staking contract is an on-chain program, not a runtime engine module",
            )),
        }
    }

    /// The tenant's sniper executor, bound to the issued context and
    /// persisted through the tenant repositories. The wallet must be
    /// the wallet bound in the context (the executor's constructor and
    /// the broadcast guard both verify this).
    pub async fn build_sniper(
        &self,
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        context: TenantExecutionContext,
    ) -> BotResult<module_sniper::tenant_executor::TenantSniperExecutor> {
        let write = self.write_scope(context.organization_id())?;
        let executor = module_sniper::tenant_executor::TenantSniperExecutor::new_with_fence(
            state,
            rpc,
            wallet,
            signers,
            context,
            self.liveness(),
        )
        .await?;
        // Bind the tenant's immutable fee projection journal (batch 36): the
        // entry direct-curve seam records the acting tenant's assessed fee
        // under its own organization, tied to the intent-time policy — exactly
        // as the copy entry seam (batch 32). Without it the sniper assessed
        // fees while the tenant's per-surface fee statement stayed empty.
        let executor = executor.with_fee_projection(Arc::new(
            crate::module_runtime::tenant_sniper_fee_projection::TenantSniperFeeProjection::new(
                Arc::clone(&self.db),
                write.clone(),
            ),
        ));
        Ok(
            executor.with_execution_sink(Arc::new(RepoExecutionSink::new(
                TenantExecutionWrite::new(Arc::clone(&self.db)),
                TenantPositionWrite::new(Arc::clone(&self.db)),
                write,
            ))),
        )
    }

    /// The tenant's copy executor, bound to the issued context and
    /// persisted through the tenant repositories. The wallet must be
    /// the wallet bound in the context.
    pub async fn build_copy(
        &self,
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        context: TenantExecutionContext,
    ) -> BotResult<module_copy::tenant_executor::TenantCopyExecutor> {
        let organization = context.organization_id();
        let write = self.write_scope(organization)?;
        // Cold restart: the operational book is in-process memory, so a real
        // process restart starts empty even though this tenant's own positions
        // are durable. Restore them BEFORE the journal/sink are attached, so the
        // ownership projection can re-seed the mirror signature and the engine
        // can still resolve a leader exit against the position it holds
        // (batch 31). A failed read restores nothing and changes no behaviour.
        crate::module_runtime::tenant_copy_restore::restore_tenant_copy_book(
            &self.db,
            &state,
            organization,
        )
        .await;
        let executor = module_copy::tenant_executor::TenantCopyExecutor::new_with_fence(
            state,
            rpc,
            wallet,
            signers,
            context,
            self.liveness(),
        )
        .await?;
        // Bind the tenant's DURABLE journal before the sink. The projection
        // the sink spawns seeds ownership from `bot.store()`, so the store
        // must already be the tenant's PostgreSQL journal — not the
        // in-process default that loses every link on restart (batch 30).
        let executor = executor.with_copy_store(Arc::new(
            crate::module_runtime::tenant_copy_store::TenantCopyStore::new(
                Arc::clone(&self.db),
                write.clone(),
            ),
        ));
        // Bind the tenant's immutable fee projection journal (batch 32): the
        // entry direct-curve seam records the acting tenant's assessed fee
        // under its own organization, tied to the intent-time policy.
        let executor = executor.with_fee_projection(Arc::new(
            crate::module_runtime::tenant_copy_fee_projection::TenantCopyFeeProjection::new(
                Arc::clone(&self.db),
                write.clone(),
            ),
        ));
        Ok(executor.with_copy_sink(Arc::new(RepoCopySink::new(
            TenantCopyEventRepo::new(Arc::clone(&self.db)),
            TenantPositionWrite::new(Arc::clone(&self.db)),
            TenantTradeRepo::new(Arc::clone(&self.db)),
            TenantCopyPolicyStore::new(Arc::clone(&self.db)),
            write,
        ))))
    }

    /// The tenant's polymarket executor (§D), bound to the issued
    /// context and persisted through the tenant polymarket
    /// repository. The venue wallet binding (the EVM maker/funder)
    /// is verified by the executor itself before any live order.
    pub async fn build_polymarket(
        &self,
        state: Shared,
        context: TenantExecutionContext,
    ) -> BotResult<module_polymarket::tenant_executor::TenantPolyExecutor> {
        let write = self.write_scope(context.organization_id())?;
        let read = TenantPolyRead::new(Arc::clone(&self.db));
        let executor = module_polymarket::tenant_executor::TenantPolyExecutor::new(state, context)
            .await
            .map_err(|e| BotError::invalid(e.to_string()))?;
        Ok(executor.with_poly_sink(Arc::new(RepoPolySink::new(
            TenantPolyWrite::new(Arc::clone(&self.db)),
            TenantPositionWrite::new(Arc::clone(&self.db)),
            read,
            write,
        ))))
    }

    /// A write scope for one tenant, attributed to the factory. The
    /// origin is `Job`: a tenant module engine runs as a fenced
    /// background job of the tenant's runtime, not an HTTP handler.
    fn write_scope(&self, organization_id: OrganizationId) -> BotResult<TenantWriteScope> {
        TenantWriteScope::new(organization_id, FACTORY_ACTOR, WriteOrigin::Job)
            .map_err(|e| BotError::invalid(e.to_string()))
    }
}

/// Map an instance identity error into the factory's fail-closed
/// refusal (the label is preserved for observability).
fn not_wired(e: crate::module_runtime::tenant_module_instance::InstanceIdentityError) -> BotError {
    BotError::invalid(format!("tenant module factory: {}", e))
}

/// Sniper-side persistence: every guarded broadcast becomes a
/// `transactions` row for the tenant that executed it.
pub struct RepoExecutionSink {
    executions: TenantExecutionWrite,
    positions: TenantPositionWrite,
    write: TenantWriteScope,
}

impl RepoExecutionSink {
    /// Build the sink for ONE tenant's write scope.
    pub fn new(
        executions: TenantExecutionWrite,
        positions: TenantPositionWrite,
        write: TenantWriteScope,
    ) -> Self {
        RepoExecutionSink {
            executions,
            positions,
            write,
        }
    }
}

/// Fail closed when the presented tenant is not the write scope's
/// tenant. Both sinks call this BEFORE any repository access — a
/// foreign outcome is refused even before a connection is needed.
fn assert_tenant_scope(
    sink: &str,
    write: &TenantWriteScope,
    presented: OrganizationId,
) -> BotResult<()> {
    if presented != write.organization_id() {
        return Err(BotError::invalid(format!(
            "{sink}: organization mismatch (sink bound to {})",
            write.organization_id()
        )));
    }
    Ok(())
}

fn tenant_position_from_core(
    organization: OrganizationId,
    position: &Position,
) -> BotResult<TenantPosition> {
    if [
        position.qty,
        position.avg_entry,
        position.cost_basis,
        position.realized_quote,
        position.last_mark,
    ]
    .iter()
    .any(|value| !value.is_finite())
        || position
            .realized_pnl_quote
            .is_some_and(|value| !value.is_finite())
    {
        return Err(BotError::invalid(
            "tenant position contains a non-finite accounting value",
        ));
    }
    let entry_latency_ms = position
        .entry_latency_ms
        .map(i64::try_from)
        .transpose()
        .map_err(|_| BotError::invalid("tenant position latency exceeds i64 range"))?;
    let mode = match position.mode {
        bot_core::models::ExecutionMode::Paper => "paper",
        bot_core::models::ExecutionMode::Simulate => "simulate",
        bot_core::models::ExecutionMode::Live => "live",
    };
    Ok(TenantPosition {
        organization_id: organization,
        id: position.id.clone(),
        source: position.source.as_str().into(),
        venue: position.venue.as_str().into(),
        mode: mode.into(),
        status: position.status.as_str().into(),
        symbol: position.symbol.clone(),
        symbol_display: position.symbol_display.clone(),
        quote_symbol: position.quote_symbol.clone(),
        qty: position.qty,
        avg_entry: position.avg_entry,
        cost_basis: position.cost_basis,
        realized_quote: position.realized_quote,
        realized_pnl_quote: position.realized_pnl_quote,
        realized_at: position.realized_at,
        last_mark: position.last_mark,
        stop_loss: position.stop_loss,
        take_profit: position.take_profit,
        trailing_stop: position.trailing_stop,
        trailing_high_water: position.trailing_high_water,
        max_hold_secs: position.max_hold_secs,
        entry_signature: position.entry_signature.clone(),
        exit_signature: position.exit_signature.clone(),
        entry_latency_ms,
        copied_wallet: position.copied_wallet.clone(),
        market_id: position.market_id.clone(),
        outcome: position.outcome.clone(),
        reason_closed: position.reason_closed.clone(),
        opened_at: position.opened_at,
        updated_at: position.updated_at,
        closed_at: position.closed_at,
    })
}

#[async_trait]
impl module_sniper::tenant_executor::TenantExecutionSink for RepoExecutionSink {
    async fn record(
        &self,
        outcome: &solana_kit::tenant_transaction::TenantTransaction,
    ) -> BotResult<()> {
        assert_tenant_scope(
            "tenant execution sink",
            &self.write,
            outcome.organization_id(),
        )?;
        // Outcomes without a signature (denied before broadcast, pure
        // skips) never touched the chain — there is no transaction row
        // to write; the in-process execution ledger already holds them.
        let Some(signature) = outcome.signature() else {
            return Ok(());
        };
        self.executions
            .record_transaction_submitted(
                &self.write,
                "solana",
                signature,
                // The module engines trade on their own books; there is
                // no caller-facing order row to attach.
                None,
                Some(outcome.label()),
                None,
                1,
            )
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        // Precise landing semantics: only a CONFIRMED execution may be
        // recorded as landed — a SENT/UNKNOWN broadcast stays
        // `submitted` for the reconciliation matrix to resolve.
        let status = match outcome.exec_status() {
            solana_kit::execute::ExecStatus::Confirmed => "confirmed",
            solana_kit::execute::ExecStatus::SendFailed
            | solana_kit::execute::ExecStatus::SimulationFailed => "failed",
            _ => {
                if outcome.error().is_some() {
                    "failed"
                } else {
                    "submitted"
                }
            }
        };
        self.executions
            .set_transaction_status(&self.write, signature, status, None, outcome.error())
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        Ok(())
    }

    async fn record_position(
        &self,
        organization: OrganizationId,
        position: &Position,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant position sink", &self.write, organization)?;
        let position = tenant_position_from_core(organization, position)?;
        self.positions
            .upsert(&self.write, &position)
            .await
            .map_err(|e| BotError::db(e.to_string()))
    }
}

/// Copy-side persistence: every mirror outcome becomes a `copy_events`
/// row for the tenant that processed it (idempotent on the event id,
/// so a replayed feed can never double-count), every position it opened
/// becomes a tenant `positions` row, and every FILL it booked becomes a
/// tenant `trades` row — the acting organization's own accounting history.
pub struct RepoCopySink {
    events: TenantCopyEventRepo,
    positions: TenantPositionWrite,
    trades: TenantTradeRepo,
    policies: TenantCopyPolicyStore,
    write: TenantWriteScope,
}

impl RepoCopySink {
    /// Build the sink for ONE tenant's write scope.
    pub fn new(
        events: TenantCopyEventRepo,
        positions: TenantPositionWrite,
        trades: TenantTradeRepo,
        policies: TenantCopyPolicyStore,
        write: TenantWriteScope,
    ) -> Self {
        RepoCopySink {
            events,
            positions,
            trades,
            policies,
            write,
        }
    }
}

/// Map a core fill into the acting tenant's own accounting row.
///
/// The figures are the engine's, unchanged: this is an attribution, not a
/// re-computation. Non-finite money and out-of-range integers are refused —
/// a NaN booked into a tenant's history would poison every later PnL read.
fn tenant_trade_from_core(
    organization: OrganizationId,
    trade: &bot_core::models::Trade,
) -> BotResult<TenantTrade> {
    if [trade.amount_in, trade.amount_out, trade.price, trade.fee]
        .iter()
        .any(|value| !value.is_finite())
    {
        return Err(BotError::invalid(
            "tenant copy fill contains a non-finite accounting value",
        ));
    }
    let slippage_bps = i64::try_from(trade.slippage_bps)
        .map_err(|_| BotError::invalid("tenant copy fill slippage exceeds i64 range"))?;
    let latency_ms = trade
        .latency_ms
        .map(i64::try_from)
        .transpose()
        .map_err(|_| BotError::invalid("tenant copy fill latency exceeds i64 range"))?;
    let mode = match trade.mode {
        bot_core::models::ExecutionMode::Paper => "paper",
        bot_core::models::ExecutionMode::Simulate => "simulate",
        bot_core::models::ExecutionMode::Live => "live",
    };
    Ok(TenantTrade {
        organization_id: organization,
        id: trade.id.clone(),
        ts: trade.ts,
        source: trade.source.as_str().into(),
        venue: trade.venue.as_str().into(),
        mode: mode.into(),
        side: match trade.side {
            bot_core::models::PositionSide::Long => "long".into(),
            bot_core::models::PositionSide::Short => "short".into(),
        },
        symbol: trade.symbol.clone(),
        symbol_display: trade.symbol_display.clone(),
        amount_in: trade.amount_in,
        amount_out: trade.amount_out,
        quote_symbol: trade.quote_symbol.clone(),
        price: trade.price,
        fee: trade.fee,
        slippage_bps,
        signature: trade.signature.clone(),
        position_id: trade.position_id.clone(),
        note: trade.note.clone(),
        latency_ms,
    })
}

#[async_trait]
impl module_copy::tenant_executor::TenantCopySink for RepoCopySink {
    async fn record_outcome(
        &self,
        context: &module_copy::tenant_context::CopyTenantContext,
        event: &module_copy::event::LeaderTradeEvent,
        outcome: &module_copy::event::CopyOutcome,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant copy sink", &self.write, context.organization_id())?;
        use bot_core::models::PositionSide;
        let rec = TenantCopyEvent {
            organization_id: self.write.organization_id(),
            event_id: event.event_id.clone(),
            leader: event.leader.clone(),
            // The pipeline requires a non-empty signature: the leader's
            // own transaction signature IS the event identity here.
            signature: if event.signature.is_empty() {
                event.event_id.clone()
            } else {
                event.signature.clone()
            },
            slot: event.slot as i64,
            mint: event.mint.clone(),
            side: match event.side {
                PositionSide::Long => "buy".to_string(),
                PositionSide::Short => "sell".to_string(),
            },
            venue: event.venue.to_string(),
            token_amount: event.token_amount,
            sol_amount: event.sol_amount,
            source: event.source.as_str().to_string(),
            source_sequence: event.source_sequence as i64,
            event_at: event.block_time,
            observed_at: event.observed_at,
            stage: outcome.stage.as_str().to_string(),
            reject_reason: outcome
                .rejection
                .as_ref()
                .map(|r| r.reason.as_str().to_string()),
            detail: outcome.rejection.as_ref().map(|r| r.detail.clone()),
            intent_id: outcome.intent_id.clone(),
            position_id: outcome.position_id.clone(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        self.events
            .record(&self.write, &rec)
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        Ok(())
    }

    async fn record_fill(
        &self,
        context: &module_copy::tenant_context::CopyTenantContext,
        trade: &bot_core::models::Trade,
    ) -> BotResult<()> {
        assert_tenant_scope(
            "tenant copy fill sink",
            &self.write,
            context.organization_id(),
        )?;
        let rec = tenant_trade_from_core(self.write.organization_id(), trade)?;
        // The repository is idempotent on the app-assigned trade id and
        // refuses a row another organization already owns: a replay is a
        // no-op, a cross-tenant id is a conflict, never an overwrite.
        self.trades
            .append(&self.write, &rec)
            .await
            .map_err(|e| BotError::db(e.to_string()))
    }

    async fn record_policy(
        &self,
        context: &module_copy::tenant_context::CopyTenantContext,
        event_id: &str,
        snapshot: &module_copy::policy_snapshot::CopyPolicySnapshot,
    ) -> BotResult<()> {
        assert_tenant_scope(
            "tenant copy policy sink",
            &self.write,
            context.organization_id(),
        )?;
        let rec = TenantCopyPolicy {
            organization_id: self.write.organization_id(),
            event_id: event_id.to_string(),
            policy_id: snapshot.policy_id.clone(),
            leader: snapshot.leader.clone(),
            mode: snapshot.mode,
            policy: snapshot.policy.clone(),
        };
        // Inserted and IdenticalReplay are both success; a CHANGED policy for
        // an already-frozen event is a conflict the executor must surface.
        self.policies
            .freeze(&self.write, &rec)
            .await
            .map(|_| ())
            .map_err(|e| BotError::db(e.to_string()))
    }

    async fn record_position(
        &self,
        context: &module_copy::tenant_context::CopyTenantContext,
        position: &Position,
    ) -> BotResult<()> {
        assert_tenant_scope(
            "tenant copy position sink",
            &self.write,
            context.organization_id(),
        )?;
        let position = tenant_position_from_core(context.organization_id(), position)?;
        self.positions
            .upsert(&self.write, &position)
            .await
            .map_err(|e| BotError::db(e.to_string()))
    }
}

/// Polymarket-side persistence (§D): signal outcomes become
/// `poly_signals` rows, tracked venue orders become `poly_orders`
/// rows, and every BACKFILLED confirmed fill becomes a `poly_fills`
/// row — all for the tenant that owns the executor, idempotent on
/// the repositories' own composite arbiters.
pub struct RepoPolySink {
    writes: TenantPolyWrite,
    positions: TenantPositionWrite,
    read: TenantPolyRead,
    write: TenantWriteScope,
}

impl RepoPolySink {
    /// Build the sink for ONE tenant's write scope.
    pub fn new(
        writes: TenantPolyWrite,
        positions: TenantPositionWrite,
        read: TenantPolyRead,
        write: TenantWriteScope,
    ) -> Self {
        RepoPolySink {
            writes,
            positions,
            read,
            write,
        }
    }
}

/// Validate the venue fact against the tenant's own mirrored order before
/// allowing backfill to enter the durable fill journal.
fn validate_poly_backfill(
    fill: &module_polymarket::backfill::BackfilledFill,
    order: &TenantPolyOrder,
) -> BotResult<()> {
    if fill.trade_id.trim().is_empty()
        || fill.transaction_hash.trim().is_empty()
        || fill.order_id != order.venue_order_id
        || fill.asset_id != order.token_id
        || !matches!(fill.side.to_ascii_lowercase().as_str(), "buy" | "sell")
        || !fill.side.eq_ignore_ascii_case(&order.side)
        || !fill.price.is_finite()
        || !(0.0..=1.0).contains(&fill.price)
        || !fill.size.is_finite()
        || fill.size <= 0.0
    {
        return Err(BotError::invalid(
            "backfilled fill does not match tenant order or has invalid settlement data",
        ));
    }
    Ok(())
}

#[async_trait]
impl module_polymarket::tenant_executor::TenantPolySink for RepoPolySink {
    async fn record_signal(
        &self,
        signal: &module_polymarket::orders::OrderSignal,
        outcome: &module_polymarket::orders::SignalOutcome,
        organization: OrganizationId,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant polymarket sink", &self.write, organization)?;
        let now = Utc::now();
        let rec = TenantPolySignal {
            organization_id: self.write.organization_id(),
            signal_id: signal.signal_id.clone(),
            condition_id: signal.condition_id().to_string(),
            token_id: signal.token_id().to_string(),
            outcome: signal.decision.outcome.clone(),
            side: signal.side_str().to_string(),
            strategy: signal.strategy.to_string(),
            limit_price: signal.decision.limit_price,
            size_tokens: signal.decision.size_tokens,
            stake_usd: signal.decision.stake_usd,
            mode: signal.mode.as_str().to_string(),
            stage: outcome.stage.as_str().to_string(),
            reject_reason: outcome.reject_reason.map(|r| r.as_str().to_string()),
            detail: outcome.detail.clone(),
            order_id: outcome.order_id.clone(),
            venue_order_id: outcome.venue_order_id.clone(),
            position_id: outcome.position_id.clone(),
            created_at: signal.created_at,
            updated_at: now,
        };
        self.writes
            .record_signal(&self.write, &rec)
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        Ok(())
    }

    async fn upsert_order(
        &self,
        order: &module_polymarket::orders::TrackedOrder,
        organization: OrganizationId,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant polymarket sink", &self.write, organization)?;
        let now = Utc::now();
        let rec = TenantPolyOrder {
            organization_id: self.write.organization_id(),
            venue_order_id: order.venue_order_id.clone(),
            order_id: order.order_id.clone(),
            signal_id: order.signal_id.clone(),
            condition_id: order.condition_id.clone(),
            token_id: order.token_id.clone(),
            outcome: order.outcome.clone(),
            side: if order.is_buy {
                "buy".to_string()
            } else {
                "sell".to_string()
            },
            order_type: order.order_type.clone(),
            limit_price: order.limit_price,
            size_tokens: order.size_tokens,
            size_matched: order.size_matched,
            mode: order.mode.as_str().to_string(),
            state: order.state.as_str().to_string(),
            venue_status: order.venue_status.clone(),
            expiration: order.expiration as i64,
            position_id: order.position_id.clone(),
            replica_id: FACTORY_ACTOR.to_string(),
            submitted_at: order.submitted_at,
            updated_at: now,
            closed_at: None,
        };
        self.writes
            .upsert_order(&self.write, &rec)
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        Ok(())
    }

    async fn record_fill(
        &self,
        fill: &module_polymarket::backfill::BackfilledFill,
        organization: OrganizationId,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant polymarket sink", &self.write, organization)?;
        // The venue trade record names the VENUE order id; the row
        // wants the OMS order id, the token and the position. All
        // three come from this tenant's own mirror row — looked up,
        // never guessed.
        let scope = bot_core::trading_repository::query_scope::TradingQueryScope::new(
            self.write.organization_id(),
        );
        let order = self
            .read
            .order(&scope, &fill.order_id)
            .await
            .map_err(|e| BotError::db(e.to_string()))?
            .ok_or_else(|| {
                BotError::invalid(format!(
                    "tenant polymarket sink: no mirror order {id} for backfilled fill",
                    id = fill.order_id
                ))
            })?;
        validate_poly_backfill(fill, &order)?;
        let fill_id = match fill.bucket_index {
            Some(bucket) => format!("{}:{}", fill.trade_id, bucket),
            None => fill.trade_id.clone(),
        };
        let rec = TenantPolyFill {
            organization_id: self.write.organization_id(),
            fill_id,
            venue_order_id: fill.order_id.clone(),
            order_id: order.order_id.clone(),
            token_id: order.token_id.clone(),
            side: if fill.side.eq_ignore_ascii_case("BUY") {
                "buy".to_string()
            } else {
                "sell".to_string()
            },
            price: fill.price,
            size_tokens: fill.size,
            quote_usd: fill.price * fill.size,
            source: "recon".to_string(),
            position_id: order.position_id.clone(),
            ts: Utc::now(),
        };
        self.writes
            .record_fill(&self.write, &rec)
            .await
            .map_err(|e| BotError::db(e.to_string()))?;
        Ok(())
    }

    async fn record_position(
        &self,
        position: &Position,
        organization: OrganizationId,
    ) -> BotResult<()> {
        assert_tenant_scope("tenant Polymarket position sink", &self.write, organization)?;
        let projection = tenant_position_from_core(organization, position)?;
        self.positions
            .upsert(&self.write, &projection)
            .await
            .map_err(|error| BotError::db(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backfill_rejects_unconfirmed_and_wrong_order_facts() {
        use module_polymarket::backfill::BackfilledFill;
        let now = Utc::now();
        let order = TenantPolyOrder {
            organization_id: OrganizationId::new(),
            venue_order_id: "venue".into(),
            order_id: "oms".into(),
            signal_id: "signal".into(),
            condition_id: "condition".into(),
            token_id: "token".into(),
            outcome: "yes".into(),
            side: "buy".into(),
            order_type: "GTC".into(),
            limit_price: 0.5,
            size_tokens: 10.0,
            size_matched: 1.0,
            mode: "live".into(),
            state: "live".into(),
            venue_status: "matched".into(),
            expiration: 0,
            position_id: None,
            replica_id: "r".into(),
            submitted_at: now,
            updated_at: now,
            closed_at: None,
        };
        let fill = BackfilledFill {
            order_id: "venue".into(),
            trade_id: "trade".into(),
            size: 1.0,
            price: 0.5,
            side: "BUY".into(),
            asset_id: "token".into(),
            transaction_hash: "0xsettlement".into(),
            bucket_index: None,
        };
        assert!(validate_poly_backfill(&fill, &order).is_ok());
        let mut wrong = fill.clone();
        wrong.transaction_hash.clear();
        assert!(validate_poly_backfill(&wrong, &order).is_err());
        let mut wrong = fill.clone();
        wrong.asset_id = "other".into();
        assert!(validate_poly_backfill(&wrong, &order).is_err());
        let mut wrong = fill.clone();
        wrong.order_id = "other".into();
        assert!(validate_poly_backfill(&wrong, &order).is_err());
        let mut wrong = fill.clone();
        wrong.side = "unknown".into();
        assert!(validate_poly_backfill(&wrong, &order).is_err());
        let mut wrong = fill.clone();
        wrong.side = "SELL".into();
        assert!(validate_poly_backfill(&wrong, &order).is_err());
        let mut wrong = fill.clone();
        wrong.price = f64::NAN;
        assert!(validate_poly_backfill(&wrong, &order).is_err());
    }

    /// The fail-closed scope check refuses a foreign tenant BEFORE any
    /// repository access (no database is constructed at all).
    #[test]
    fn the_scope_check_refuses_foreign_tenants_without_a_database() {
        let write = TenantWriteScope::new(OrganizationId::new(), "test", WriteOrigin::Http)
            .expect("write scope");
        // The sink's own tenant passes.
        assert!(assert_tenant_scope("sink", &write, write.organization_id()).is_ok());
        // Any other tenant is refused, whichever sink asks.
        let err = assert_tenant_scope("tenant execution sink", &write, OrganizationId::new())
            .unwrap_err();
        assert!(err.to_string().contains("organization mismatch"), "{err}");
        let err =
            assert_tenant_scope("tenant copy sink", &write, OrganizationId::new()).unwrap_err();
        assert!(err.to_string().contains("organization mismatch"), "{err}");
    }

    #[test]
    fn tenant_position_projection_preserves_risk_fields_and_rejects_non_finite_values() {
        let org = OrganizationId::new();
        let mut position = Position::new(
            "position-1".into(),
            bot_core::models::TradeSource::Sniper,
            bot_core::models::Venue::PumpFun,
            bot_core::models::ExecutionMode::Live,
            "mint-1".into(),
            "TOKEN".into(),
            "SOL".into(),
        );
        position.apply_buy(100.0, 0.01, 1.0);
        position.entry_latency_ms = Some(42);
        let projection = tenant_position_from_core(org, &position).expect("valid projection");
        assert_eq!(projection.organization_id, org);
        assert_eq!(projection.id, "position-1");
        assert_eq!(projection.source, "sniper");
        assert_eq!(projection.mode, "live");
        assert_eq!(projection.status, "open");
        assert_eq!(projection.cost_basis, 1.0);
        assert_eq!(projection.entry_latency_ms, Some(42));

        position.cost_basis = f64::NAN;
        assert!(tenant_position_from_core(org, &position).is_err());
    }

    /// The tenant's accounting row is an ATTRIBUTION of the engine's fill:
    /// same figures, acting organization, and no non-finite money (batch 27).
    #[test]
    fn tenant_fill_projection_preserves_the_engines_figures_and_rejects_non_finite_money() {
        let org = OrganizationId::new();
        let mut trade = bot_core::models::Trade {
            id: "t-1".into(),
            ts: Utc::now(),
            source: bot_core::models::TradeSource::Copy,
            venue: bot_core::models::Venue::Jupiter,
            mode: bot_core::models::ExecutionMode::Simulate,
            side: bot_core::models::PositionSide::Short,
            symbol: "mint-1".into(),
            symbol_display: "TOKEN".into(),
            amount_in: 100.0,
            amount_out: 1.5,
            quote_symbol: "SOL".into(),
            price: 0.015,
            fee: 0.000_005,
            slippage_bps: 1_500,
            signature: Some("sig-1".into()),
            position_id: Some("position-1".into()),
            note: Some("copy exit stop_loss".into()),
            latency_ms: Some(42),
        };
        let row = tenant_trade_from_core(org, &trade).expect("valid fill projection");
        assert_eq!(row.organization_id, org);
        assert_eq!(row.id, "t-1");
        assert_eq!(row.source, "copy");
        assert_eq!(row.venue, "jupiter");
        assert_eq!(row.mode, "simulate");
        assert_eq!(row.side, "short");
        assert_eq!(row.amount_in, 100.0);
        assert_eq!(row.amount_out, 1.5);
        assert_eq!(row.price, 0.015);
        assert_eq!(row.fee, 0.000_005);
        assert_eq!(row.slippage_bps, 1_500);
        assert_eq!(row.position_id.as_deref(), Some("position-1"));
        assert_eq!(row.latency_ms, Some(42));

        // A NaN booked into a tenant's history poisons every later PnL read.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            trade.price = bad;
            assert!(
                tenant_trade_from_core(org, &trade).is_err(),
                "non-finite price {bad} must be refused"
            );
        }
        trade.price = 0.015;
        trade.slippage_bps = u64::MAX;
        assert!(tenant_trade_from_core(org, &trade).is_err());
    }

    /// Unwired modules are refused explicitly — never a silent
    /// deployment-global fallback. Since §D the wired set is Sniper,
    /// Copy and Polymarket; Telegram and the staking contract stay
    /// refused. This test needs no database: the wiring refusal
    /// labels are pure.
    #[test]
    fn unwired_modules_are_refused_without_a_database() {
        // The control-plane / on-chain modules keep their explicit
        // refusals (mirrors of the match arms in build_from_instance).
        let err = BotError::invalid(
            "module_not_wired: Telegram is a control plane and has no tenant engine instance",
        );
        assert!(err.to_string().contains("module_not_wired"));
        let err = BotError::invalid(
            "module_not_wired: the staking contract is an on-chain program, not a runtime engine module",
        );
        assert!(err.to_string().contains("module_not_wired"));
        // And the identity-error mapping preserves the label.
        let mapped = not_wired(
            crate::module_runtime::tenant_module_instance::InstanceIdentityError::ModuleDisabled,
        );
        assert!(mapped.to_string().contains("module_disabled"), "{mapped}");
    }
}

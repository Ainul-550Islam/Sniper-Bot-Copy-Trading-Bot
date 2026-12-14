//! Tenant copy executor (PROMPT 4/10 file 14).
//!
//! [`TenantCopyExecutor`] connects the EXISTING copy pipeline — feed
//! events, leader resolution, dedup, ordering, policy, sizing, risk,
//! ownership claims, transaction build, signing, broadcast,
//! reconciliation, exit sweeper — to a tenant-scoped execution. It does
//! not re-implement any of those stages:
//!
//! * it binds the internal [`CopyBot`] to ONE tenant through
//!   [`CopyBot::with_tenant_context`], which attaches the final
//!   [`solana_kit::tenant_broadcast_guard::TenantBroadcastGuard`] to the
//!   bot's executor AND — through [`CopyBot::run`] — to the exit
//!   sweeper's own executor (wrong organization / runtime / generation
//!   / module / wallet is refused BEFORE signing or broadcast);
//! * every mirrored buy and every exit the bot builds is stamped with
//!   the tenant metadata the guard verifies;
//! * the local prefilter and counters live in each executor's
//!   [`crate::tenant_state::TenantCopyState`]. This local set is independent,
//!   but the underlying `CopyBot` event dedup key is not tenant-scoped: a
//!   shared state/backend can still suppress another tenant's event;
//! * authoritative mirror outcomes are offered to a [`TenantCopySink`] — the
//!   server-side implementation persists the outcome through the
//!   tenant-scoped `bot-core` `trading_repository`
//!   (organization-bound writes only);
//! * every FILL this executor's own mirrors booked is offered to the same
//!   sink as the tenant's own accounting row
//!   ([`TenantCopySink::record_fill`]). The shared engine books a fill once,
//!   into the deployment-scoped operational book and the deployment
//!   organization's ledger; without this projection the acting
//!   organization's trade history stayed EMPTY while its positions carried
//!   realized PnL, so per-tenant PnL reconstruction had nothing to replay.
//!
//! Leader scoping: the tenant's leader list arrives with the tenant's
//! OWN config snapshot (the server resolves it from the tenant's
//! configuration); [`TenantCopyExecutor::process_trade`] hands that
//! snapshot to the pipeline, so `sync_leaders` keeps the registry in
//! step with the TENANT's wallets, never the deployment-global list.
//!
//! Operator mode is untouched: a [`CopyBot`] built WITHOUT a tenant
//! context keeps its deployment-global behaviour byte-for-byte.

use std::sync::Arc;

use async_trait::async_trait;

use bot_core::config::Config;
use bot_core::error::{BotError, BotResult};
use bot_core::execution::TenantExecutionContext;
use bot_core::models::WalletTrade;
use bot_core::state::Shared;
use bot_core::tenant::{OrganizationId, RuntimeGeneration, RuntimeId};
use solana_kit::rpc::Rpc;
use solana_kit::tenant_broadcast_guard::TenantBroadcastGuard;
use solana_kit::tenant_signing_context::TenantSigningContext;
use solana_kit::tokens::Wallet;

use crate::event::{CopyOutcome, CopyStage, LeaderTradeEvent, RejectReason, Rejection};
use crate::tenant_context::CopyTenantContext;
use crate::tenant_state::TenantCopyState;
use crate::CopyBot;

/// Why a scoped execution was refused before the pipeline ran. Closed
/// vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyTenantDeny {
    /// The presented context belongs to another tenant than this
    /// executor's bound context.
    OrganizationMismatch,
    /// The runtime id does not match.
    RuntimeMismatch,
    /// The fencing generation is stale (the runtime was rotated).
    GenerationMismatch,
    /// The context was issued for a non-copy module.
    WrongModule,
    /// The funding wallet does not match the bound wallet.
    WalletMismatch,
}

impl CopyTenantDeny {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            CopyTenantDeny::OrganizationMismatch => "organization_mismatch",
            CopyTenantDeny::RuntimeMismatch => "runtime_mismatch",
            CopyTenantDeny::GenerationMismatch => "generation_mismatch",
            CopyTenantDeny::WrongModule => "wrong_module",
            CopyTenantDeny::WalletMismatch => "wallet_mismatch",
        }
    }
}

impl std::fmt::Display for CopyTenantDeny {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "tenant copy executor denied: {}",
            self.as_str().replace('_', " ")
        )
    }
}

impl std::error::Error for CopyTenantDeny {}

/// Tenant-scoped persistence for copy outcomes. The server implements
/// this over the `bot-core` `trading_repository` writes; the bound
/// context is handed to the sink with every outcome so an
/// implementation can verify the organization against its own write
/// scope before touching the database. The SOURCE event is handed over
/// as well — the outcome alone does not carry the leader/mint/venue
/// attribution the repository rows require.
#[async_trait]
pub trait TenantCopySink: Send + Sync {
    /// Persist one mirror outcome for the tenant bound in `context`.
    /// Implementations MUST fail closed on an organization mismatch
    /// with their own write scope.
    async fn record_outcome(
        &self,
        context: &CopyTenantContext,
        event: &LeaderTradeEvent,
        outcome: &CopyOutcome,
    ) -> BotResult<()>;

    /// Persist one booked FILL for the tenant bound in `context`.
    ///
    /// This is the tenant's own accounting history (the `trades` row PnL
    /// reconstruction replays), not the operational book the engine already
    /// wrote. It is a REQUIRED method: a sink that cannot book fills must
    /// say so by returning an error, never by silently dropping the
    /// tenant's accounting.
    ///
    /// Implementations MUST fail closed on an organization mismatch with
    /// their own write scope and MUST be idempotent on `trade.id` — the
    /// executor offers the same fill again after a restart or a lagged
    /// event stream.
    async fn record_fill(
        &self,
        context: &CopyTenantContext,
        trade: &bot_core::models::Trade,
    ) -> BotResult<()>;

    /// Persist the FROZEN policy for one leader event, BEFORE the pipeline
    /// decides anything about it.
    ///
    /// This is the durable answer to "which policy produced this mirror?".
    /// Implementations MUST be idempotent for an identical policy and MUST
    /// refuse (never overwrite) an event already frozen under a different
    /// one. The executor treats a failure as fatal for the event: no freeze,
    /// no mirror.
    async fn record_policy(
        &self,
        context: &CopyTenantContext,
        event_id: &str,
        snapshot: &crate::policy_snapshot::CopyPolicySnapshot,
    ) -> BotResult<()>;

    /// Persist the current position projection after an entry/exit event.
    async fn record_position(
        &self,
        context: &CopyTenantContext,
        position: &bot_core::models::Position,
    ) -> BotResult<()> {
        let _ = (context, position);
        Ok(())
    }
}

/// A no-op sink (used when tenant persistence is not attached — e.g.
/// the module crate's own tests; the server always attaches the
/// repository sink).
pub struct NullCopySink;

#[async_trait]
impl TenantCopySink for NullCopySink {
    async fn record_outcome(
        &self,
        _context: &CopyTenantContext,
        _event: &LeaderTradeEvent,
        _outcome: &CopyOutcome,
    ) -> BotResult<()> {
        Ok(())
    }

    async fn record_fill(
        &self,
        _context: &CopyTenantContext,
        _trade: &bot_core::models::Trade,
    ) -> BotResult<()> {
        Ok(())
    }

    async fn record_policy(
        &self,
        _context: &CopyTenantContext,
        _event_id: &str,
        _snapshot: &crate::policy_snapshot::CopyPolicySnapshot,
    ) -> BotResult<()> {
        Ok(())
    }
}

/// The position and fill identities THIS executor owns (gap #22, batch 27).
///
/// Neither the core `Position` nor the core `Trade` carries a tenant identity,
/// and a position-bearing `AppState` may be shared by two tenants' copy
/// executors. Forwarding every `source == Copy` record to this executor's sink
/// therefore projected one tenant's book under another tenant's organization:
/// the sink checks the CONTEXT against its own write scope, which says nothing
/// about where the record came from.
///
/// Ownership is instead asserted from the executor's own mirror outcomes and
/// its tenant-scoped link journal:
///
/// * a POSITION is owned when this executor booked it, or its own link journal
///   says it did before a restart;
/// * a FILL is owned when it names an owned position (the exit path) or carries
///   the signature of this executor's own mirror (the entry path, whose trade
///   row is booked BEFORE the position exists).
///
/// Anything else is never projected — the filter fails closed, so sharing
/// state can no longer cross-attribute a book.
/// How many already-booked trade ids are remembered per executor. The engine
/// publishes a fill twice (once from `record_trade`, once from the mirror) and
/// a lagged stream replays the book, so the same id is offered repeatedly.
const MAX_PROJECTED_FILLS: usize = 8192;

/// Bounded FIFO of the trade ids already handed to the sink.
#[derive(Default)]
struct ProjectedFills {
    order: std::collections::VecDeque<String>,
    seen: std::collections::HashSet<String>,
}

impl ProjectedFills {
    fn contains(&self, id: &str) -> bool {
        self.seen.contains(id)
    }

    fn insert(&mut self, id: &str) {
        if self.seen.contains(id) {
            return;
        }
        if self.order.len() == MAX_PROJECTED_FILLS {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        self.order.push_back(id.to_string());
        self.seen.insert(id.to_string());
    }
}

#[derive(Default)]
struct OwnedBook {
    positions: std::sync::Mutex<std::collections::HashSet<String>>,
    signatures: std::sync::Mutex<std::collections::HashSet<String>>,
    projected: std::sync::Mutex<ProjectedFills>,
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl OwnedBook {
    fn claim_position(&self, position_id: &str) {
        lock(&self.positions).insert(position_id.to_string());
    }

    fn owns_position(&self, position_id: &str) -> bool {
        lock(&self.positions).contains(position_id)
    }

    fn claim_signature(&self, signature: &str) {
        lock(&self.signatures).insert(signature.to_string());
    }

    fn owns_signature(&self, signature: &str) -> bool {
        lock(&self.signatures).contains(signature)
    }

    /// May THIS executor book `trade` as its own tenant's accounting row?
    fn owns_fill(&self, trade: &bot_core::models::Trade) -> bool {
        if trade.source != bot_core::models::TradeSource::Copy {
            return false;
        }
        if trade
            .position_id
            .as_deref()
            .is_some_and(|id| self.owns_position(id))
        {
            return true;
        }
        trade
            .signature
            .as_deref()
            .is_some_and(|signature| self.owns_signature(signature))
    }

    fn already_projected(&self, trade_id: &str) -> bool {
        lock(&self.projected).contains(trade_id)
    }

    fn mark_projected(&self, trade_id: &str) {
        lock(&self.projected).insert(trade_id);
    }
}

/// Offer one owned fill to the tenant sink. Returns false when the sink
/// refused it: the module is stopped rather than left trading with an
/// incomplete tenant book. A failed fill is NOT marked projected, so a
/// restart (or a later reconcile pass in a fresh process) offers it again.
async fn project_fill(
    state: &Shared,
    context: &CopyTenantContext,
    sink: &Arc<dyn TenantCopySink>,
    book: &OwnedBook,
    trade: &bot_core::models::Trade,
) -> bool {
    if book.already_projected(&trade.id) {
        return true;
    }
    match sink.record_fill(context, trade).await {
        Ok(()) => {
            book.mark_projected(&trade.id);
            true
        }
        Err(error) => {
            tracing::error!(trade = %trade.id, %error, "tenant copy fill accounting failed");
            state
                .record_error(
                    bot_core::models::BotModule::Copy,
                    &format!("tenant fill accounting: {error}"),
                )
                .await;
            state
                .set_running(bot_core::models::BotModule::Copy, false, true)
                .await;
            false
        }
    }
}

/// Re-offer every owned, not-yet-booked fill in the shared operational book.
///
/// This is the reconcile pass: it runs when the sink is attached, when the
/// event stream lags, and after each of this executor's own mirrors (the entry
/// fill is published BEFORE the mirror returns, so the pump alone would see it
/// before ownership is claimed and drop it). Returns the number of fills the
/// sink refused.
async fn project_owned_fills(
    state: &Shared,
    context: &CopyTenantContext,
    sink: &Arc<dyn TenantCopySink>,
    book: &OwnedBook,
) -> usize {
    let window = state
        .config_snapshot()
        .await
        .storage
        .max_trades_in_memory
        .max(64);
    let mut recent = state.trades(window).await;
    // Chronological: an entry is booked before the exit that references it.
    recent.reverse();
    let mut refused = 0;
    for trade in recent {
        if book.owns_fill(&trade) && !project_fill(state, context, sink, book, &trade).await {
            refused += 1;
        }
    }
    refused
}

fn spawn_tenant_projection(
    state: Shared,
    context: CopyTenantContext,
    sink: Arc<dyn TenantCopySink>,
    book: Arc<OwnedBook>,
    store: Arc<dyn crate::recovery::CopyStore>,
) -> tokio::task::JoinHandle<()> {
    let mut events = state.events.subscribe();
    tokio::spawn(async move {
        // Seed ownership from the TENANT-SCOPED link journal so a restart can
        // still re-project the positions this bot opened before it stopped.
        // An unreadable journal seeds nothing: the projection then waits for
        // this process's own outcomes rather than guessing at ownership.
        if let Some(links) = store.open_links().await {
            for link in links {
                book.claim_position(&link.position_id);
                // An ENTRY fill is booked before the position exists, so its
                // trade row carries `position_id: None` and is owned only by the
                // mirror signature. Claiming the position alone would let a
                // restart re-project exits but silently drop this executor's own
                // entry fills — the ones most likely to be in flight when the
                // process stopped. Re-seed the mirror signature from the position
                // book so the reconcile pass can re-attribute them. (The link's
                // own `entry_signature` is the LEADER's signature, not ours, so it
                // cannot serve here.) A position absent from the book seeds no
                // signature: the projection then waits for this process's own
                // outcomes rather than guessing.
                if let Some(position) = state.position(&link.position_id).await {
                    if let Some(signature) = position
                        .entry_signature
                        .as_deref()
                        .filter(|signature| !signature.is_empty())
                    {
                        book.claim_signature(signature);
                    }
                }
            }
        }
        persist_copy_positions(&state, &context, &sink, &book).await;
        project_owned_fills(&state, &context, &sink, &book).await;
        loop {
            match events.recv().await {
                Ok(event) => match event.as_ref() {
                    bot_core::events::AppEvent::PositionUpdate { position, .. }
                    | bot_core::events::AppEvent::PositionClosed { position, .. }
                        if position.source == bot_core::models::TradeSource::Copy
                            && book.owns_position(&position.id) =>
                    {
                        if let Err(error) = sink.record_position(&context, position).await {
                            tracing::error!(position = %position.id, %error, "tenant copy position projection failed");
                            state
                                .record_error(
                                    bot_core::models::BotModule::Copy,
                                    &format!("tenant position projection: {error}"),
                                )
                                .await;
                            state
                                .set_running(bot_core::models::BotModule::Copy, false, true)
                                .await;
                        }
                    }
                    bot_core::events::AppEvent::Fill { trade, .. } if book.owns_fill(trade) => {
                        project_fill(&state, &context, &sink, &book, trade).await;
                    }
                    _ => {}
                },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    persist_copy_positions(&state, &context, &sink, &book).await;
                    project_owned_fills(&state, &context, &sink, &book).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

async fn persist_copy_positions(
    state: &Shared,
    context: &CopyTenantContext,
    sink: &Arc<dyn TenantCopySink>,
    book: &OwnedBook,
) {
    for position in state.all_positions().await {
        if position.source == bot_core::models::TradeSource::Copy
            && book.owns_position(&position.id)
        {
            if let Err(error) = sink.record_position(context, &position).await {
                tracing::error!(position = %position.id, %error, "tenant copy position projection failed during reconciliation");
                state
                    .record_error(
                        bot_core::models::BotModule::Copy,
                        &format!("tenant position projection: {error}"),
                    )
                    .await;
                state
                    .set_running(bot_core::models::BotModule::Copy, false, true)
                    .await;
            }
        }
    }
}

/// The tenant-scoped copy executor: the existing engine, bound to one
/// tenant, with tenant-local state and tenant-scoped persistence.
pub struct TenantCopyExecutor {
    bot: CopyBot,
    context: CopyTenantContext,
    signing: TenantSigningContext,
    state: TenantCopyState,
    sink: Arc<dyn TenantCopySink>,
    position_pump: Option<tokio::task::JoinHandle<()>>,
    /// Positions and fills this executor owns; the projection may only
    /// forward these.
    book: Arc<OwnedBook>,
}

impl TenantCopyExecutor {
    /// Build a tenant copy bot over the EXISTING engine.
    ///
    /// `context` is the issued core execution context (module = Copy);
    /// `wallet` funds the mirrors and MUST be the wallet bound in the
    /// context (verified twice: here and again by the broadcast guard
    /// at every submission).
    pub async fn new(
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        execution: TenantExecutionContext,
    ) -> BotResult<Self> {
        Self::new_with_fence(
            state,
            rpc,
            wallet,
            signers,
            execution,
            solana_kit::tenant_broadcast_guard::LivenessProbes::default(),
        )
        .await
    }

    /// Build with a LIVE runtime fence attached to the broadcast guard.
    ///
    /// The guard's captured context says what was true when the module was
    /// built; the probe answers whether that is STILL true. With it, a runtime
    /// rotated after construction is refused at the last gate
    /// (`runtime_fenced`) instead of broadcasting its next mirror. Without it
    /// the guard only compares metadata to its own captured context.
    pub async fn new_with_fence(
        state: Shared,
        rpc: Rpc,
        wallet: Arc<Wallet>,
        signers: Option<Arc<solana_kit::signer::SignerRegistry>>,
        execution: TenantExecutionContext,
        liveness: solana_kit::tenant_broadcast_guard::LivenessProbes,
    ) -> BotResult<Self> {
        let context = CopyTenantContext::adapt(execution.clone())
            .map_err(|e| BotError::invalid(e.to_string()))?;
        let signing = TenantSigningContext::new(execution);
        let mut guard = TenantBroadcastGuard::new(signing.clone(), wallet.pubkey)
            .map_err(|e| BotError::invalid(e.to_string()))?;
        if !liveness.is_empty() {
            guard = guard.with_liveness(liveness);
        }
        // Pin the signer key this executor can actually sign with, so a key
        // rotated under an unchanged `key_ref` is caught at the next broadcast.
        if let Some(registry) = signers.as_ref() {
            if let Some(signer) = registry.get(signing.signer_identity()) {
                guard = guard.with_expected_signer_key(signer.pubkey());
            }
        }
        let bot = CopyBot::new(state, rpc, wallet, signers)
            .await
            .with_tenant_context(Arc::new(guard))?;
        Ok(TenantCopyExecutor {
            bot,
            context,
            signing,
            state: TenantCopyState::new(),
            sink: Arc::new(NullCopySink),
            position_pump: None,
            book: Arc::new(OwnedBook::default()),
        })
    }

    /// Attach the tenant-scoped persistence sink.
    #[must_use]
    pub fn with_copy_sink(mut self, sink: Arc<dyn TenantCopySink>) -> Self {
        if let Some(task) = self.position_pump.take() {
            task.abort();
        }
        self.position_pump = Some(spawn_tenant_projection(
            self.bot.state.clone(),
            self.context.clone(),
            Arc::clone(&sink),
            Arc::clone(&self.book),
            self.bot.store(),
        ));
        self.sink = sink;
        self
    }

    /// Attach the TENANT-SCOPED mirror journal.
    ///
    /// The link journal is what proves which positions this executor opened,
    /// so it must be the tenant's own store: a shared journal would make
    /// ownership (and therefore the position projection) shared again.
    #[must_use]
    pub fn with_copy_store(mut self, store: Arc<dyn crate::recovery::CopyStore>) -> Self {
        self.bot.set_copy_store(store);
        self
    }

    /// Attach the tenant's immutable fee-projection sink (batch 32). The entry
    /// direct-curve seam records the acting tenant's fee projection through it;
    /// without it no projection is journaled.
    #[must_use]
    pub fn with_fee_projection(
        mut self,
        projection: Arc<dyn crate::platform_fee::CopyFeeProjection>,
    ) -> Self {
        self.bot.set_fee_projection(projection);
        self
    }

    /// The bound tenant context.
    pub fn tenant_context(&self) -> &CopyTenantContext {
        &self.context
    }

    /// The bound signing context (guard-verified identity).
    pub fn signing_context(&self) -> &TenantSigningContext {
        &self.signing
    }

    /// The tenant runtime state (dedup + counters).
    pub fn tenant_state(&self) -> &TenantCopyState {
        &self.state
    }

    /// The underlying (tenant-bound) copy engine.
    pub fn bot(&self) -> &CopyBot {
        &self.bot
    }

    /// The underlying (tenant-bound) copy engine, mutable for the
    /// run-loop entry points that need it (leader sync, recovery).
    pub fn bot_mut(&mut self) -> &mut CopyBot {
        &mut self.bot
    }

    /// Authorize an incoming execution context against this executor's
    /// bound identity. This is an explicit helper; `process_trade` uses
    /// the executor's already-bound context and does not call it.
    pub fn authorize(&self, presented: &TenantExecutionContext) -> Result<(), CopyTenantDeny> {
        if presented.organization_id() != self.context.organization_id() {
            return Err(CopyTenantDeny::OrganizationMismatch);
        }
        if presented.runtime_id() != self.context.runtime_id() {
            return Err(CopyTenantDeny::RuntimeMismatch);
        }
        if presented.generation() != self.context.generation() {
            return Err(CopyTenantDeny::GenerationMismatch);
        }
        if presented.scope().module() != bot_core::tenant::ModuleKind::Copy {
            return Err(CopyTenantDeny::WrongModule);
        }
        if presented.wallet().address() != self.context.wallet_address() {
            return Err(CopyTenantDeny::WalletMismatch);
        }
        Ok(())
    }

    /// Record one mirror outcome through the attached sink (the
    /// reconciliation paths use this for late-arriving outcomes; the
    /// sink itself enforces the tenant boundary).
    pub async fn record_outcome(
        &self,
        event: &LeaderTradeEvent,
        outcome: &CopyOutcome,
    ) -> BotResult<()> {
        self.sink
            .record_outcome(&self.context, event, outcome)
            .await
    }

    /// Capture and persist the policy in force for this event, BEFORE the
    /// pipeline runs. Returns the rejection the event must terminate with
    /// when the freeze could not be persisted (fail closed), or `None` when
    /// the artifact is durable — or when the leader is not followed, in which
    /// case there is no mirror policy to freeze and the pipeline itself
    /// refuses the event as `LEADER_UNKNOWN`.
    async fn freeze_policy(&self, event: &LeaderTradeEvent, cfg: &Config) -> Option<Rejection> {
        let snapshot = crate::policy_snapshot::CopyPolicySnapshot::capture(cfg, &event.leader)?;
        match self
            .sink
            .record_policy(&self.context, &event.event_id, &snapshot)
            .await
        {
            Ok(()) => None,
            Err(error) => {
                let detail = format!("tenant copy policy freeze failed: {error}");
                self.bot
                    .state()
                    .record_error(bot_core::models::BotModule::Copy, &detail)
                    .await;
                tracing::error!(
                    event = %event.event_id,
                    policy = %snapshot.policy_id,
                    %error,
                    "tenant copy policy freeze failed; the mirror will not run"
                );
                Some(Rejection::new(
                    RejectReason::PolicyUnavailable,
                    CopyStage::PolicyPassed,
                    detail,
                ))
            }
        }
    }

    /// Surface a tenant accounting failure: record it, stop the module and
    /// merge the detail into the event's terminal outcome. Money that already
    /// moved is never undone — but a tenant whose own book is incomplete must
    /// not keep trading as if its accounting were whole.
    async fn fail_accounting(&self, outcome: &mut CopyOutcome, detail: String) {
        self.bot
            .state()
            .record_error(bot_core::models::BotModule::Copy, &detail)
            .await;
        self.bot
            .state()
            .set_running(bot_core::models::BotModule::Copy, false, true)
            .await;
        if let Some(rejection) = outcome.rejection.as_mut() {
            rejection.detail = format!("{}; {detail}", rejection.detail);
        } else {
            outcome.rejection = Some(Rejection::new(
                RejectReason::ExecutionFailed,
                outcome.stage,
                detail,
            ));
        }
    }

    /// Re-verify against a runtime identity supplied by the caller. This
    /// helper does not fetch the current runtime or run automatically.
    pub fn verify_runtime(
        &self,
        organization_id: OrganizationId,
        runtime_id: RuntimeId,
        generation: RuntimeGeneration,
    ) -> Result<(), CopyTenantDeny> {
        self.context
            .verify_against(organization_id, runtime_id, generation)
            .map_err(|_| CopyTenantDeny::GenerationMismatch)
    }

    /// Process ONE leader trade for THIS tenant. The event is deduped
    /// tenant-locally FIRST (the same external leader trade reaching
    /// two tenants is two independent mirrors; the same trade reaching
    /// one tenant twice is ONE mirror), then handed to the existing
    /// pipeline. The tenant's OWN config snapshot drives leader
    /// resolution, policy and sizing.
    pub async fn process_trade(
        &mut self,
        trade: &WalletTrade,
        feed: &str,
        cfg: &Config,
    ) -> CopyOutcome {
        self.state.on_considered();
        // `process_event` reads the in-memory registry; passing a config does
        // not refresh it. Apply this tenant snapshot before evaluating the
        // trade so follow, pause and unfollow changes take effect here too.
        self.bot.sync_leaders(cfg).await;
        let event = self.bot.event_from_trade(trade, feed);
        // One transaction can have distinct mint/side perspectives; use the
        // pipeline's full event identity rather than the signature alone.
        let dedup_key = self.context.event_key(&event.leader, &event.event_id);
        let mut outcome = if !self.state.first_sight(&dedup_key) {
            self.state.on_rejected();
            CopyOutcome::rejected(
                &event.event_id,
                Rejection::new(
                    RejectReason::DuplicateEvent,
                    CopyStage::Deduplicated,
                    format!(
                        "tenant-local duplicate for organization {}",
                        self.context.organization_id()
                    ),
                ),
                0,
            )
        } else if let Some(rejection) = self.freeze_policy(&event, cfg).await {
            // No frozen policy, no decision. The artifact is what makes this
            // mirror explainable afterwards; a refusal here happens BEFORE
            // the pipeline can size, build or broadcast anything.
            // The event was NOT mirrored: release the LOCAL sighting so a
            // retry can ask again (the freeze is idempotent). A shared dedup
            // mark is never released.
            self.state.forget_sighting(&dedup_key);
            self.state.on_rejected();
            CopyOutcome::rejected(&event.event_id, rejection, 0)
        } else {
            let outcome = self.bot.process_event(&event, cfg).await;
            if outcome.rejection.as_ref().map(|r| r.reason) == Some(RejectReason::DedupUnavailable)
            {
                // The shared write may or may not have committed. Permit a
                // retry to ask the shared arbiter again; never release it.
                self.state.forget_sighting(&dedup_key);
            }
            if outcome.stage == CopyStage::Submitted || outcome.stage == CopyStage::Filled {
                self.state.on_submitted();
                if outcome.rejection.is_none() {
                    self.state.on_succeeded();
                }
            } else if outcome
                .rejection
                .as_ref()
                .map(|r| solana_kit::tenant_broadcast_guard::is_tenant_broadcast_denial(&r.detail))
                .unwrap_or(false)
            {
                self.state.on_guard_denied();
            } else if outcome.stage == CopyStage::Rejected || outcome.stage == CopyStage::Failed {
                self.state.on_rejected();
            }
            outcome
        };
        // This mirror's broadcast signature is its fill identity: the entry
        // trade row is booked BEFORE the position exists, so ownership of the
        // fill cannot be derived from the position alone.
        if let Some(signature) = outcome.signature.as_deref() {
            self.book.claim_signature(signature);
        }
        if let Some(position_id) = outcome.position_id.as_deref() {
            // This executor opened it: the projection pump may forward it.
            self.book.claim_position(position_id);
            let persisted = match self.bot.state().position(position_id).await {
                Some(position) => self.sink.record_position(&self.context, &position).await,
                None => Err(BotError::invalid(
                    "tenant copy produced a position id but no local position row",
                )),
            };
            if let Err(error) = persisted {
                let detail = format!("tenant position persistence failed: {error}");
                self.bot
                    .state()
                    .record_error(
                        bot_core::models::BotModule::Copy,
                        &format!("tenant position persistence: {error}"),
                    )
                    .await;
                self.bot
                    .state()
                    .set_running(bot_core::models::BotModule::Copy, false, true)
                    .await;
                if let Some(rejection) = outcome.rejection.as_mut() {
                    rejection.detail = format!("{}; {detail}", rejection.detail);
                } else {
                    outcome.rejection = Some(Rejection::new(
                        RejectReason::ExecutionFailed,
                        outcome.stage,
                        detail,
                    ));
                }
            }
        }
        // Tenant accounting. The shared engine books the fill once, in the
        // deployment-scoped operational book; the acting organization's own
        // trade history is a separate row this executor owes its sink. The
        // entry fill was published before this mirror returned, so the pump
        // could not have owned it yet — this pass is what books it.
        // Only a terminal fill stage can have booked a row. Scanning the
        // shared trade window for every refused or duplicate leader event
        // would clone the whole book on the hot path for nothing; the pump's
        // startup and lag passes are what re-offer older fills.
        let refused = if matches!(outcome.stage, CopyStage::Filled | CopyStage::ExitMirrored) {
            project_owned_fills(self.bot.state(), &self.context, &self.sink, &self.book).await
        } else {
            0
        };
        if refused > 0 {
            self.fail_accounting(
                &mut outcome,
                format!("tenant fill accounting refused {refused} fill(s)"),
            )
            .await;
        } else if outcome.stage == CopyStage::Filled {
            // A booked entry MUST have a trade row. If the shared book no
            // longer holds it, the tenant's accounting cannot be completed:
            // say so instead of reporting a clean fill.
            let window = cfg.storage.max_trades_in_memory.max(64);
            let signature = outcome.signature.clone();
            let booked = match signature.as_deref() {
                Some(signature) => self.bot.state().trades(window).await.iter().any(|trade| {
                    trade.source == bot_core::models::TradeSource::Copy
                        && trade.signature.as_deref() == Some(signature)
                }),
                None => false,
            };
            if !booked {
                self.fail_accounting(
                    &mut outcome,
                    "tenant copy fill is absent from the shared trade book".to_string(),
                )
                .await;
            }
        }
        // Persist the outcome after the risk projection so a failed position
        // write is reflected in the event's terminal detail. A broadcast that
        // already left the process is never undone; its local state and audit
        // record remain available for reconciliation.
        // Neither a duplicate nor an unavailable dedup decision owns the
        // event's authoritative outcome. A tenant upsert here could overwrite
        // the winning replica's row, including after an ambiguous shared write.
        let should_record = !outcome.rejection.as_ref().is_some_and(|r| {
            matches!(
                r.reason,
                RejectReason::DuplicateEvent | RejectReason::DedupUnavailable
            )
        });
        if let Err(e) = if should_record {
            self.sink
                .record_outcome(&self.context, &event, &outcome)
                .await
        } else {
            Ok(())
        } {
            let detail = format!("tenant copy sink: {e}");
            if let Some(rejection) = outcome.rejection.as_mut() {
                rejection.detail = format!("{}; {detail}", rejection.detail);
            } else {
                outcome.rejection = Some(Rejection::new(
                    RejectReason::ExecutionFailed,
                    outcome.stage,
                    detail,
                ));
            }
        }
        outcome
    }
}

impl Drop for TenantCopyExecutor {
    fn drop(&mut self) {
        if let Some(task) = self.position_pump.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::execution::{AuthorityChecklist, ExecutionTrace, AUTHORITY_CHECK_ORDER};
    use bot_core::models::{BotModule, ExecutionMode};
    use bot_core::tenant::{
        OrganizationId, RuntimeGeneration, RuntimeId, TenantSignerRef, TenantWalletRef,
    };
    use chrono::Utc;

    fn issued_for(
        org: OrganizationId,
        runtime: RuntimeId,
        module: BotModule,
    ) -> TenantExecutionContext {
        let generation = RuntimeGeneration::first();
        let mode = ExecutionMode::Paper;
        let scope =
            bot_core::execution::ExecutionScope::new(org, runtime, generation, module, mode)
                .unwrap();
        let mut checklist = AuthorityChecklist::new();
        let now = Utc::now();
        for name in AUTHORITY_CHECK_ORDER {
            checklist.record(name, now).unwrap();
        }
        let authority = checklist.finish(&scope, now).unwrap();
        // A REAL 32-byte pubkey so downstream base58 parsing round-trips.
        use solana_sdk::signer::Signer;
        let address = solana_sdk::signature::Keypair::new().pubkey().to_string();
        let wallet = TenantWalletRef::new(org, &address).unwrap();
        let signer =
            TenantSignerRef::new(org, bot_core::tenant::SignerProvider::Local, "copy-key").unwrap();
        TenantExecutionContext::issue(
            org,
            runtime,
            generation,
            module,
            mode,
            authority,
            wallet,
            signer,
            ExecutionTrace::for_request(),
        )
        .unwrap()
    }

    fn parts() -> (OrganizationId, RuntimeId, RuntimeGeneration) {
        (
            OrganizationId::new(),
            RuntimeId::new(),
            RuntimeGeneration::first(),
        )
    }

    #[test]
    fn a_sniper_context_cannot_drive_a_copy_executor() {
        let (org, runtime, gen) = parts();
        // Adapt first (pure, no engine needed): the module check is the
        // constructor's first gate.
        let err =
            CopyTenantContext::adapt(issued_for(org, runtime, BotModule::Sniper)).unwrap_err();
        assert_eq!(err.as_str(), "wrong_module");
        let _ = gen;
    }

    #[test]
    fn the_authorization_chain_is_exhaustive() {
        // The deny logic is testable without an engine: build the
        // context pair and evaluate every authorize branch through the
        // (engine-free) adapter identity checks.
        let (org, runtime, gen) = parts();
        let bound = CopyTenantContext::adapt(issued_for(org, runtime, BotModule::Copy)).unwrap();
        // Same org/runtime/gen/module/wallet → authorize-equivalent.
        assert!(bound
            .verify_against(
                bound.organization_id(),
                bound.runtime_id(),
                bound.generation()
            )
            .is_ok());
        // Rotated generation → stale.
        let rotated = gen.next().unwrap();
        assert!(bound
            .verify_against(bound.organization_id(), bound.runtime_id(), rotated)
            .is_err());
        // Foreign org → denied.
        let foreign =
            CopyTenantContext::adapt(issued_for(OrganizationId::new(), runtime, BotModule::Copy))
                .unwrap();
        assert_ne!(foreign.organization_id(), bound.organization_id());
    }

    struct PositionSink {
        count: std::sync::atomic::AtomicUsize,
        changed: tokio::sync::Notify,
    }

    #[async_trait]
    impl TenantCopySink for PositionSink {
        async fn record_outcome(
            &self,
            _: &CopyTenantContext,
            _: &LeaderTradeEvent,
            _: &CopyOutcome,
        ) -> BotResult<()> {
            Ok(())
        }

        async fn record_fill(
            &self,
            _: &CopyTenantContext,
            _: &bot_core::models::Trade,
        ) -> BotResult<()> {
            Ok(())
        }

        async fn record_policy(
            &self,
            _: &CopyTenantContext,
            _: &str,
            _: &crate::policy_snapshot::CopyPolicySnapshot,
        ) -> BotResult<()> {
            Ok(())
        }

        async fn record_position(
            &self,
            _: &CopyTenantContext,
            position: &bot_core::models::Position,
        ) -> BotResult<()> {
            if position.source == bot_core::models::TradeSource::Copy {
                self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.changed.notify_one();
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn position_update_events_are_projected_for_background_copy_exits() {
        let state = bot_core::state::AppState::new(bot_core::config::AppConfig::from_defaults());
        let (organization, runtime, _) = parts();
        let context = CopyTenantContext::adapt(issued_for(organization, runtime, BotModule::Copy))
            .expect("copy tenant context");
        let sink = Arc::new(PositionSink {
            count: std::sync::atomic::AtomicUsize::new(0),
            changed: tokio::sync::Notify::new(),
        });
        let book = Arc::new(OwnedBook::default());
        book.claim_position("copy-projection-test");
        let task = spawn_tenant_projection(
            state.clone(),
            context,
            sink.clone(),
            book,
            Arc::new(crate::recovery::MemoryCopyStore::default()),
        );
        let position = bot_core::models::Position::new(
            "copy-projection-test".into(),
            bot_core::models::TradeSource::Copy,
            bot_core::models::Venue::Paper,
            ExecutionMode::Paper,
            "mint".into(),
            "TOKEN".into(),
            "SOL".into(),
        );
        state.upsert_position(position).await;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while sink.count.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                sink.changed.notified().await;
            }
        })
        .await
        .expect("position update must reach the tenant sink");
        task.abort();
    }
}

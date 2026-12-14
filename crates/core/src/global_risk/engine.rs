//! The global risk engine (TASK 5 §1): ONE authoritative, deterministic
//! portfolio-level decision in front of every module's own checks.
//!
//! `RiskEngine::check_entry` calls [`GlobalRiskEngine::decide`] first; only
//! an `Accept` proceeds to the module-specific limits that TASK 1–4 already
//! enforce. The engine reads exposure, realized PnL and drawdown from the
//! global ledger's book — never from a module's private view — so no module
//! can carry a conflicting second source of truth into the decision.
//!
//! Check order (the first failing check is the reason; every figure the
//! verdict used is journaled in the decision snapshot):
//!
//! 1. process-wide kill switch
//! 2. venue kill switch
//! 3. strategy kill switch
//! 4. reference rate present for every quote asset a reference-denominated
//!    limit needs
//! 5. `max_open_positions`
//! 6. `max_order_notional_ref`
//! 7. portfolio / wallet / venue / strategy / asset exposure caps
//! 8. `max_daily_loss_ref`
//! 9. `max_drawdown_ref` / `max_drawdown_pct`
//!
//! Every limit defaults to `0` = off, so a suite without a `[global_risk]`
//! section behaves exactly as before TASK 5 (kill switches excepted, which
//! are empty by default).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

use super::audit;
use super::decision::{
    decision_id, DecisionSnapshot, GlobalRejectReason, GlobalRiskDecision, GlobalRiskRequest,
    GlobalVerdict,
};
use super::kill_switch::{KillScope, KillSwitchEvent, KillSwitches, SwitchOutcome};
use super::metrics;
use super::store::{MemoryRiskStore, RiskEntryReservation, RiskStore};
use crate::accounting::{GlobalLedger, PortfolioInputs, PortfolioView, PositionKey};
use crate::config::GlobalRiskConfig;
use crate::events::EventBus;
use crate::models::Venue;

/// Process facts the engine cannot read itself.
#[derive(Debug, Clone, Default)]
pub struct DecisionContext {
    /// `AppState::kill_switch()` at decision time.
    pub global_kill: bool,
    /// Latest mark per base asset (from the modules' operational positions).
    pub marks: HashMap<String, f64>,
}

/// The configured entry-reservation window, clamped to the validated range.
/// Config can be installed programmatically, so an out-of-range value must
/// not become a zero-length (or absurd) reservation.
async fn cfg_entry_reservation_ttl(config: &RwLock<GlobalRiskConfig>) -> u64 {
    config
        .read()
        .await
        .entry_reservation_ttl_secs
        .clamp(1, 3600)
}

/// How many decisions the engine keeps in memory for the API.
const RECENT_DECISIONS: usize = 256;

/// Config can also be installed programmatically, bypassing file validation.
/// Keep the trading gate fail-closed for malformed limits and rates.
fn global_risk_config_is_valid(config: &GlobalRiskConfig) -> bool {
    let limits = [
        config.capital_base_ref,
        config.max_portfolio_exposure_ref,
        config.max_wallet_exposure_ref,
        config.max_venue_exposure_ref,
        config.max_strategy_exposure_ref,
        config.max_asset_exposure_ref,
        config.max_order_notional_ref,
        config.max_daily_loss_ref,
        config.max_drawdown_ref,
    ];
    !config.reference_asset.trim().is_empty()
        && limits
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0)
        && config.max_drawdown_pct.is_finite()
        && (0.0..=1.0).contains(&config.max_drawdown_pct)
        && config
            .reference_rates
            .iter()
            .all(|(asset, rate)| !asset.trim().is_empty() && rate.is_finite() && *rate > 0.0)
}

#[derive(Debug, Clone)]
struct ReservedEntry {
    module: crate::models::BotModule,
    organization: Option<crate::tenant::OrganizationId>,
    wallet: String,
    venue: String,
    strategy: String,
    asset: String,
    quote_asset: String,
    requested_quote: f64,
    requested_ref: f64,
    expires_at: chrono::DateTime<Utc>,
    distributed: bool,
}

#[derive(Default)]
struct ReservationBook {
    /// Serialize aggregate-cap checks through creation of their reservation.
    gate: Mutex<()>,
    entries: std::sync::Mutex<HashMap<String, ReservedEntry>>,
    /// Reservations whose renewal FAILED while they were still held: the
    /// durable row is gone or unwritable, so this replica can no longer prove
    /// cluster-wide capacity. New entries are refused while this set is
    /// non-empty. Tracked PER RESERVATION, not as one flag: with several
    /// entries in flight, a healthy renewal of one must not clear the concern
    /// raised by another. Lives in the book because the heartbeat holds the
    /// book, not the engine.
    lost_leases: std::sync::Mutex<std::collections::HashSet<String>>,
}

struct ReservationLease {
    id: String,
    book: std::sync::Weak<ReservationBook>,
    store: Option<Arc<dyn RiskStore>>,
    released: std::sync::atomic::AtomicBool,
    /// The configured reservation window; one renewal extends by this much.
    ttl_secs: u64,
}

impl std::fmt::Debug for ReservationLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReservationLease")
            .field("id", &self.id)
            .finish()
    }
}

impl ReservationLease {
    /// One renewal step; see [`GlobalRiskReservation::renew`].
    async fn renew(&self) -> bool {
        if self.released.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let expires_at =
            Utc::now() + chrono::Duration::seconds(i64::try_from(self.ttl_secs).unwrap_or(300));
        let Some(book) = self.book.upgrade() else {
            return false;
        };
        // Extend the LOCAL view first: this replica must keep counting its own
        // in-flight entry even if the durable write is about to fail.
        {
            let mut entries = book
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = entries.get_mut(&self.id) {
                entry.expires_at = expires_at;
            }
        }
        let ok = match &self.store {
            Some(store) => store.renew_entry_reservation(&self.id, expires_at).await,
            None => true,
        };
        if ok {
            book.lost_leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
            crate::obs::metrics::global()
                .counter(
                    "global_risk_reservation_renewed_total",
                    "Entry-risk reservation leases extended by a live holder.",
                    &[],
                )
                .inc();
        } else if !self.released.load(std::sync::atomic::Ordering::Acquire) {
            // Lost while still held. Refuse new entries: capacity that another
            // replica may already have taken cannot be re-reserved here.
            book.lost_leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(self.id.clone());
            crate::obs::metrics::global()
                .counter(
                    "global_risk_reservation_renewal_lost_total",
                    "Entry-risk reservation renewals that found the durable lease gone or unwritable.",
                    &[],
                )
                .inc();
            tracing::error!(
                reservation_id = %self.id,
                "entry-risk reservation lease lost while the entry is still in flight; \
                 refusing new entries until a renewal succeeds"
            );
        }
        ok
    }

    async fn release_now(&self) {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        if let Some(book) = self.book.upgrade() {
            book.entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
            // This entry is finished: it no longer claims capacity, so its own
            // lost-lease concern must not block admissions forever.
            book.lost_leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
        }
        if let Some(store) = &self.store {
            store.release_entry_reservation(&self.id).await;
        }
    }
}

impl Drop for ReservationLease {
    fn drop(&mut self) {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        if let Some(book) = self.book.upgrade() {
            book.entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
            book.lost_leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
        }
        if let (Some(store), Ok(runtime)) =
            (self.store.clone(), tokio::runtime::Handle::try_current())
        {
            let id = self.id.clone();
            runtime.spawn(async move {
                store.release_entry_reservation(&id).await;
            });
        }
    }
}

/// Holds an accepted aggregate-capacity reservation for the lifetime of the
/// corresponding module entry decision. Clones share one lease.
#[derive(Debug, Clone, Default)]
pub struct GlobalRiskReservation {
    _lease: Option<Arc<ReservationLease>>,
}

impl GlobalRiskReservation {
    /// Reservation identity, excluded when the caller adds other pending
    /// entries to its own module-level limits.
    pub fn id(&self) -> Option<&str> {
        self._lease.as_ref().map(|lease| lease.id.as_str())
    }

    /// Release immediately when the caller has an explicit completion point.
    /// Ordinary drops release asynchronously and rely on lease expiry on crash.
    pub async fn release(self) {
        if let Some(lease) = self._lease {
            lease.release_now().await;
        }
    }

    fn new(
        id: String,
        book: &Arc<ReservationBook>,
        store: Option<Arc<dyn RiskStore>>,
        ttl_secs: u64,
    ) -> Self {
        Self {
            _lease: Some(Arc::new(ReservationLease {
                id,
                book: Arc::downgrade(book),
                store,
                released: std::sync::atomic::AtomicBool::new(false),
                ttl_secs,
            })),
        }
    }

    /// Extend this reservation by one configured window, in the local book
    /// AND in the durable row.
    ///
    /// `false` = the cluster-wide guarantee is LOST (the durable row expired
    /// and was purged, was released, or could not be written). The caller must
    /// stop treating the capacity as reserved; the book latches a refusal of
    /// new entries until a renewal succeeds again.
    ///
    /// Renewal is driven by the HOLDER, not by a detached timer: an entry that
    /// stops making progress stops renewing, so expiry stays the crash and
    /// hang recovery path. A reservation is never renewed after release.
    pub async fn renew(&self) -> bool {
        let Some(lease) = &self._lease else {
            return false;
        };
        lease.renew().await
    }

    /// Hold this reservation with a progress heartbeat for as long as the
    /// returned guard lives.
    ///
    /// The heartbeat renews every `ttl/3`. It holds only a WEAK reference to
    /// the lease, so it can never keep a reservation alive on its own: when
    /// the entry drops its guard the heartbeat exits, and when the process
    /// dies the heartbeat dies with it. Dropping the returned guard aborts the
    /// task and releases the reservation.
    ///
    /// Outside a Tokio runtime no heartbeat is spawned and the plain lease
    /// semantics apply (expiry only).
    #[must_use]
    pub fn with_heartbeat(self) -> ReservationHeartbeat {
        let task = self._lease.as_ref().and_then(|lease| {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let weak = Arc::downgrade(lease);
            let period = std::time::Duration::from_millis((lease.ttl_secs.max(1) * 1000) / 3);
            Some(runtime.spawn(async move {
                loop {
                    tokio::time::sleep(period).await;
                    // Weak: a dropped guard ends the heartbeat instead of
                    // being kept alive by it.
                    let Some(lease) = weak.upgrade() else {
                        return;
                    };
                    if lease.released.load(std::sync::atomic::Ordering::Acquire) {
                        return;
                    }
                    if !lease.renew().await {
                        // The guarantee is lost. `renew` has latched the
                        // book; stop beating for a lease we no longer hold.
                        return;
                    }
                }
            }))
        });
        ReservationHeartbeat {
            reservation: self,
            task,
        }
    }
}

/// A reservation plus its progress heartbeat. Owns the reservation: dropping
/// this aborts the heartbeat and releases the capacity.
#[derive(Debug)]
pub struct ReservationHeartbeat {
    reservation: GlobalRiskReservation,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ReservationHeartbeat {
    /// Reservation identity, for callers that exclude their own pending entry.
    pub fn id(&self) -> Option<&str> {
        self.reservation.id()
    }

    /// Renew immediately (the heartbeat also does this on its own cadence).
    pub async fn renew(&self) -> bool {
        self.reservation.renew().await
    }

    /// Release at an explicit completion point, stopping the heartbeat first.
    pub async fn release(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.reservation.clone().release().await;
    }
}

impl Drop for ReservationHeartbeat {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// The engine. Constructed once by `AppState`; reached through
/// `state.global_risk()`.
pub struct GlobalRiskEngine {
    config: RwLock<GlobalRiskConfig>,
    ledger: Arc<GlobalLedger>,
    switches: KillSwitches,
    store: RwLock<Arc<dyn RiskStore>>,
    /// False until durable accounting recovery has proved the deployment
    /// portfolio complete. In-memory/no-database operation starts ready.
    portfolio_ready: RwLock<bool>,
    bus: EventBus,
    replica_id: String,
    seq: AtomicU64,
    recent: RwLock<VecDeque<GlobalRiskDecision>>,
    reservations: Arc<ReservationBook>,
    /// Set when the durable kill-switch journal could NOT be read at startup.
    /// While set, every new entry is refused: an operator's runtime emergency
    /// stop lives in that journal, and "we could not read it" must never mean
    /// "no switch was engaged". Cleared only by a successful restore.
    switch_journal_degraded: std::sync::atomic::AtomicBool,
}

impl GlobalRiskEngine {
    /// Engine over `ledger` with `config` (kill lists applied immediately).
    pub fn new(
        config: GlobalRiskConfig,
        ledger: Arc<GlobalLedger>,
        bus: EventBus,
        replica_id: impl Into<String>,
    ) -> Self {
        let switches = KillSwitches::new();
        switches.apply_config(&config.killed_venue_list(), &config.killed_strategies);
        GlobalRiskEngine {
            config: RwLock::new(config),
            ledger,
            switches,
            store: RwLock::new(Arc::new(MemoryRiskStore::default())),
            portfolio_ready: RwLock::new(true),
            bus,
            replica_id: replica_id.into(),
            seq: AtomicU64::new(1),
            recent: RwLock::new(VecDeque::with_capacity(RECENT_DECISIONS)),
            reservations: Arc::new(ReservationBook::default()),
            switch_journal_degraded: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// True while the runtime kill-switch state is unproven because the
    /// durable journal could not be read. Entries are refused; protective
    /// exits, cancels and reconciliation are unaffected. Readiness surfaces
    /// this so an operator sees WHY the deployment refuses to trade.
    /// True while a still-held entry reservation has lost its durable lease.
    /// New entries are refused; a successful renewal clears it.
    pub fn reservation_renewal_degraded(&self) -> bool {
        !self
            .reservations
            .lost_leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub fn switch_journal_degraded(&self) -> bool {
        self.switch_journal_degraded.load(Ordering::SeqCst)
    }

    /// Attach the durable journal (startup, before recovery).
    pub async fn attach_store(&self, store: Arc<dyn RiskStore>) {
        *self.store.write().await = store;
    }

    /// Mark whether the deployment-wide accounting view is trustworthy.
    /// Durable server startup clears this before recovery and restores it only
    /// when the journal replay and module-position reconciliation are clean.
    pub async fn set_portfolio_ready(&self, ready: bool) {
        *self.portfolio_ready.write().await = ready;
    }

    /// True when the deployment-wide accounting view may safely enforce
    /// aggregate portfolio limits.
    pub async fn portfolio_ready(&self) -> bool {
        *self.portfolio_ready.read().await
    }

    /// The journal in use.
    pub async fn store(&self) -> Arc<dyn RiskStore> {
        self.store.read().await.clone()
    }

    /// The ledger this engine reads.
    pub fn ledger(&self) -> &Arc<GlobalLedger> {
        &self.ledger
    }

    /// The kill-switch registry.
    pub fn switches(&self) -> &KillSwitches {
        &self.switches
    }

    /// Current configuration.
    pub async fn config(&self) -> GlobalRiskConfig {
        self.config.read().await.clone()
    }

    /// Replace the configuration (config reload). Re-applies the kill lists.
    pub async fn update_config(&self, config: GlobalRiskConfig) {
        self.switches
            .apply_config(&config.killed_venue_list(), &config.killed_strategies);
        *self.config.write().await = config;
        self.publish_switch_gauges();
    }

    /// Restore runtime-engaged kill switches from the journal (startup).
    ///
    /// FAIL CLOSED: when the journal cannot be read, the runtime switches are
    /// unknown, so a latch refuses every new entry until a later `restore()`
    /// succeeds. Returning `0` and continuing (the previous behaviour) silently
    /// discarded an operator's emergency stop across a restart — the one
    /// control that must survive a crash.
    pub async fn restore(&self) -> usize {
        let store = self.store().await;
        let n = match store.load_kill_switches().await {
            Some(states) => {
                let restored = self.switches.restore(states);
                self.switch_journal_degraded.store(false, Ordering::SeqCst);
                restored
            }
            None => {
                self.switch_journal_degraded.store(true, Ordering::SeqCst);
                metrics::count_journal_error("load_kill_switches");
                warn!(
                    "global risk: kill-switch journal UNREADABLE — runtime switches are unknown; \
                     refusing every new entry until the journal can be read (fail closed). \
                     Protective exits, cancels and reconciliation keep running."
                );
                audit::kill_switch(
                    &self.bus,
                    "journal_unavailable",
                    "kill_switches",
                    "kill-switch journal unreadable at startup; new entries refused until it is readable",
                );
                0
            }
        };
        self.publish_switch_gauges();
        if n > 0 {
            info!(restored = n, "global risk: runtime kill switches restored");
            audit::kill_switch(
                &self.bus,
                "restored",
                "kill_switches",
                &format!("restored={n}"),
            );
        }
        n
    }

    /// Portfolio inputs from the configuration + marks.
    pub async fn portfolio_inputs(&self, marks: HashMap<String, f64>) -> PortfolioInputs {
        let cfg = self.config.read().await;
        PortfolioInputs {
            marks,
            rates: cfg.reference_rates.clone(),
            capital_base_ref: cfg.capital_base_ref,
            day: Utc::now().format("%Y-%m-%d").to_string(),
        }
    }

    /// The portfolio view under the current configuration.
    pub async fn portfolio(&self, marks: HashMap<String, f64>) -> PortfolioView {
        let inputs = self.portfolio_inputs(marks).await;
        let mut view = self.ledger.portfolio(&inputs).await;
        view.reference_asset = self.config.read().await.reference_asset.clone();
        view
    }

    /// Engage a venue / strategy switch at runtime (durable + audited).
    pub async fn engage(&self, scope: KillScope, reason: &str, actor: &str) -> SwitchOutcome {
        let outcome = self.switches.engage(scope.clone(), reason, actor);
        if outcome == SwitchOutcome::Changed {
            self.persist_switch(&scope, "engage", reason, actor).await;
        }
        outcome
    }

    /// Release a runtime-engaged switch (durable + audited).
    pub async fn release(&self, scope: KillScope, reason: &str, actor: &str) -> SwitchOutcome {
        let outcome = self.switches.release(&scope, reason, actor);
        if outcome == SwitchOutcome::Changed {
            self.persist_switch(&scope, "release", reason, actor).await;
        }
        outcome
    }

    async fn persist_switch(&self, scope: &KillScope, action: &str, reason: &str, actor: &str) {
        let store = self.store().await;
        let state =
            self.switches
                .get(scope)
                .unwrap_or_else(|| super::kill_switch::KillSwitchState {
                    scope: scope.clone(),
                    configured: false,
                    engaged: false,
                    reason: reason.to_string(),
                    actor: actor.to_string(),
                    updated_at: Utc::now(),
                });
        if !store.upsert_kill_switch(&state).await {
            metrics::count_journal_error("upsert_kill_switch");
            // The switch changed in THIS process but is not durable. A restart
            // would come back with the operator's emergency stop missing, and
            // until then every other scope keeps trading against a state the
            // journal cannot confirm. Latch the same fail-closed state an
            // unreadable journal produces: refuse new entries until a
            // successful `restore()` proves the durable state again.
            //
            // Only the STATE write latches. A failed append of the audit EVENT
            // loses history, not the stop itself, and must not halt trading.
            self.switch_journal_degraded.store(true, Ordering::SeqCst);
            warn!(
                scope = %scope,
                action,
                "global risk: kill-switch state could NOT be persisted — the change is \
                 not durable; refusing every new entry until the journal is proven again \
                 (fail closed). Protective exits, cancels and reconciliation keep running."
            );
            audit::kill_switch(
                &self.bus,
                "journal_write_failed",
                &scope.as_string(),
                "kill-switch state write failed; new entries refused until the journal is readable",
            );
        }
        let event = KillSwitchEvent {
            scope: scope.clone(),
            action: action.to_string(),
            reason: reason.to_string(),
            actor: actor.to_string(),
            replica_id: self.replica_id.clone(),
            ts: Utc::now(),
        };
        if !store.append_kill_switch_event(&event).await {
            metrics::count_journal_error("append_kill_switch_event");
        }
        metrics::count_kill_switch_change(scope.kind(), action);
        self.publish_switch_gauges();
        audit::kill_switch(
            &self.bus,
            action,
            &scope.as_string(),
            &format!("reason={reason} actor={actor}"),
        );
        info!(scope = %scope, action, reason, actor, "global risk: kill switch changed");
    }

    fn publish_switch_gauges(&self) {
        metrics::set_kill_switch_count(&self.switches.active());
    }

    /// Recent decisions (newest first).
    pub async fn recent_decisions(&self, limit: usize) -> Vec<GlobalRiskDecision> {
        self.recent
            .read()
            .await
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    /// The one deployment-wide decision for `req` (see module docs).
    pub async fn decide(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
    ) -> GlobalRiskDecision {
        let decision = self.decide_inner(req, ctx, true, None).await;
        self.record(&decision).await;
        decision
    }

    /// Entry-path variant of [`Self::decide`] that atomically reserves the
    /// accepted request against concurrent aggregate-capacity checks. The
    /// caller must retain the returned lease until that entry has either
    /// completed or failed; dropping it releases the reservation.
    pub async fn decide_with_reservation(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
    ) -> (GlobalRiskDecision, Option<GlobalRiskReservation>) {
        let _gate = self.reservations.gate.lock().await;
        let store = self.store().await;
        let _distributed_guard = if store.has_distributed_entry_reservations() {
            match store.acquire_entry_admission().await {
                Some(guard) => Some(guard),
                None => {
                    let decision = self
                        .reservation_failure(
                            req,
                            ctx,
                            true,
                            "cluster entry-admission lock unavailable",
                            None,
                        )
                        .await;
                    return (decision, None);
                }
            }
        } else {
            None
        };
        if store.has_distributed_entry_reservations() {
            let Some(active) = store.active_entry_reservations().await else {
                let decision = self
                    .reservation_failure(
                        req,
                        ctx,
                        true,
                        "cluster entry reservations unavailable",
                        None,
                    )
                    .await;
                return (decision, None);
            };
            self.install_distributed_reservations(active);
        }
        let mut decision = self.decide_inner(req, ctx, true, None).await;
        let expires_at = Utc::now()
            + chrono::Duration::seconds(
                i64::try_from(cfg_entry_reservation_ttl(&self.config).await).unwrap_or(300),
            );
        let reservation = if decision.accepted() {
            let record = Self::reservation_record(&decision, req, None, expires_at);
            if store.has_distributed_entry_reservations()
                && !store.create_entry_reservation(&record).await
            {
                decision.verdict = GlobalVerdict::Reject;
                decision.reason = Some(GlobalRejectReason::InvalidPortfolio);
                decision.detail = "cluster entry reservation could not be persisted".into();
                None
            } else {
                self.reserve_decision(&decision, req, None, expires_at, store.clone())
            }
        } else {
            None
        };
        self.record(&decision).await;
        (decision, reservation)
    }

    /// Tenant-runtime gate: apply process, venue and strategy kill switches
    /// without reading or returning the deployment-wide portfolio. Per-order
    /// notional remains enforceable; configured aggregate portfolio caps fail
    /// closed until a tenant-scoped aggregate source is attached.
    pub async fn decide_tenant(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
    ) -> GlobalRiskDecision {
        let decision = self.decide_inner(req, ctx, false, None).await;
        self.record(&decision).await;
        decision
    }

    /// Tenant entry-path decision with a tenant-isolated in-flight reservation.
    pub async fn decide_tenant_with_reservation(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
        organization: crate::tenant::OrganizationId,
    ) -> (GlobalRiskDecision, Option<GlobalRiskReservation>) {
        let _gate = self.reservations.gate.lock().await;
        let store = self.store().await;
        let _distributed_guard = if store.has_distributed_entry_reservations() {
            match store.acquire_entry_admission().await {
                Some(guard) => Some(guard),
                None => {
                    let decision = self
                        .reservation_failure(
                            req,
                            ctx,
                            false,
                            "cluster entry-admission lock unavailable",
                            Some(organization),
                        )
                        .await;
                    return (decision, None);
                }
            }
        } else {
            None
        };
        if store.has_distributed_entry_reservations() {
            let Some(active) = store.active_entry_reservations().await else {
                let decision = self
                    .reservation_failure(
                        req,
                        ctx,
                        false,
                        "cluster entry reservations unavailable",
                        Some(organization),
                    )
                    .await;
                return (decision, None);
            };
            self.install_distributed_reservations(active);
        }
        let mut decision = self.decide_inner(req, ctx, false, Some(organization)).await;
        let expires_at = Utc::now()
            + chrono::Duration::seconds(
                i64::try_from(cfg_entry_reservation_ttl(&self.config).await).unwrap_or(300),
            );
        let reservation = if decision.accepted() {
            let record = Self::reservation_record(&decision, req, Some(organization), expires_at);
            if store.has_distributed_entry_reservations()
                && !store.create_entry_reservation(&record).await
            {
                decision.verdict = GlobalVerdict::Reject;
                decision.reason = Some(GlobalRejectReason::InvalidPortfolio);
                decision.detail = "cluster entry reservation could not be persisted".into();
                None
            } else {
                self.reserve_decision(
                    &decision,
                    req,
                    Some(organization),
                    expires_at,
                    store.clone(),
                )
            }
        } else {
            None
        };
        self.record(&decision).await;
        (decision, reservation)
    }

    fn reservation_record(
        decision: &GlobalRiskDecision,
        req: &GlobalRiskRequest,
        organization: Option<crate::tenant::OrganizationId>,
        expires_at: chrono::DateTime<Utc>,
    ) -> RiskEntryReservation {
        RiskEntryReservation {
            reservation_id: decision.decision_id.clone(),
            module: req.module,
            organization,
            venue: req.venue,
            wallet: req.wallet.clone(),
            strategy: req.strategy.clone(),
            asset: req.asset.clone(),
            quote_asset: req.quote_asset.clone(),
            requested_quote: req.requested_quote,
            requested_ref: decision.snapshot.requested_ref,
            expires_at,
        }
    }

    fn reserve_decision(
        &self,
        decision: &GlobalRiskDecision,
        req: &GlobalRiskRequest,
        organization: Option<crate::tenant::OrganizationId>,
        expires_at: chrono::DateTime<Utc>,
        store: Arc<dyn RiskStore>,
    ) -> Option<GlobalRiskReservation> {
        if !decision.accepted() {
            return None;
        }
        let id = decision.decision_id.clone();
        let row = ReservedEntry {
            module: req.module,
            organization,
            wallet: req.wallet.clone(),
            venue: req.venue.as_str().to_string(),
            strategy: req.strategy.clone(),
            asset: req.asset.clone(),
            quote_asset: req.quote_asset.clone(),
            requested_quote: req.requested_quote,
            requested_ref: decision.snapshot.requested_ref,
            expires_at,
            distributed: store.has_distributed_entry_reservations(),
        };
        let mut entries = self
            .reservations
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.insert(id.clone(), row);
        let ttl_secs = expires_at
            .signed_duration_since(Utc::now())
            .num_seconds()
            .max(1) as u64;
        Some(GlobalRiskReservation::new(
            id,
            &self.reservations,
            store.has_distributed_entry_reservations().then_some(store),
            ttl_secs,
        ))
    }

    fn install_distributed_reservations(&self, active: Vec<RiskEntryReservation>) {
        let mut entries = self
            .reservations
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|_, entry| !entry.distributed);
        for reservation in active {
            if reservation.expires_at <= Utc::now() {
                continue;
            }
            entries.insert(
                reservation.reservation_id,
                ReservedEntry {
                    module: reservation.module,
                    organization: reservation.organization,
                    wallet: reservation.wallet,
                    venue: reservation.venue.as_str().to_string(),
                    strategy: reservation.strategy,
                    asset: reservation.asset,
                    quote_asset: reservation.quote_asset,
                    requested_quote: reservation.requested_quote,
                    requested_ref: reservation.requested_ref,
                    expires_at: reservation.expires_at,
                    distributed: true,
                },
            );
        }
    }

    async fn reservation_failure(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
        include_deployment_portfolio: bool,
        detail: &str,
        organization: Option<crate::tenant::OrganizationId>,
    ) -> GlobalRiskDecision {
        let mut decision = self
            .decide_inner(req, ctx, include_deployment_portfolio, organization)
            .await;
        decision.verdict = GlobalVerdict::Reject;
        decision.reason = Some(GlobalRejectReason::InvalidPortfolio);
        decision.detail = detail.to_string();
        self.record(&decision).await;
        decision
    }

    /// Other in-flight entries in this module/tenant scope. The current
    /// decision's own reservation is omitted by id.
    pub fn reserved_entry_usage(
        &self,
        module: crate::models::BotModule,
        organization: Option<crate::tenant::OrganizationId>,
        quote_asset: &str,
        asset: &str,
        exclude_id: Option<&str>,
    ) -> (usize, f64, bool) {
        let entries = self
            .reservations
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut count = 0_usize;
        let mut exposure = 0.0_f64;
        let mut duplicate_asset = false;
        for (id, entry) in entries.iter() {
            if exclude_id == Some(id.as_str())
                || entry.expires_at <= Utc::now()
                || entry.module != module
                || entry.organization != organization
            {
                continue;
            }
            count = count.saturating_add(1);
            if entry.quote_asset == quote_asset {
                exposure += entry.requested_quote;
            }
            if entry.asset == asset {
                duplicate_asset = true;
            }
        }
        (count, exposure, duplicate_asset)
    }

    async fn decide_inner(
        &self,
        req: &GlobalRiskRequest,
        ctx: &DecisionContext,
        include_deployment_portfolio: bool,
        organization: Option<crate::tenant::OrganizationId>,
    ) -> GlobalRiskDecision {
        let cfg = self.config.read().await.clone();
        let ts = Utc::now();
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let id = decision_id(req, ts, seq, &self.replica_id, organization);
        let mut snapshot = DecisionSnapshot {
            capital_base_ref: if include_deployment_portfolio {
                cfg.capital_base_ref
            } else {
                0.0
            },
            ..Default::default()
        };

        let outcome: Result<(), (GlobalRejectReason, String)> = 'check: {
            // 0. Request sanity.
            if !req.requested_quote.is_finite() || req.requested_quote <= 0.0 {
                break 'check Err((
                    GlobalRejectReason::InvalidRequest,
                    format!(
                        "requested size {} is not a positive number",
                        req.requested_quote
                    ),
                ));
            }
            if [
                req.wallet.as_str(),
                req.strategy.as_str(),
                req.asset.as_str(),
                req.quote_asset.as_str(),
            ]
            .iter()
            .any(|value| value.trim().is_empty() || value.trim() != *value)
            {
                break 'check Err((
                    GlobalRejectReason::InvalidRequest,
                    "wallet, strategy, asset, and quote asset must be non-empty and trimmed".into(),
                ));
            }
            // 0b. A proven disagreement between this process's applied book
            // and the durable journal makes every portfolio figure unreliable.
            // Refuse new entries even when no aggregate limit is configured.
            // This is an entry gate only; protective exits are not routed
            // through decide_inner and remain available.
            if let Some(conflict) = self.ledger.journal_conflict().await {
                break 'check Err((
                    GlobalRejectReason::InvalidPortfolio,
                    format!(
                        "deployment accounting journal conflict for {conflict}; refusing new entries until reconciliation"
                    ),
                ));
            }
            // 1–3. Switches.
            if ctx.global_kill {
                break 'check Err((
                    GlobalRejectReason::GlobalKillSwitch,
                    "process-wide kill switch engaged".into(),
                ));
            }
            // The runtime switch state is unproven: the journal that holds an
            // operator's emergency stop could not be read. Refuse entries
            // rather than assume no switch was engaged.
            if self.switch_journal_degraded() {
                break 'check Err((
                    GlobalRejectReason::SwitchJournalUnavailable,
                    "kill-switch journal unreadable — runtime kill switches are unknown; \
                     refusing new entries until the journal is readable"
                        .into(),
                ));
            }
            // A renewal for a still-held reservation lost its durable lease.
            // Capacity another replica may already have taken cannot be
            // re-reserved here, so stop admitting until a renewal succeeds.
            if self.reservation_renewal_degraded() {
                break 'check Err((
                    GlobalRejectReason::ReservationLeaseLost,
                    "an in-flight entry lost its durable risk reservation; cluster capacity \
                     is unproven — refusing new entries until a renewal succeeds"
                        .into(),
                ));
            }
            if let Some(s) = self.switches.venue_killed(req.venue) {
                break 'check Err((
                    GlobalRejectReason::VenueKillSwitch,
                    format!(
                        "venue {} killed ({}{}: {})",
                        req.venue.as_str(),
                        if s.configured { "config" } else { "operator" },
                        if s.engaged && s.configured {
                            "+operator"
                        } else {
                            ""
                        },
                        s.reason
                    ),
                ));
            }
            if let Some(s) = self.switches.strategy_killed(&req.strategy) {
                break 'check Err((
                    GlobalRejectReason::StrategyKillSwitch,
                    format!(
                        "strategy {} killed ({}: {})",
                        req.strategy,
                        if s.configured { "config" } else { "operator" },
                        s.reason
                    ),
                ));
            }
            if !global_risk_config_is_valid(&cfg) {
                break 'check Err((
                    GlobalRejectReason::InvalidPortfolio,
                    "global risk configuration contains an invalid limit or reference rate".into(),
                ));
            }
            if !include_deployment_portfolio {
                // A tenant must never inherit the deployment-wide portfolio
                // snapshot. Until tenant-aggregated wallet/venue/asset,
                // total exposure, position-count, loss and drawdown inputs
                // are available here, fail closed if any such limit is on.
                // The per-order notional cap is independent of portfolio
                // state, so it can still be enforced using its quote rate.
                if cfg.max_order_notional_ref > 0.0 {
                    let Some(rate) = cfg.reference_rates.get(&req.quote_asset).copied() else {
                        break 'check Err((
                            GlobalRejectReason::ReferenceRateMissing,
                            format!(
                                "no [global_risk.reference_rates] entry for {} — order notional cannot be evaluated",
                                req.quote_asset
                            ),
                        ));
                    };
                    let requested_ref = req.requested_quote * rate;
                    snapshot.rate = rate;
                    snapshot.requested_ref = requested_ref;
                    if !requested_ref.is_finite() {
                        break 'check Err((
                            GlobalRejectReason::InvalidRequest,
                            "requested size overflows when converted to the reference asset".into(),
                        ));
                    }
                    if requested_ref > cfg.max_order_notional_ref {
                        break 'check Err((
                            GlobalRejectReason::OrderNotional,
                            format!(
                                "order notional {:.4} {} exceeds max {:.4}",
                                requested_ref, cfg.reference_asset, cfg.max_order_notional_ref
                            ),
                        ));
                    }
                }
                let tenant_portfolio_caps_enabled = [
                    cfg.max_portfolio_exposure_ref,
                    cfg.max_wallet_exposure_ref,
                    cfg.max_venue_exposure_ref,
                    cfg.max_strategy_exposure_ref,
                    cfg.max_asset_exposure_ref,
                    cfg.max_daily_loss_ref,
                    cfg.max_drawdown_ref,
                    cfg.max_drawdown_pct,
                ]
                .iter()
                .any(|limit| *limit > 0.0)
                    || cfg.max_open_positions > 0;
                if tenant_portfolio_caps_enabled {
                    break 'check Err((
                        GlobalRejectReason::InvalidPortfolio,
                        "tenant-scoped aggregate portfolio data is unavailable; refusing to bypass configured global limits".into(),
                    ));
                }
                break 'check Ok(());
            }

            let aggregate_limits_enabled = [
                cfg.max_portfolio_exposure_ref,
                cfg.max_wallet_exposure_ref,
                cfg.max_venue_exposure_ref,
                cfg.max_strategy_exposure_ref,
                cfg.max_asset_exposure_ref,
                cfg.max_daily_loss_ref,
                cfg.max_drawdown_ref,
                cfg.max_drawdown_pct,
            ]
            .iter()
            .any(|limit| *limit > 0.0)
                || cfg.max_open_positions > 0;
            if aggregate_limits_enabled {
                let refreshed = self.ledger.refresh_from_store().await;
                if !refreshed {
                    *self.portfolio_ready.write().await = false;
                }
                let ready = *self.portfolio_ready.read().await;
                let pending = self.ledger.pending_count().await;
                if !ready || !refreshed || pending > 0 {
                    break 'check Err((
                        GlobalRejectReason::InvalidPortfolio,
                        format!(
                            "deployment accounting is incomplete (ready={ready}, pending_events={pending}); refusing to evaluate aggregate limits"
                        ),
                    ));
                }
            }

            // 4. Reference rates — only when a reference-denominated limit is on.
            let inputs = PortfolioInputs {
                marks: ctx.marks.clone(),
                rates: cfg.reference_rates.clone(),
                capital_base_ref: cfg.capital_base_ref,
                day: ts.format("%Y-%m-%d").to_string(),
            };
            let view = self.ledger.portfolio(&inputs).await;
            let rate = inputs.rate(&req.quote_asset);
            snapshot.rate = rate.unwrap_or(0.0);
            snapshot.requested_ref = req.requested_quote * rate.unwrap_or(0.0);
            snapshot.portfolio_ref = view.total_exposure_ref;
            snapshot.wallet_ref = view
                .by_wallet
                .get(&req.wallet)
                .map(|s| s.exposure_ref)
                .unwrap_or(0.0);
            snapshot.venue_ref = view
                .by_venue
                .get(req.venue.as_str())
                .map(|s| s.exposure_ref)
                .unwrap_or(0.0);
            snapshot.strategy_ref = view
                .by_strategy
                .get(&req.strategy)
                .map(|s| s.exposure_ref)
                .unwrap_or(0.0);
            snapshot.asset_ref = view
                .by_asset
                .get(&req.asset)
                .map(|s| s.exposure_ref)
                .unwrap_or(0.0);
            snapshot.open_positions = view.open_positions;
            snapshot.realized_today_ref = view.realized_today_ref;
            snapshot.drawdown_ref = view.drawdown_ref();

            // Include accepted entries whose module-level operation is still
            // in flight. Their RAII leases are released on success, failure,
            // or cancellation; holding the admission gate through this
            // snapshot and the next reservation closes the local TOCTOU gap.
            {
                let pending = self
                    .reservations
                    .entries
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for entry in pending.values() {
                    if entry.expires_at <= ts || entry.organization.is_some() {
                        continue;
                    }
                    snapshot.portfolio_ref += entry.requested_ref;
                    if entry.wallet == req.wallet {
                        snapshot.wallet_ref += entry.requested_ref;
                    }
                    if entry.venue == req.venue.as_str() {
                        snapshot.venue_ref += entry.requested_ref;
                    }
                    if entry.strategy == req.strategy {
                        snapshot.strategy_ref += entry.requested_ref;
                    }
                    if entry.asset == req.asset {
                        snapshot.asset_ref += entry.requested_ref;
                    }
                    snapshot.open_positions = snapshot.open_positions.saturating_add(1);
                }
            }

            if rate.is_some() && !snapshot.requested_ref.is_finite() {
                break 'check Err((
                    GlobalRejectReason::InvalidRequest,
                    "requested size overflows when converted to the reference asset".into(),
                ));
            }
            if [
                snapshot.rate,
                snapshot.portfolio_ref,
                snapshot.wallet_ref,
                snapshot.venue_ref,
                snapshot.strategy_ref,
                snapshot.asset_ref,
                snapshot.realized_today_ref,
                snapshot.drawdown_ref,
                snapshot.capital_base_ref,
            ]
            .iter()
            .any(|value| !value.is_finite())
            {
                break 'check Err((
                    GlobalRejectReason::InvalidPortfolio,
                    "accounting snapshot contains a non-finite value; refusing entry".into(),
                ));
            }

            if cfg.needs_reference_rates() {
                if rate.is_none() {
                    break 'check Err((
                        GlobalRejectReason::ReferenceRateMissing,
                        format!(
                            "no [global_risk.reference_rates] entry for {} — reference-denominated limits cannot be evaluated",
                            req.quote_asset
                        ),
                    ));
                }
                if !view.missing_rates.is_empty() {
                    break 'check Err((
                        GlobalRejectReason::ReferenceRateMissing,
                        format!(
                            "open exposure on {} has no reference rate — portfolio figures would be understated",
                            view.missing_rates.join(", ")
                        ),
                    ));
                }
            }
            if cfg.max_daily_loss_ref > 0.0 && !view.missing_daily_loss_rates.is_empty() {
                break 'check Err((
                    GlobalRejectReason::ReferenceRateMissing,
                    format!(
                        "today's realized PnL on {} has no reference rate — daily-loss figures would be understated",
                        view.missing_daily_loss_rates.join(", ")
                    ),
                ));
            }
            if cfg.effective_drawdown_limit().is_some() && !view.missing_drawdown_rates.is_empty() {
                break 'check Err((
                    GlobalRejectReason::ReferenceRateMissing,
                    format!(
                        "cumulative realized PnL on {} has no reference rate — drawdown figures would be understated",
                        view.missing_drawdown_rates.join(", ")
                    ),
                ));
            }

            // 5. Open positions across every module.
            if cfg.max_open_positions > 0 {
                let key = PositionKey {
                    module: req.module,
                    venue: req.venue,
                    wallet: req.wallet.clone(),
                    strategy: req.strategy.clone(),
                    asset: req.asset.clone(),
                    quote_asset: req.quote_asset.clone(),
                    mode: req.mode,
                };
                let already_open = self
                    .ledger
                    .book()
                    .await
                    .get(&key)
                    .map(|p| p.is_open())
                    .unwrap_or(false);
                if !already_open && snapshot.open_positions >= cfg.max_open_positions {
                    break 'check Err((
                        GlobalRejectReason::MaxOpenPositions,
                        format!(
                            "{} open positions across every module (max {})",
                            snapshot.open_positions, cfg.max_open_positions
                        ),
                    ));
                }
            }

            // 6. Per-order notional.
            let requested_ref = snapshot.requested_ref;
            if cfg.max_order_notional_ref > 0.0 && requested_ref > cfg.max_order_notional_ref {
                break 'check Err((
                    GlobalRejectReason::OrderNotional,
                    format!(
                        "order notional {:.4} {} exceeds max {:.4}",
                        requested_ref, cfg.reference_asset, cfg.max_order_notional_ref
                    ),
                ));
            }

            // 7. Exposure caps.
            for (limit, current, reason, label) in [
                (
                    cfg.max_portfolio_exposure_ref,
                    snapshot.portfolio_ref,
                    GlobalRejectReason::PortfolioExposure,
                    "portfolio",
                ),
                (
                    cfg.max_wallet_exposure_ref,
                    snapshot.wallet_ref,
                    GlobalRejectReason::WalletExposure,
                    "wallet",
                ),
                (
                    cfg.max_venue_exposure_ref,
                    snapshot.venue_ref,
                    GlobalRejectReason::VenueExposure,
                    "venue",
                ),
                (
                    cfg.max_strategy_exposure_ref,
                    snapshot.strategy_ref,
                    GlobalRejectReason::StrategyExposure,
                    "strategy",
                ),
                (
                    cfg.max_asset_exposure_ref,
                    snapshot.asset_ref,
                    GlobalRejectReason::AssetExposure,
                    "asset",
                ),
            ] {
                if limit > 0.0 && current + requested_ref > limit {
                    break 'check Err((
                        reason,
                        format!(
                            "{label} exposure {:.4} + {:.4} would exceed cap {:.4} {}",
                            current, requested_ref, limit, cfg.reference_asset
                        ),
                    ));
                }
            }

            // 8. Daily loss.
            if cfg.max_daily_loss_ref > 0.0
                && snapshot.realized_today_ref <= -cfg.max_daily_loss_ref
            {
                break 'check Err((
                    GlobalRejectReason::DailyLoss,
                    format!(
                        "net realized today {:.4} {} reached the daily loss limit {:.4}",
                        snapshot.realized_today_ref, cfg.reference_asset, cfg.max_daily_loss_ref
                    ),
                ));
            }

            // 9. Drawdown.
            if let Some(limit) = cfg.effective_drawdown_limit() {
                if snapshot.drawdown_ref >= limit {
                    break 'check Err((
                        GlobalRejectReason::Drawdown,
                        format!(
                            "drawdown {:.4} {} from the realized peak reached the limit {:.4}",
                            snapshot.drawdown_ref, cfg.reference_asset, limit
                        ),
                    ));
                }
            }
            Ok(())
        };

        match outcome {
            Ok(()) => GlobalRiskDecision {
                decision_id: id,
                ts,
                request: req.clone(),
                verdict: GlobalVerdict::Accept,
                reason: None,
                detail: "ok".into(),
                snapshot,
                replica_id: self.replica_id.clone(),
            },
            Err((reason, detail)) => GlobalRiskDecision {
                decision_id: id,
                ts,
                request: req.clone(),
                verdict: GlobalVerdict::Reject,
                reason: Some(reason),
                detail,
                snapshot,
                replica_id: self.replica_id.clone(),
            },
        }
    }

    async fn record(&self, decision: &GlobalRiskDecision) {
        {
            let mut recent = self.recent.write().await;
            if recent.len() >= RECENT_DECISIONS {
                recent.pop_front();
            }
            recent.push_back(decision.clone());
        }
        match decision.verdict {
            GlobalVerdict::Accept => {
                metrics::count_decision("accept", "-");
                debug!(decision = %decision.decision_id, "global risk: accept");
            }
            GlobalVerdict::Reject => {
                let reason = decision.reason.map(|r| r.as_str()).unwrap_or("-");
                metrics::count_decision("reject", reason);
                metrics::count_rejection(reason);
                audit::decision(&self.bus, decision);
                info!(
                    decision = %decision.decision_id,
                    module = %decision.request.module,
                    reason,
                    detail = %decision.detail,
                    "global risk: reject"
                );
            }
        }
        let store = self.store().await;
        if !store.record_decision(decision).await {
            metrics::count_journal_error("record_decision");
        }
    }
}

/// Quote asset a venue settles in (`SOL` on Solana venues, `USDC` on the
/// Polymarket CLOB, `SOL` for the paper venue — its fills are SOL-denominated
/// launches unless a module says otherwise).
pub fn quote_asset_for(venue: Venue) -> &'static str {
    match venue {
        Venue::PolymarketClob => "USDC",
        _ => "SOL",
    }
}

/// Strategy label conventions shared by the modules.
pub fn strategy_label(module: crate::models::BotModule, detail: Option<&str>) -> String {
    match (module, detail) {
        (crate::models::BotModule::Copy, Some(leader)) if !leader.is_empty() => {
            format!("copy:{leader}")
        }
        (crate::models::BotModule::Polymarket, Some(s)) if !s.is_empty() => s.to_string(),
        (m, _) => m.as_str().to_string(),
    }
}

#[cfg(test)]
mod ledger_conflict_tests {
    use super::*;
    use crate::accounting::{
        fill_event, AccountingEvent, Applied, EventSide, GlobalLedger, MemoryLedgerStore,
    };
    use crate::models::{BotModule, ExecutionMode, Venue};

    fn fill(quote: f64) -> AccountingEvent {
        fill_event(
            BotModule::Sniper,
            Venue::PumpFun,
            "conflict-wallet",
            "sniper",
            "CONFLICT-MINT",
            "SOL",
            EventSide::Buy,
            10.0,
            quote / 10.0,
            quote,
            0.0,
            ExecutionMode::Paper,
            "shared-conflict-fill",
            Some("conflict-order".into()),
            Some("conflict-position".into()),
            Utc::now(),
            "",
        )
    }

    fn request() -> GlobalRiskRequest {
        GlobalRiskRequest {
            module: BotModule::Sniper,
            venue: Venue::PumpFun,
            wallet: "entry-wallet".into(),
            strategy: "sniper".into(),
            asset: "ENTRY-MINT".into(),
            quote_asset: "SOL".into(),
            requested_quote: 1.0,
            mode: ExecutionMode::Paper,
        }
    }

    fn context() -> DecisionContext {
        DecisionContext::default()
    }

    fn engine(ledger: Arc<GlobalLedger>) -> GlobalRiskEngine {
        GlobalRiskEngine::new(
            GlobalRiskConfig::default(),
            ledger,
            EventBus::default(),
            "conflict-test-replica",
        )
    }

    /// One replica has applied a pending fill; another durably commits a
    /// different payload under the same id before the first can flush.
    async fn conflicted_ledger() -> Arc<GlobalLedger> {
        let store = Arc::new(MemoryLedgerStore::new());
        let first = Arc::new(GlobalLedger::new(EventBus::default(), "first"));
        let second = Arc::new(GlobalLedger::new(EventBus::default(), "second"));
        first.attach_store(store.clone()).await;
        second.attach_store(store.clone()).await;
        store.set_unavailable(true);
        assert!(first.submit(fill(1.0)).await.is_new());
        store.set_unavailable(false);
        assert!(second.submit(fill(2.0)).await.is_new());
        assert_eq!(first.flush_pending().await, 0);
        assert!(first.journal_conflict().await.is_some());
        first
    }

    #[tokio::test]
    async fn healthy_ledger_still_permits_entries_without_configured_limits() {
        let ledger = Arc::new(GlobalLedger::new(EventBus::default(), "healthy"));
        let decision = engine(ledger).decide(&request(), &context()).await;
        assert!(decision.accepted(), "{}", decision.detail);
    }

    #[tokio::test]
    async fn proven_journal_conflict_fails_closed_on_all_entry_paths() {
        let ledger = conflicted_ledger().await;
        let engine = engine(ledger);
        let decision = engine.decide(&request(), &context()).await;
        assert!(!decision.accepted(), "{}", decision.detail);
        assert_eq!(decision.reason, Some(GlobalRejectReason::InvalidPortfolio));
        assert!(decision.detail.contains("conflict"));

        let (decision, reservation) = engine.decide_with_reservation(&request(), &context()).await;
        assert!(!decision.accepted(), "{}", decision.detail);
        assert!(reservation.is_none());

        let decision = engine.decide_tenant(&request(), &context()).await;
        assert!(!decision.accepted(), "{}", decision.detail);

        let (decision, reservation) = engine
            .decide_tenant_with_reservation(
                &request(),
                &context(),
                crate::tenant::OrganizationId::new(),
            )
            .await;
        assert!(!decision.accepted(), "{}", decision.detail);
        assert!(reservation.is_none());
    }

    /// Async recorder standing in for the deployment kill switch.
    struct RecordingHalt {
        seen: Arc<tokio::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl crate::accounting::ConflictHalt for RecordingHalt {
        async fn halt(&self, conflict: &str) -> bool {
            let mut seen = self.seen.lock().await;
            if seen.is_empty() {
                seen.push(conflict.to_string());
                true
            } else {
                false
            }
        }
    }

    #[tokio::test]
    async fn a_conflict_halt_hook_runs_before_the_fence_is_consulted() {
        // The halt is the cross-replica half of the fence: it must fire from
        // the same detection that latches the local gate.
        let store = Arc::new(MemoryLedgerStore::new());
        let first = Arc::new(GlobalLedger::new(EventBus::default(), "halt-first"));
        let second = Arc::new(GlobalLedger::new(EventBus::default(), "halt-second"));
        first.attach_store(store.clone()).await;
        second.attach_store(store.clone()).await;
        let seen = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        first
            .attach_conflict_halt(Arc::new(RecordingHalt { seen: seen.clone() }))
            .await;

        store.set_unavailable(true);
        assert!(first.submit(fill(1.0)).await.is_new());
        store.set_unavailable(false);
        assert!(second.submit(fill(2.0)).await.is_new());
        assert_eq!(first.flush_pending().await, 0);
        assert!(first.journal_conflict().await.is_some());

        // The detached halt task runs promptly and exactly once.
        for _ in 0..50 {
            if !seen.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let seen = seen.lock().await.clone();
        assert_eq!(seen.len(), 1, "the halt must fire exactly once: {seen:?}");
        assert!(first.journal_conflict().await.is_some());

        // And the entry gate stays closed while the latch is set.
        let decision = engine(first.clone()).decide(&request(), &context()).await;
        assert!(!decision.accepted());
        assert_eq!(decision.reason, Some(GlobalRejectReason::InvalidPortfolio));
    }

    #[tokio::test]
    async fn an_unavailable_journal_alone_is_not_treated_as_a_proven_conflict() {
        let store = Arc::new(MemoryLedgerStore::new());
        let ledger = Arc::new(GlobalLedger::new(EventBus::default(), "outage"));
        ledger.attach_store(store.clone()).await;
        store.set_unavailable(true);
        assert!(matches!(ledger.submit(fill(1.0)).await, Applied::New(_)));
        assert_eq!(ledger.journal_conflict().await, None);
        assert_eq!(ledger.pending_count().await, 1);
        // This is a separate policy decision from the conflict gate: a
        // pending-but-unproven event does not latch a permanent local fence.
        let decision = engine(ledger).decide(&request(), &context()).await;
        assert!(decision.accepted(), "{}", decision.detail);
    }
}

/// The kill-switch journal is a SAFETY control: an operator's runtime
/// emergency stop lives there. These tests pin the fail-closed contract —
/// "could not read the journal" must never become "no switch was engaged".
#[cfg(test)]
mod switch_journal_fail_closed_tests {
    use super::*;
    use crate::accounting::GlobalLedger;
    use crate::models::{BotModule, ExecutionMode, Venue};

    fn request() -> GlobalRiskRequest {
        GlobalRiskRequest {
            module: BotModule::Sniper,
            venue: Venue::PumpFun,
            wallet: "w".into(),
            strategy: "sniper".into(),
            asset: "MINT".into(),
            quote_asset: "SOL".into(),
            requested_quote: 1.0,
            mode: ExecutionMode::Paper,
        }
    }

    fn engine() -> GlobalRiskEngine {
        GlobalRiskEngine::new(
            GlobalRiskConfig::default(),
            Arc::new(GlobalLedger::new(EventBus::default(), "switch-test")),
            EventBus::default(),
            "switch-test-replica",
        )
    }

    #[tokio::test]
    async fn an_unreadable_switch_journal_refuses_new_entries() {
        let engine = engine();
        let store = Arc::new(MemoryRiskStore::default());
        engine.attach_store(store.clone()).await;

        // Baseline: with a readable (empty) journal the entry is accepted.
        assert_eq!(engine.restore().await, 0);
        assert!(!engine.switch_journal_degraded());
        let ok = engine.decide(&request(), &DecisionContext::default()).await;
        assert!(ok.accepted(), "{}", ok.detail);

        // The journal becomes unreadable across a restart.
        store.set_unavailable(true);
        assert_eq!(engine.restore().await, 0);
        assert!(
            engine.switch_journal_degraded(),
            "an unreadable journal must latch the degraded state"
        );
        let refused = engine.decide(&request(), &DecisionContext::default()).await;
        assert!(
            !refused.accepted(),
            "entry must be refused: {}",
            refused.detail
        );
        assert_eq!(
            refused.reason,
            Some(GlobalRejectReason::SwitchJournalUnavailable)
        );
        assert!(refused.reason.expect("reason present").is_kill_switch());
    }

    #[tokio::test]
    async fn a_successful_restore_clears_the_latch() {
        let engine = engine();
        let store = Arc::new(MemoryRiskStore::default());
        engine.attach_store(store.clone()).await;
        store.set_unavailable(true);
        engine.restore().await;
        assert!(engine.switch_journal_degraded());
        assert!(!engine
            .decide(&request(), &DecisionContext::default())
            .await
            .accepted());

        // Journal readable again: the latch clears and entries resume.
        store.set_unavailable(false);
        engine.restore().await;
        assert!(!engine.switch_journal_degraded());
        assert!(engine
            .decide(&request(), &DecisionContext::default())
            .await
            .accepted());
    }

    /// An operator's runtime stop must still be restored when the journal IS
    /// readable — the fail-closed latch must not mask a real restored switch.
    #[tokio::test]
    async fn a_restored_operator_stop_still_blocks_entries() {
        let store = Arc::new(MemoryRiskStore::default());
        let first = engine();
        first.attach_store(store.clone()).await;
        assert_eq!(
            first
                .engage(KillScope::Strategy("sniper".into()), "incident", "op")
                .await,
            SwitchOutcome::Changed
        );

        let second = engine();
        second.attach_store(store).await;
        assert_eq!(second.restore().await, 1);
        assert!(!second.switch_journal_degraded());
        let decision = second.decide(&request(), &DecisionContext::default()).await;
        assert_eq!(
            decision.reason,
            Some(GlobalRejectReason::StrategyKillSwitch)
        );
    }

    /// A fresh engine that never attempted a restore is not degraded: the
    /// in-memory/no-database path keeps its existing behaviour.
    #[tokio::test]
    async fn a_fresh_engine_without_a_restore_attempt_is_not_degraded() {
        let engine = engine();
        assert!(!engine.switch_journal_degraded());
        assert!(engine
            .decide(&request(), &DecisionContext::default())
            .await
            .accepted());
    }
}

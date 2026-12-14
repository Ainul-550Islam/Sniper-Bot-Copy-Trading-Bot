//! Realized platform revenue — the seam between a PROVEN fact and the
//! operator's revenue ledger (migration 0081).
//!
//! The distinction this module exists to enforce: **an assessed fee is not
//! revenue.** A fee instruction in a transaction, a Jupiter quote with a fee
//! account, or a builder field on an order all mean "we asked for a fee".
//! Revenue exists only when a confirmed fill or a realized settlement proves
//! the economics, and it is recognized exactly once per
//! `(organization, intent, surface)`.
//!
//! Three properties a caller cannot bypass:
//!
//! 1. **The caller never supplies the fee.** It supplies the notional; the fee
//!    is recomputed from the policy FROZEN at intent time (0077). A later
//!    config change, a different plan, or an inflated argument cannot restate
//!    history or inflate revenue.
//! 2. **Live revenue needs proof.** `RevenueEvidence::PaperModel` is refused
//!    for a live intent, and a paper row is only written when the operator
//!    explicitly enabled `post_paper`. Paper revenue is never labelled live.
//! 3. **No silent success.** Every path returns an explicit outcome —
//!    posted, replayed, skipped (with a reason), or refused (with a reason) —
//!    and each is metered and audited. "Nothing happened" is never reported
//!    as "posted".

use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::billing::platform_fee::{compute_platform_fee, FeeSurface};
use crate::config::PlatformRevenueConfig;
use crate::events::{AppEvent, EventBus};
use crate::models::ExecutionMode;
use crate::tenant::OrganizationId;
use crate::trading_repository::platform_revenue::{
    RealizedRevenue, RevenueEvidence, RevenuePostOutcome,
};

/// Why revenue was NOT recognized although the caller asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenueSkip {
    /// `[platform_revenue].enabled = false`.
    Disabled,
    /// No poster attached (single-process / no-database deployment).
    NoPoster,
    /// No durable store behind the poster: nothing can be recognized.
    NoStore,
    /// A non-live intent and `post_paper = false`.
    PaperNotPosted,
    /// The frozen policy produces a zero fee — nothing to recognize.
    ZeroFee,
}

impl RevenueSkip {
    pub fn as_str(&self) -> &'static str {
        match self {
            RevenueSkip::Disabled => "disabled",
            RevenueSkip::NoPoster => "no_poster",
            RevenueSkip::NoStore => "no_store",
            RevenueSkip::PaperNotPosted => "paper_not_posted",
            RevenueSkip::ZeroFee => "zero_fee",
        }
    }
}

/// Why a revenue attempt was REFUSED (a defect or a missing prerequisite,
/// not a policy choice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenueRefusal {
    /// A live intent presented a paper model as its evidence.
    LiveWithoutProof,
    /// A non-live intent presented chain proof it cannot have.
    PaperWithLiveProof,
    /// No policy was frozen for this intent before execution (0077).
    PolicyNotFrozen,
    /// The frozen snapshot names a different surface / mode / asset / tenant.
    PolicyMismatch,
    /// Tenant, intent or reference identity was blank.
    MissingIdentity,
    /// The computed fee exceeds the notional it was assessed on.
    FeeExceedsNotional,
    /// Notional was negative.
    NegativeNotional,
    /// The durable write failed. Retryable; never reported as posted.
    Storage,
    /// The proven fee disagrees with the frozen policy beyond the declared
    /// unit granularity.
    FeeMismatch,
    /// The same key already holds a DIFFERENT fact.
    Conflict,
    /// The row belongs to another tenant.
    TenantMismatch,
}

impl RevenueRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            RevenueRefusal::LiveWithoutProof => "live_without_proof",
            RevenueRefusal::PaperWithLiveProof => "paper_with_live_proof",
            RevenueRefusal::PolicyNotFrozen => "policy_not_frozen",
            RevenueRefusal::PolicyMismatch => "policy_mismatch",
            RevenueRefusal::MissingIdentity => "missing_identity",
            RevenueRefusal::FeeExceedsNotional => "fee_exceeds_notional",
            RevenueRefusal::FeeMismatch => "fee_mismatch",
            RevenueRefusal::NegativeNotional => "negative_notional",
            RevenueRefusal::Storage => "storage",
            RevenueRefusal::Conflict => "conflict",
            RevenueRefusal::TenantMismatch => "tenant_mismatch",
        }
    }
}

/// What happened to one revenue attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenueOutcome {
    Posted(RevenuePostOutcome),
    Skipped(RevenueSkip),
    Refused(RevenueRefusal),
}

impl RevenueOutcome {
    /// True only when a row was actually written.
    pub fn is_posted(&self) -> bool {
        matches!(self, RevenueOutcome::Posted(RevenuePostOutcome::Inserted))
    }

    /// Stable label for audit/metrics (`posted`, `identical_replay`,
    /// `skipped:<reason>`, `refused:<reason>`).
    pub fn label(&self) -> String {
        match self {
            RevenueOutcome::Posted(RevenuePostOutcome::Inserted) => "posted".into(),
            RevenueOutcome::Posted(RevenuePostOutcome::IdenticalReplay) => {
                "identical_replay".into()
            }
            RevenueOutcome::Skipped(s) => format!("skipped:{}", s.as_str()),
            RevenueOutcome::Refused(r) => format!("refused:{}", r.as_str()),
        }
    }
}

/// The fee the venue actually took, when it is known independently.
///
/// The frozen policy still decides what the fee SHOULD be; this only proves
/// what it WAS. A disagreement beyond the declared granularity is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvenFee {
    /// The venue reported the fee in micros directly: must match exactly.
    Exact(i64),
    /// The fee was measured in a finer integer unit (e.g. lamports) and
    /// converted. `slack_micros` is the truncation bound of that conversion —
    /// 1 micro for lamports→micros, because 1 micro = 1000 lamports. It is a
    /// unit-granularity bound, not a tolerance for a wrong fee.
    Converted { micros: i64, slack_micros: i64 },
}

impl ProvenFee {
    pub fn micros(&self) -> i64 {
        match self {
            ProvenFee::Exact(m) => *m,
            ProvenFee::Converted { micros, .. } => *micros,
        }
    }

    fn slack(&self) -> i64 {
        match self {
            ProvenFee::Exact(_) => 0,
            ProvenFee::Converted { slack_micros, .. } => (*slack_micros).max(0),
        }
    }
}

/// A PROVEN economic fact about one intent.
#[derive(Debug, Clone)]
pub struct RevenueFact {
    /// `None` means the legacy deployment organization, resolved by the sink
    /// from the database — never guessed. Tenant paths always pass `Some`.
    pub organization_id: Option<OrganizationId>,
    pub intent_id: String,
    pub surface: FeeSurface,
    pub mode: ExecutionMode,
    pub evidence: RevenueEvidence,
    /// Confirmed signature, venue trade id, settlement id, or paper fill id.
    pub reference_id: String,
    pub asset: String,
    /// Trade notional in micro-units of `asset`.
    pub notional_micros: i64,
    /// The fee the venue actually took, when independently proven. `None`
    /// means the frozen policy's computation is the amount (a realized
    /// settlement whose fee is derived, not separately measured).
    pub proven_fee: Option<ProvenFee>,
    pub wallet: Option<String>,
    pub trade_id: Option<String>,
    pub position_id: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

/// The durable seam. A scripted implementation makes the refusal paths
/// testable without PostgreSQL; the production one is [`DbRevenueSink`].
#[async_trait::async_trait]
pub trait RevenueSink: Send + Sync {
    /// The policy frozen for this intent BEFORE execution, if any.
    async fn frozen_policy(
        &self,
        organization_id: OrganizationId,
        intent_id: &str,
    ) -> Result<Option<crate::trading_repository::fee_policy_snapshot::IntentFeePolicy>, String>;

    /// Write one realized row (idempotent on org/intent/surface).
    async fn post(&self, row: &RealizedRevenue) -> Result<RevenuePostOutcome, RevenueRefusal>;

    /// The legacy deployment organization, when this deployment has one.
    /// `None` means "unknown", which refuses recognition rather than inventing
    /// a tenant.
    async fn deployment_organization(&self) -> Result<Option<OrganizationId>, String>;

    /// Freeze the intent-time policy (0077) BEFORE execution.
    async fn freeze(
        &self,
        snapshot: &crate::trading_repository::fee_policy_snapshot::IntentFeePolicy,
    ) -> Result<(), RevenueRefusal>;
}

/// Result of an intent-time policy freeze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeResult {
    Frozen,
    IdenticalReplay,
    Skipped(RevenueSkip),
    Refused(RevenueRefusal),
}

impl FreezeResult {
    pub fn label(&self) -> String {
        match self {
            FreezeResult::Frozen => "frozen".into(),
            FreezeResult::IdenticalReplay => "identical_replay".into(),
            FreezeResult::Skipped(s) => format!("skipped:{}", s.as_str()),
            FreezeResult::Refused(r) => format!("refused:{}", r.as_str()),
        }
    }
}

/// Recognizes revenue against a [`RevenueSink`], under the operator's config.
pub struct RevenuePoster {
    enabled: bool,
    post_paper: bool,
    sink: Option<Arc<dyn RevenueSink>>,
    bus: EventBus,
}

impl RevenuePoster {
    pub fn new(
        cfg: &PlatformRevenueConfig,
        sink: Option<Arc<dyn RevenueSink>>,
        bus: EventBus,
    ) -> Self {
        RevenuePoster {
            enabled: cfg.enabled,
            post_paper: cfg.post_paper,
            sink,
            bus,
        }
    }

    /// A poster with no store: every attempt is explicitly `NoStore`.
    pub fn disabled(bus: EventBus) -> Self {
        RevenuePoster {
            enabled: false,
            post_paper: false,
            sink: None,
            bus,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Recognize revenue for one proven fact. Never panics, never invents a
    /// fee, and never reports a skip or a refusal as a posting.
    pub async fn recognize(&self, fact: &RevenueFact) -> RevenueOutcome {
        let outcome = self.recognize_inner(fact).await;
        self.meter_and_audit(fact, &outcome);
        outcome
    }

    /// Freeze the policy that will later decide this intent's fee. Must be
    /// called BEFORE the money-moving broadcast; recognition refuses any
    /// intent without a snapshot.
    pub async fn freeze(
        &self,
        organization_id: Option<OrganizationId>,
        intent_id: &str,
        surface: FeeSurface,
        mode: ExecutionMode,
        asset: &str,
        policy: crate::billing::platform_fee::PlatformFeePolicy,
    ) -> FreezeResult {
        if !self.enabled {
            return FreezeResult::Skipped(RevenueSkip::Disabled);
        }
        let Some(sink) = &self.sink else {
            return FreezeResult::Skipped(RevenueSkip::NoStore);
        };
        if intent_id.trim().is_empty() || asset.trim().is_empty() {
            return FreezeResult::Refused(RevenueRefusal::MissingIdentity);
        }
        let org = match self.resolve_org(sink, organization_id).await {
            Ok(org) => org,
            Err(refusal) => return FreezeResult::Refused(refusal),
        };
        let snapshot = crate::trading_repository::fee_policy_snapshot::IntentFeePolicy {
            organization_id: org,
            intent_id: intent_id.to_string(),
            surface,
            mode,
            asset: asset.to_string(),
            policy,
        };
        let outcome = match sink.freeze(&snapshot).await {
            Ok(()) => FreezeResult::Frozen,
            Err(r) => FreezeResult::Refused(r),
        };
        crate::obs::metrics::global()
            .counter(
                "bot_platform_revenue_policy_freezes_total",
                "Intent-time fee policy snapshots written before execution.",
                &[
                    ("surface", surface_label(surface)),
                    ("outcome", &outcome.label()),
                ],
            )
            .inc();
        outcome
    }

    async fn resolve_org(
        &self,
        sink: &Arc<dyn RevenueSink>,
        explicit: Option<OrganizationId>,
    ) -> Result<OrganizationId, RevenueRefusal> {
        if let Some(org) = explicit {
            return Ok(org);
        }
        match sink.deployment_organization().await {
            Ok(Some(org)) => Ok(org),
            Ok(None) => Err(RevenueRefusal::MissingIdentity),
            Err(e) => {
                tracing::warn!(error = %e, "platform revenue: deployment organization unresolved");
                Err(RevenueRefusal::Storage)
            }
        }
    }

    async fn recognize_inner(&self, fact: &RevenueFact) -> RevenueOutcome {
        if !self.enabled {
            return RevenueOutcome::Skipped(RevenueSkip::Disabled);
        }
        let Some(sink) = &self.sink else {
            return RevenueOutcome::Skipped(RevenueSkip::NoStore);
        };
        let organization_id = match self.resolve_org(sink, fact.organization_id).await {
            Ok(org) => org,
            Err(refusal) => return RevenueOutcome::Refused(refusal),
        };
        if fact.intent_id.trim().is_empty()
            || fact.reference_id.trim().is_empty()
            || fact.asset.trim().is_empty()
        {
            return RevenueOutcome::Refused(RevenueRefusal::MissingIdentity);
        }
        if fact.notional_micros < 0 {
            return RevenueOutcome::Refused(RevenueRefusal::NegativeNotional);
        }
        // Evidence must match the mode in BOTH directions.
        match (fact.mode, fact.evidence) {
            (ExecutionMode::Live, RevenueEvidence::PaperModel) => {
                return RevenueOutcome::Refused(RevenueRefusal::LiveWithoutProof);
            }
            (ExecutionMode::Paper | ExecutionMode::Simulate, RevenueEvidence::ConfirmedFill)
            | (
                ExecutionMode::Paper | ExecutionMode::Simulate,
                RevenueEvidence::RealizedSettlement,
            ) => {
                return RevenueOutcome::Refused(RevenueRefusal::PaperWithLiveProof);
            }
            _ => {}
        }
        if fact.mode != ExecutionMode::Live && !self.post_paper {
            return RevenueOutcome::Skipped(RevenueSkip::PaperNotPosted);
        }

        // The fee comes from the FROZEN policy only.
        let frozen = match sink.frozen_policy(organization_id, &fact.intent_id).await {
            Ok(Some(p)) => p,
            Ok(None) => return RevenueOutcome::Refused(RevenueRefusal::PolicyNotFrozen),
            Err(e) => {
                tracing::warn!(
                    intent = %fact.intent_id,
                    error = %e,
                    "platform revenue: the frozen intent policy could not be read"
                );
                return RevenueOutcome::Refused(RevenueRefusal::Storage);
            }
        };
        if frozen.organization_id != organization_id
            || frozen.intent_id != fact.intent_id
            || frozen.surface != fact.surface
            || frozen.mode != fact.mode
            || frozen.asset != fact.asset
        {
            return RevenueOutcome::Refused(RevenueRefusal::PolicyMismatch);
        }
        let expected = compute_platform_fee(fact.notional_micros, &frozen.policy);
        if expected == 0 {
            return RevenueOutcome::Skipped(RevenueSkip::ZeroFee);
        }
        if expected > fact.notional_micros {
            return RevenueOutcome::Refused(RevenueRefusal::FeeExceedsNotional);
        }
        // When the venue's own fee is known, it must agree with the frozen
        // policy. Revenue is the PROVEN amount, never the larger of the two.
        let fee_micros = match fact.proven_fee {
            Some(proven) => {
                let measured = proven.micros();
                if measured < 0 || (measured - expected).abs() > proven.slack() {
                    return RevenueOutcome::Refused(RevenueRefusal::FeeMismatch);
                }
                measured
            }
            None => expected,
        };
        if fee_micros == 0 {
            return RevenueOutcome::Skipped(RevenueSkip::ZeroFee);
        }

        let row = RealizedRevenue {
            organization_id,
            intent_id: fact.intent_id.clone(),
            surface: fact.surface,
            mode: fact.mode,
            evidence: fact.evidence,
            reference_id: fact.reference_id.clone(),
            asset: fact.asset.clone(),
            fee_micros,
            notional_micros: fact.notional_micros,
            fee_bps: frozen.policy.fee_bps,
            wallet: fact.wallet.clone(),
            trade_id: fact.trade_id.clone(),
            position_id: fact.position_id.clone(),
            occurred_at: fact.occurred_at,
        };
        match sink.post(&row).await {
            Ok(outcome) => RevenueOutcome::Posted(outcome),
            Err(refusal) => RevenueOutcome::Refused(refusal),
        }
    }

    fn meter_and_audit(&self, fact: &RevenueFact, outcome: &RevenueOutcome) {
        let metrics = crate::obs::metrics::global();
        let surface = surface_label(fact.surface);
        match outcome {
            RevenueOutcome::Posted(p) => {
                let result = match p {
                    RevenuePostOutcome::Inserted => "inserted",
                    RevenuePostOutcome::IdenticalReplay => "identical_replay",
                };
                metrics
                    .counter(
                        "bot_platform_revenue_posts_total",
                        "Realized platform revenue rows written or replayed.",
                        &[("surface", surface), ("outcome", result)],
                    )
                    .inc();
            }
            RevenueOutcome::Skipped(s) => {
                metrics
                    .counter(
                        "bot_platform_revenue_skipped_total",
                        "Revenue attempts skipped by policy (not an error).",
                        &[("surface", surface), ("reason", s.as_str())],
                    )
                    .inc();
            }
            RevenueOutcome::Refused(r) => {
                metrics
                    .counter(
                        "bot_platform_revenue_refused_total",
                        "Revenue attempts refused: missing proof, unfrozen policy or a failed write.",
                        &[("surface", surface), ("reason", r.as_str())],
                    )
                    .inc();
                tracing::warn!(
                    intent = %fact.intent_id,
                    surface,
                    reason = r.as_str(),
                    "platform revenue refused"
                );
            }
        }
        self.bus.publish(AppEvent::Audit {
            ts: Utc::now(),
            actor: "platform_revenue".into(),
            action: format!("platform_revenue.{surface}"),
            target: Some(fact.intent_id.clone()),
            outcome: outcome.label(),
        });
    }
}

fn surface_label(surface: FeeSurface) -> &'static str {
    match surface {
        FeeSurface::Sniper => "sniper",
        FeeSurface::Copy => "copy",
        FeeSurface::TelegramSwap => "telegram_swap",
        FeeSurface::Polymarket => "polymarket",
    }
}

/// Production sink: the frozen-policy store (0077) plus the realized-revenue
/// ledger (0081), both tenant scoped.
pub struct DbRevenueSink {
    db: Arc<crate::db::Database>,
}

impl DbRevenueSink {
    pub fn new(db: Arc<crate::db::Database>) -> Self {
        DbRevenueSink { db }
    }
}

#[async_trait::async_trait]
impl RevenueSink for DbRevenueSink {
    async fn frozen_policy(
        &self,
        organization_id: OrganizationId,
        intent_id: &str,
    ) -> Result<Option<crate::trading_repository::fee_policy_snapshot::IntentFeePolicy>, String>
    {
        use crate::trading_repository::fee_policy_snapshot::TenantIntentFeePolicyStore;
        use crate::trading_repository::TradingQueryScope;
        let store = TenantIntentFeePolicyStore::new(self.db.clone());
        store
            .get(&TradingQueryScope::new(organization_id), intent_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn deployment_organization(&self) -> Result<Option<OrganizationId>, String> {
        crate::db::deployment_org::deployment_org_uuid(&self.db)
            .await
            .map(|uuid| Some(OrganizationId::from(uuid)))
            .map_err(|e| e.to_string())
    }

    async fn freeze(
        &self,
        snapshot: &crate::trading_repository::fee_policy_snapshot::IntentFeePolicy,
    ) -> Result<(), RevenueRefusal> {
        use crate::trading_repository::fee_policy_snapshot::{
            FreezeOutcome, TenantIntentFeePolicyStore,
        };
        use crate::trading_repository::{RepositoryError, TenantWriteScope, WriteOrigin};
        let scope = TenantWriteScope::new(
            snapshot.organization_id,
            "platform-revenue",
            WriteOrigin::Job,
        )
        .map_err(|_| RevenueRefusal::MissingIdentity)?;
        let store = TenantIntentFeePolicyStore::new(self.db.clone());
        match store.freeze(&scope, snapshot).await {
            Ok(FreezeOutcome::Inserted | FreezeOutcome::IdenticalReplay) => Ok(()),
            Err(RepositoryError::Conflict(_) | RepositoryError::StaleWrite(_)) => {
                Err(RevenueRefusal::Conflict)
            }
            Err(RepositoryError::TenantMismatch) => Err(RevenueRefusal::TenantMismatch),
            Err(RepositoryError::Validation(_)) => Err(RevenueRefusal::MissingIdentity),
            Err(RepositoryError::NotFound(_) | RepositoryError::Storage(_)) => {
                Err(RevenueRefusal::Storage)
            }
        }
    }

    async fn post(&self, row: &RealizedRevenue) -> Result<RevenuePostOutcome, RevenueRefusal> {
        use crate::trading_repository::platform_revenue::TenantRevenueLedger;
        use crate::trading_repository::{RepositoryError, TenantWriteScope, WriteOrigin};
        let scope =
            TenantWriteScope::new(row.organization_id, "platform-revenue", WriteOrigin::Job)
                .map_err(|_| RevenueRefusal::MissingIdentity)?;
        let ledger = TenantRevenueLedger::new(self.db.clone());
        ledger.post(&scope, row).await.map_err(|e| match e {
            RepositoryError::Conflict(_) | RepositoryError::StaleWrite(_) => {
                RevenueRefusal::Conflict
            }
            RepositoryError::TenantMismatch => RevenueRefusal::TenantMismatch,
            RepositoryError::Validation(_) => RevenueRefusal::MissingIdentity,
            RepositoryError::NotFound(_) | RepositoryError::Storage(_) => RevenueRefusal::Storage,
        })
    }
}

/// Lamports per micro-SOL. The revenue ledger stores MICROS; the chain moves
/// LAMPORTS. 1 micro = 1000 lamports, so the conversion truncates sub-micro
/// amounts (it can never overstate revenue).
pub const LAMPORTS_PER_MICRO: u64 = 1_000;

/// Truncating lamports → micro-SOL conversion. The truncation bound (1 micro)
/// is what [`ProvenFee::Converted`] declares as its slack.
pub fn lamports_to_micros(lamports: u64) -> i64 {
    i64::try_from(lamports / LAMPORTS_PER_MICRO).unwrap_or(i64::MAX)
}

/// Freeze the intent-time SOL fee policy from the operator's config, BEFORE
/// the money-moving broadcast. Shared by every SOL-fee surface (copy direct
/// legs, sniper routes, Telegram Jupiter swaps) so they all record the SAME
/// snapshot shape and recognition later recomputes from it, never from the
/// live config.
///
/// No-op when no poster is attached, revenue is disabled, or the fee is
/// switched off (`bps = 0`) — those are policy choices, not defects. A rate
/// outside the policy bound or an invalid policy is an audited REFUSAL: it
/// must never be silently truncated into a smaller fee.
pub async fn freeze_sol_fee_policy(
    state: &crate::state::Shared,
    cfg: &crate::config::PlatformFeeConfig,
    intent_id: &str,
    mode: ExecutionMode,
    surface: FeeSurface,
    actor: &str,
) {
    let Some(poster) = state.revenue() else {
        return;
    };
    if !poster.enabled() || cfg.bps == 0 {
        return;
    }
    let action = format!("{actor}.platform_fee.policy_freeze");
    // The on-chain knob is a u64; the revenue policy bound is u16 (max 500
    // bps). A configured rate above that bound cannot be frozen.
    let bps = match u16::try_from(cfg.bps) {
        Ok(bps) => bps,
        Err(_) => {
            state.events.publish(AppEvent::Audit {
                ts: Utc::now(),
                actor: actor.into(),
                action,
                target: Some(intent_id.to_string()),
                outcome: format!("status=refused reason=bps_out_of_range bps={}", cfg.bps),
            });
            return;
        }
    };
    let policy = match crate::billing::platform_fee::PlatformFeePolicy::new(
        bps,
        None,
        lamports_to_micros(cfg.min_fee_lamports),
    ) {
        Ok(p) => p,
        Err(e) => {
            state.events.publish(AppEvent::Audit {
                ts: Utc::now(),
                actor: actor.into(),
                action,
                target: Some(intent_id.to_string()),
                outcome: format!("status=refused error={e}"),
            });
            return;
        }
    };
    let outcome = poster
        .freeze(None, intent_id, surface, mode, "SOL", policy)
        .await;
    state.events.publish(AppEvent::Audit {
        ts: Utc::now(),
        actor: actor.into(),
        action,
        target: Some(intent_id.to_string()),
        outcome: outcome.label(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::billing::platform_fee::PlatformFeePolicy;
    use crate::trading_repository::fee_policy_snapshot::IntentFeePolicy;
    use std::sync::Mutex;

    /// Scripted sink: records what it was asked to write and can be told to
    /// fail, so every refusal path is provable without a database.
    struct ScriptedSink {
        frozen: Option<IntentFeePolicy>,
        policy_error: bool,
        post_error: Option<RevenueRefusal>,
        posted: Mutex<Vec<RealizedRevenue>>,
        replay: bool,
        deployment_org: Option<OrganizationId>,
        frozen_calls: Mutex<Vec<IntentFeePolicy>>,
    }

    impl ScriptedSink {
        fn new(frozen: Option<IntentFeePolicy>) -> Arc<Self> {
            Arc::new(ScriptedSink {
                frozen,
                policy_error: false,
                post_error: None,
                posted: Mutex::new(Vec::new()),
                replay: false,
                deployment_org: None,
                frozen_calls: Mutex::new(Vec::new()),
            })
        }

        fn written(&self) -> Vec<RealizedRevenue> {
            self.posted.lock().expect("lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl RevenueSink for ScriptedSink {
        async fn frozen_policy(
            &self,
            _org: OrganizationId,
            _intent: &str,
        ) -> Result<Option<IntentFeePolicy>, String> {
            if self.policy_error {
                return Err("scripted policy read failure".into());
            }
            Ok(self.frozen.clone())
        }

        async fn post(&self, row: &RealizedRevenue) -> Result<RevenuePostOutcome, RevenueRefusal> {
            if let Some(e) = self.post_error {
                return Err(e);
            }
            self.posted.lock().expect("lock").push(row.clone());
            Ok(if self.replay {
                RevenuePostOutcome::IdenticalReplay
            } else {
                RevenuePostOutcome::Inserted
            })
        }

        async fn deployment_organization(&self) -> Result<Option<OrganizationId>, String> {
            Ok(self.deployment_org)
        }

        async fn freeze(&self, snapshot: &IntentFeePolicy) -> Result<(), RevenueRefusal> {
            self.frozen_calls
                .lock()
                .expect("lock")
                .push(snapshot.clone());
            Ok(())
        }
    }

    fn cfg(enabled: bool, post_paper: bool) -> PlatformRevenueConfig {
        PlatformRevenueConfig {
            enabled,
            post_paper,
            ..Default::default()
        }
    }

    fn frozen(org: OrganizationId, bps: u16) -> IntentFeePolicy {
        IntentFeePolicy {
            organization_id: org,
            intent_id: "int_1".into(),
            surface: FeeSurface::Copy,
            mode: ExecutionMode::Live,
            asset: "SOL".into(),
            policy: PlatformFeePolicy::new(bps, None, 0).expect("policy"),
        }
    }

    fn fact(org: OrganizationId) -> RevenueFact {
        RevenueFact {
            organization_id: Some(org),
            intent_id: "int_1".into(),
            surface: FeeSurface::Copy,
            mode: ExecutionMode::Live,
            evidence: RevenueEvidence::ConfirmedFill,
            reference_id: "sig-1".into(),
            asset: "SOL".into(),
            notional_micros: 1_000_000_000,
            proven_fee: None,
            wallet: Some("wallet".into()),
            trade_id: Some("trade-1".into()),
            position_id: None,
            occurred_at: Utc::now(),
        }
    }

    fn poster(cfg: &PlatformRevenueConfig, sink: Option<Arc<dyn RevenueSink>>) -> RevenuePoster {
        RevenuePoster::new(cfg, sink, EventBus::default())
    }

    #[tokio::test]
    async fn the_fee_comes_from_the_frozen_policy_not_the_caller() {
        let org = OrganizationId::new();
        // Frozen at 50 bps. A later config change to 500 must not restate it.
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let outcome = p.recognize(&fact(org)).await;
        assert_eq!(
            outcome,
            RevenueOutcome::Posted(RevenuePostOutcome::Inserted)
        );
        let written = sink.written();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].fee_bps, 50);
        // 1_000_000_000 micros × 50/10_000 = 5_000_000 micros.
        assert_eq!(written[0].fee_micros, 5_000_000);
        assert_eq!(written[0].notional_micros, 1_000_000_000);
        assert_eq!(written[0].evidence, RevenueEvidence::ConfirmedFill);
    }

    #[tokio::test]
    async fn a_live_intent_without_proof_is_refused() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, true), Some(sink.clone()));
        let mut f = fact(org);
        f.evidence = RevenueEvidence::PaperModel;
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::LiveWithoutProof)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_paper_intent_cannot_claim_chain_proof() {
        let org = OrganizationId::new();
        let mut snap = frozen(org, 50);
        snap.mode = ExecutionMode::Paper;
        let sink = ScriptedSink::new(Some(snap));
        let p = poster(&cfg(true, true), Some(sink.clone()));
        let mut f = fact(org);
        f.mode = ExecutionMode::Paper;
        f.evidence = RevenueEvidence::ConfirmedFill;
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::PaperWithLiveProof)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn an_unfrozen_policy_refuses_instead_of_using_current_config() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(None);
        let p = poster(&cfg(true, false), Some(sink.clone()));
        assert_eq!(
            p.recognize(&fact(org)).await,
            RevenueOutcome::Refused(RevenueRefusal::PolicyNotFrozen)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_snapshot_for_another_surface_or_asset_is_a_mismatch() {
        let org = OrganizationId::new();
        let mut snap = frozen(org, 50);
        snap.surface = FeeSurface::Sniper;
        let sink = ScriptedSink::new(Some(snap));
        let p = poster(&cfg(true, false), Some(sink));
        assert_eq!(
            p.recognize(&fact(org)).await,
            RevenueOutcome::Refused(RevenueRefusal::PolicyMismatch)
        );

        let mut snap = frozen(org, 50);
        snap.asset = "USDC".into();
        let sink = ScriptedSink::new(Some(snap));
        let p = poster(&cfg(true, false), Some(sink));
        assert_eq!(
            p.recognize(&fact(org)).await,
            RevenueOutcome::Refused(RevenueRefusal::PolicyMismatch)
        );
    }

    #[tokio::test]
    async fn paper_revenue_is_only_written_when_the_operator_asked_for_it() {
        let org = OrganizationId::new();
        let mut snap = frozen(org, 50);
        snap.mode = ExecutionMode::Paper;
        let sink = ScriptedSink::new(Some(snap));
        let mut f = fact(org);
        f.mode = ExecutionMode::Paper;
        f.evidence = RevenueEvidence::PaperModel;

        let off = poster(&cfg(true, false), Some(sink.clone()));
        assert_eq!(
            off.recognize(&f).await,
            RevenueOutcome::Skipped(RevenueSkip::PaperNotPosted)
        );
        assert!(sink.written().is_empty());

        let on = poster(&cfg(true, true), Some(sink.clone()));
        assert!(on.recognize(&f).await.is_posted());
        assert_eq!(sink.written()[0].evidence, RevenueEvidence::PaperModel);
        assert_eq!(sink.written()[0].mode, ExecutionMode::Paper);
    }

    #[tokio::test]
    async fn disabled_and_storeless_posters_skip_explicitly() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let off = poster(&cfg(false, false), Some(sink.clone()));
        assert_eq!(
            off.recognize(&fact(org)).await,
            RevenueOutcome::Skipped(RevenueSkip::Disabled)
        );
        let storeless = poster(&cfg(true, false), None);
        assert_eq!(
            storeless.recognize(&fact(org)).await,
            RevenueOutcome::Skipped(RevenueSkip::NoStore)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_zero_fee_is_a_skip_not_a_row() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 0)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        assert_eq!(
            p.recognize(&fact(org)).await,
            RevenueOutcome::Skipped(RevenueSkip::ZeroFee)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_failed_write_is_never_reported_as_posted() {
        let org = OrganizationId::new();
        let sink = Arc::new(ScriptedSink {
            frozen: Some(frozen(org, 50)),
            policy_error: false,
            post_error: Some(RevenueRefusal::Storage),
            posted: Mutex::new(Vec::new()),
            replay: false,
            deployment_org: None,
            frozen_calls: Mutex::new(Vec::new()),
        });
        let p = poster(&cfg(true, false), Some(sink));
        let outcome = p.recognize(&fact(org)).await;
        assert_eq!(outcome, RevenueOutcome::Refused(RevenueRefusal::Storage));
        assert!(!outcome.is_posted());
        assert_eq!(outcome.label(), "refused:storage");
    }

    #[tokio::test]
    async fn an_unreadable_policy_is_a_refusal_not_a_default_rate() {
        let org = OrganizationId::new();
        let sink = Arc::new(ScriptedSink {
            frozen: Some(frozen(org, 50)),
            policy_error: true,
            post_error: None,
            posted: Mutex::new(Vec::new()),
            replay: false,
            deployment_org: None,
            frozen_calls: Mutex::new(Vec::new()),
        });
        let p = poster(&cfg(true, false), Some(sink.clone()));
        assert_eq!(
            p.recognize(&fact(org)).await,
            RevenueOutcome::Refused(RevenueRefusal::Storage)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_replay_is_reported_as_a_replay() {
        let org = OrganizationId::new();
        let sink = Arc::new(ScriptedSink {
            frozen: Some(frozen(org, 50)),
            policy_error: false,
            post_error: None,
            posted: Mutex::new(Vec::new()),
            replay: true,
            deployment_org: None,
            frozen_calls: Mutex::new(Vec::new()),
        });
        let p = poster(&cfg(true, false), Some(sink));
        let outcome = p.recognize(&fact(org)).await;
        assert_eq!(
            outcome,
            RevenueOutcome::Posted(RevenuePostOutcome::IdenticalReplay)
        );
        assert!(!outcome.is_posted(), "a replay is not a new row");
        assert_eq!(outcome.label(), "identical_replay");
    }

    #[tokio::test]
    async fn blank_identity_and_bad_notional_are_refused() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let mut f = fact(org);
        f.reference_id = "  ".into();
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::MissingIdentity)
        );
        let mut f = fact(org);
        f.intent_id = String::new();
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::MissingIdentity)
        );
        let mut f = fact(org);
        f.notional_micros = -1;
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::NegativeNotional)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn a_proven_fee_must_agree_with_the_frozen_policy() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        // Expected: 5_000_000 micros. An inflated "proven" fee is refused.
        let mut f = fact(org);
        f.proven_fee = Some(ProvenFee::Exact(9_000_000));
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::FeeMismatch)
        );
        assert!(sink.written().is_empty());

        // The exact proven amount is what gets posted.
        let mut f = fact(org);
        f.proven_fee = Some(ProvenFee::Exact(5_000_000));
        assert!(p.recognize(&f).await.is_posted());
        assert_eq!(sink.written()[0].fee_micros, 5_000_000);
    }

    #[tokio::test]
    async fn lamport_granularity_allows_one_micro_and_no_more() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let mut f = fact(org);
        f.proven_fee = Some(ProvenFee::Converted {
            micros: 4_999_999,
            slack_micros: 1,
        });
        assert!(p.recognize(&f).await.is_posted());
        assert_eq!(sink.written()[0].fee_micros, 4_999_999);

        let mut f = fact(org);
        f.proven_fee = Some(ProvenFee::Converted {
            micros: 4_999_998,
            slack_micros: 1,
        });
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::FeeMismatch)
        );
    }

    #[tokio::test]
    async fn a_deployment_intent_resolves_its_org_from_the_store() {
        let org = OrganizationId::new();
        let sink = Arc::new(ScriptedSink {
            frozen: Some(frozen(org, 50)),
            policy_error: false,
            post_error: None,
            posted: Mutex::new(Vec::new()),
            replay: false,
            deployment_org: Some(org),
            frozen_calls: Mutex::new(Vec::new()),
        });
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let mut f = fact(org);
        f.organization_id = None; // legacy deployment path
        assert!(p.recognize(&f).await.is_posted());
        assert_eq!(sink.written()[0].organization_id, org);
    }

    #[tokio::test]
    async fn an_unresolvable_deployment_org_refuses_instead_of_inventing_a_tenant() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(Some(frozen(org, 50)));
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let mut f = fact(org);
        f.organization_id = None;
        assert_eq!(
            p.recognize(&f).await,
            RevenueOutcome::Refused(RevenueRefusal::MissingIdentity)
        );
        assert!(sink.written().is_empty());
    }

    #[tokio::test]
    async fn freezing_records_the_policy_before_execution() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(None);
        let p = poster(&cfg(true, false), Some(sink.clone()));
        let policy = PlatformFeePolicy::new(75, None, 0).expect("policy");
        let outcome = p
            .freeze(
                Some(org),
                "int_1",
                FeeSurface::Copy,
                ExecutionMode::Live,
                "SOL",
                policy,
            )
            .await;
        assert_eq!(outcome, FreezeResult::Frozen);
        let calls = sink.frozen_calls.lock().expect("lock").clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].policy.fee_bps, 75);
        assert_eq!(calls[0].intent_id, "int_1");
        assert_eq!(calls[0].surface, FeeSurface::Copy);
    }

    #[tokio::test]
    async fn a_disabled_poster_does_not_freeze_and_says_so() {
        let org = OrganizationId::new();
        let sink = ScriptedSink::new(None);
        let p = poster(&cfg(false, false), Some(sink.clone()));
        let outcome = p
            .freeze(
                Some(org),
                "int_1",
                FeeSurface::Copy,
                ExecutionMode::Live,
                "SOL",
                PlatformFeePolicy::new(75, None, 0).expect("policy"),
            )
            .await;
        assert_eq!(outcome, FreezeResult::Skipped(RevenueSkip::Disabled));
        assert!(sink.frozen_calls.lock().expect("lock").is_empty());
        assert_eq!(outcome.label(), "skipped:disabled");
    }

    #[tokio::test]
    async fn every_outcome_has_a_stable_label() {
        assert_eq!(
            RevenueOutcome::Posted(RevenuePostOutcome::Inserted).label(),
            "posted"
        );
        for s in [
            RevenueSkip::Disabled,
            RevenueSkip::NoPoster,
            RevenueSkip::NoStore,
            RevenueSkip::PaperNotPosted,
            RevenueSkip::ZeroFee,
        ] {
            assert!(RevenueOutcome::Skipped(s).label().starts_with("skipped:"));
        }
        for r in [
            RevenueRefusal::LiveWithoutProof,
            RevenueRefusal::PaperWithLiveProof,
            RevenueRefusal::PolicyNotFrozen,
            RevenueRefusal::PolicyMismatch,
            RevenueRefusal::MissingIdentity,
            RevenueRefusal::FeeExceedsNotional,
            RevenueRefusal::FeeMismatch,
            RevenueRefusal::NegativeNotional,
            RevenueRefusal::Storage,
            RevenueRefusal::Conflict,
            RevenueRefusal::TenantMismatch,
        ] {
            assert!(RevenueOutcome::Refused(r).label().starts_with("refused:"));
            assert!(!r.as_str().is_empty());
        }
    }
}

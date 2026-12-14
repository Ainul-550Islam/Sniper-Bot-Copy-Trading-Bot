//! Tenant-scoped immutable fee projection journal for the sniper surface,
//! execution-wired (batch 36).
//!
//! [`TenantSniperFeeProjection`] is the [`module_sniper::platform_fee::SniperFeeProjection`]
//! the tenant module factory binds to every sniper engine it builds. Before this
//! batch the sniper entry assessed an atomic platform fee and froze the intent-time
//! rate (0077), but NO execution path wrote the tenant projection journal
//! (`platform_fee_projections`, 0076): a tenant's snipes were assessed fees while
//! its own per-surface fee statement stayed empty. This is the TENANT side — an
//! immutable, idempotent projection of the assessed fee, tied to the intent-time
//! policy. The realized-revenue ledger (0081) is the platform side, recognized
//! separately from a verified leg.
//!
//! It is explicitly NOT evidence of a confirmed chain transfer or settled
//! revenue: paper/simulate projections are non-cash (`Adjustments`), and a live
//! projection is still only a projection until the verified leg recognizes
//! revenue elsewhere.
//!
//! Contract: writes are BEST EFFORT — a failed freeze/record is logged and
//! metered (`sniper_fee_projection_errors_total`) and reported as `Refused`, never
//! failing the snipe. Every write binds the acting organization through the
//! tenant's [`TenantWriteScope`]; the repositories additionally org-assert each
//! row, so a projection can never be written under another tenant.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::billing::platform_fee::PlatformFeeCharge;
use bot_core::db::Database;
use bot_core::models::ExecutionMode;
use bot_core::obs::metrics;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::fee_policy_snapshot::{
    IntentFeePolicy, TenantIntentFeePolicyStore,
};
use bot_core::trading_repository::platform_fee::{FeeProjectionOutcome, TenantFeeProjectionStore};
use bot_core::trading_repository::write_scope::TenantWriteScope;
use module_sniper::platform_fee::{FeeProjectionStatus, SniperFeeProjection};
use tracing::warn;

/// The acting tenant's immutable sniper fee projection journal.
pub struct TenantSniperFeeProjection {
    policies: TenantIntentFeePolicyStore,
    projections: TenantFeeProjectionStore,
    write: TenantWriteScope,
}

impl TenantSniperFeeProjection {
    /// Bind the journal to ONE tenant's write scope.
    pub fn new(db: Arc<Database>, write: TenantWriteScope) -> Self {
        TenantSniperFeeProjection {
            policies: TenantIntentFeePolicyStore::new(Arc::clone(&db)),
            projections: TenantFeeProjectionStore::new(db),
            write,
        }
    }

    fn meter_error(op: &str) {
        metrics::global()
            .counter(
                "sniper_fee_projection_errors_total",
                "Tenant sniper fee projection freezes/records that failed.",
                &[("op", op)],
            )
            .inc();
    }
}

#[async_trait]
impl SniperFeeProjection for TenantSniperFeeProjection {
    async fn project_fee(
        &self,
        organization: OrganizationId,
        intent_id: &str,
        charge: &PlatformFeeCharge,
        mode: ExecutionMode,
    ) -> FeeProjectionStatus {
        // The sink owns the acting organization: refuse a charge attributed to
        // anyone else before touching the database (the repositories assert it
        // again, but failing here keeps the audit honest).
        if charge.organization_id != organization.to_string() {
            warn!(%organization, "sniper fee projection charge belongs to another organization");
            Self::meter_error("org_mismatch");
            return FeeProjectionStatus::Refused;
        }
        let Some(surface) = charge.surface else {
            warn!(%intent_id, "sniper fee projection charge has no surface");
            Self::meter_error("surface");
            return FeeProjectionStatus::Refused;
        };

        // Freeze the intent-time rate first (idempotent): the projection is only
        // meaningful against the policy that produced it, and a later config
        // change must not restate history.
        let snapshot = IntentFeePolicy {
            organization_id: organization,
            intent_id: intent_id.to_string(),
            surface,
            mode,
            asset: charge.asset.clone(),
            policy: charge.policy,
        };
        if let Err(error) = self.policies.freeze(&self.write, &snapshot).await {
            warn!(%organization, %intent_id, %error, "sniper fee policy freeze failed");
            Self::meter_error("freeze");
            return FeeProjectionStatus::Refused;
        }

        match self
            .projections
            .record_for_intent(&self.write, intent_id, charge, mode)
            .await
        {
            Ok(FeeProjectionOutcome::Inserted) => FeeProjectionStatus::Projected,
            Ok(FeeProjectionOutcome::IdenticalReplay) => FeeProjectionStatus::Replay,
            Err(error) => {
                warn!(%organization, %intent_id, %error, "sniper fee projection record failed");
                Self::meter_error("record");
                FeeProjectionStatus::Refused
            }
        }
    }
}

//! Tenant-scoped immutable fee projection journal, execution-wired (batch 32).
//!
//! [`TenantCopyFeeProjection`] is the [`module_copy::platform_fee::CopyFeeProjection`]
//! the tenant module factory binds to every copy engine it builds. Before this
//! batch the projection journal (`platform_fee_projections`, migration 0076)
//! existed and was tested in isolation, but NO execution path wrote it: a
//! tenant's mirrors were assessed platform fees, yet its own per-surface fee
//! statement stayed empty. The realized-revenue ledger (0081) is the platform
//! side; this is the TENANT side — an immutable, idempotent projection of the
//! assessed fee, tied to the intent-time policy (0077).
//!
//! It is explicitly NOT evidence of a confirmed chain transfer or settled
//! revenue: paper/simulate projections are non-cash (`Adjustments`), and a live
//! projection is still only a projection until the verified leg recognizes
//! revenue elsewhere.
//!
//! Contract: writes are BEST EFFORT — a failed freeze/record is logged and
//! metered (`copy_fee_projection_errors_total`) and reported as `Refused`, never
//! failing the mirror. Every write binds the acting organization through the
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
use module_copy::platform_fee::{CopyFeeProjection, FeeProjectionStatus};
use tracing::warn;

/// The acting tenant's immutable fee projection journal.
pub struct TenantCopyFeeProjection {
    policies: TenantIntentFeePolicyStore,
    projections: TenantFeeProjectionStore,
    write: TenantWriteScope,
}

impl TenantCopyFeeProjection {
    /// Bind the journal to ONE tenant's write scope.
    pub fn new(db: Arc<Database>, write: TenantWriteScope) -> Self {
        TenantCopyFeeProjection {
            policies: TenantIntentFeePolicyStore::new(Arc::clone(&db)),
            projections: TenantFeeProjectionStore::new(db),
            write,
        }
    }

    fn meter_error(op: &str) {
        metrics::global()
            .counter(
                "copy_fee_projection_errors_total",
                "Tenant copy fee projection freezes/records that failed.",
                &[("op", op)],
            )
            .inc();
    }
}

#[async_trait]
impl CopyFeeProjection for TenantCopyFeeProjection {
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
            warn!(%organization, "copy fee projection charge belongs to another organization");
            Self::meter_error("org_mismatch");
            return FeeProjectionStatus::Refused;
        }
        let Some(surface) = charge.surface else {
            warn!(%intent_id, "copy fee projection charge has no surface");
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
            warn!(%organization, %intent_id, %error, "copy fee policy freeze failed");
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
                warn!(%organization, %intent_id, %error, "copy fee projection record failed");
                Self::meter_error("record");
                FeeProjectionStatus::Refused
            }
        }
    }
}

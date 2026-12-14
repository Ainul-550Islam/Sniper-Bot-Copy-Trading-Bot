//! Tenant fee PROJECTION journal for the sniper surface (batch 36).
//!
//! The sniper entry already assesses an atomic platform fee and freezes the
//! intent-time rate (`freeze_sniper_fee_policy`, 0077). Until this batch it never
//! recorded the acting tenant's immutable fee PROJECTION (`platform_fee_projections`,
//! 0076): a tenant's snipes were assessed fees while its own per-surface fee
//! statement stayed empty. The entry direct-curve seam now records it under the
//! acting organization, exactly as the copy entry seam does (batch 32).
//!
//! A projection is NOT revenue and NOT a confirmed transfer: paper/simulate rows
//! are non-cash, and the realized-revenue ledger (0081) is recognized separately
//! from a verified leg. Operator mode (no tenant context / no bound sink) is
//! byte-for-byte unchanged.

use std::sync::Arc;

use bot_core::billing::platform_fee::PlatformFeeCharge;
use bot_core::billing::revenue::lamports_to_micros;
use bot_core::config::PlatformFeeConfig;
use bot_core::error::{BotError, BotResult};
use bot_core::events::AppEvent;
use bot_core::models::ExecutionMode;
use bot_core::state::Shared;
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use solana_sdk::pubkey::Pubkey;
use tracing::warn;

/// Outcome of one tenant fee-projection attempt (closed audit vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeeProjectionStatus {
    /// A new immutable projection row was inserted.
    Projected,
    /// The same tenant/charge/payload was already journaled (idempotent replay).
    Replay,
    /// Nothing to project (no tenant context, no sink, or no assessed fee).
    Skipped,
    /// The projection was refused fail-closed (bad policy/amount/backend error).
    Refused,
}

impl FeeProjectionStatus {
    /// Stable machine-readable label for the audit trail.
    pub fn label(self) -> &'static str {
        match self {
            FeeProjectionStatus::Projected => "projected",
            FeeProjectionStatus::Replay => "identical_replay",
            FeeProjectionStatus::Skipped => "skipped",
            FeeProjectionStatus::Refused => "refused",
        }
    }
}

/// Tenant-scoped immutable fee-projection sink for the sniper surface. The
/// server binds a PostgreSQL implementation over the tenant fee repositories;
/// without it (operator mode, or a factory that does not bind one) the engine
/// records no projection and behaviour is unchanged. Implementations MUST scope
/// every write to the acting organization and fail closed on a mismatch.
#[async_trait::async_trait]
pub trait SniperFeeProjection: Send + Sync {
    /// Freeze the intent-time policy for this tenant (idempotent) and record the
    /// immutable projection linked to it. Best effort: a backend failure is
    /// logged + metered and reported as [`FeeProjectionStatus::Refused`]; it
    /// never fails the snipe.
    async fn project_fee(
        &self,
        organization: OrganizationId,
        intent_id: &str,
        charge: &PlatformFeeCharge,
        mode: ExecutionMode,
    ) -> FeeProjectionStatus;
}

/// Build the deterministic sniper fee charge for one snipe intent.
///
/// The charge id is derived from the intent id, so a replayed detection or a
/// post-crash retry maps onto the SAME projection (idempotent), never a second
/// charge. The policy mirrors `freeze_sniper_fee_policy` exactly (bps, no cap,
/// minimum in micros) so the frozen intent policy and the projection agree.
/// `venue` is the executing route's [`Venue`] label (batch 39): the direct-curve
/// seam passes `pump.fun`, the Raydium CPMM seam passes `raydium-cpmm`, the
/// Raydium LaunchLab seam passes `raydium-launchlab` (batch 40), so the
/// projection is attributed to the venue the fee was actually assessed on.
/// Refuses fail-closed when the configured rate exceeds the policy bound.
pub(crate) fn build_sniper_fee_charge(
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
    venue: &str,
) -> BotResult<PlatformFeeCharge> {
    use bot_core::billing::platform_fee::{FeeSurface, PlatformFeePolicy};
    let bps = u16::try_from(cfg.bps)
        .map_err(|_| BotError::invalid("sniper platform fee rate exceeds the policy bound"))?;
    let policy = PlatformFeePolicy::new(bps, None, lamports_to_micros(cfg.min_fee_lamports))
        .map_err(|e| BotError::invalid(format!("sniper platform fee policy: {e}")))?;
    let charge = PlatformFeeCharge::assess(
        format!("sniper-fee:{intent_id}"),
        // The acting organization is stamped by the sink's write scope; the
        // charge carries the payer wallet as the tenant book identity here and
        // the sink re-binds organization_id to the acting tenant before SQL.
        payer.to_string(),
        venue,
        "SOL",
        lamports_to_micros(notional_lamports),
        policy,
        payer.to_string(),
        cfg.vault.clone(),
    )
    .map_err(|e| BotError::invalid(format!("sniper platform fee assessment: {e}")))?;
    Ok(charge.with_surface(FeeSurface::Sniper))
}

/// Record the tenant's fee projection at a sniper entry/exit seam.
///
/// No-op without a tenant context or a bound projection sink (operator mode is
/// unchanged). The charge's `organization_id` is re-bound to the acting tenant
/// by the sink before any write; a refusal is audited, never silently dropped,
/// and never fails the snipe. `venue` attributes the projection to the executing
/// route (batch 39): the curve seams pass `pump.fun`, the CPMM entry seam passes
/// `raydium-cpmm`, the LaunchLab entry seam passes `raydium-launchlab` (batch 40).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn project_tenant_sniper_fee(
    state: &Shared,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    projection: Option<&Arc<dyn SniperFeeProjection>>,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
    mode: ExecutionMode,
    venue: &str,
) {
    let (Some(ctx), Some(projection)) = (tenant, projection) else {
        return;
    };
    let organization = ctx.organization_id();
    let status = match build_sniper_fee_charge(cfg, intent_id, notional_lamports, payer, venue) {
        Ok(mut charge) => {
            // The sink owns the acting organization; stamp it onto the charge so
            // the repository's org assertion and the write scope agree.
            charge.organization_id = organization.to_string();
            projection
                .project_fee(organization, intent_id, &charge, mode)
                .await
        }
        Err(error) => {
            warn!(%intent_id, %error, "sniper fee projection charge refused");
            FeeProjectionStatus::Refused
        }
    };
    state.events.publish(AppEvent::Audit {
        ts: Utc::now(),
        actor: "sniper".into(),
        action: "sniper.platform_fee.projection".into(),
        target: Some(intent_id.to_string()),
        outcome: format!("status={}", status.label()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::models::Venue;

    #[test]
    fn a_sniper_fee_charge_carries_the_intent_identity_policy_and_surface() {
        use bot_core::billing::platform_fee::FeeSurface;
        let payer = Pubkey::new_unique();
        let mut cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: 100,
            min_fee_lamports: 10_000,
            ..Default::default()
        };
        let charge = build_sniper_fee_charge(
            &cfg,
            "snipe-xyz",
            500_000_000,
            &payer,
            Venue::PumpFun.as_str(),
        )
        .expect("charge builds");
        assert_eq!(charge.charge_id, "sniper-fee:snipe-xyz");
        assert_eq!(charge.surface, Some(FeeSurface::Sniper));
        assert_eq!(charge.asset, "SOL");
        assert_eq!(charge.venue, Venue::PumpFun.as_str());
        assert_eq!(charge.policy.fee_bps, 100);
        assert_eq!(charge.policy.minimum_micros, lamports_to_micros(10_000));
        // 0.5 SOL = 500_000 micros; 1% = 5_000 micros.
        assert_eq!(charge.notional_micros, 500_000);
        assert_eq!(charge.fee_micros, 5_000);
        assert_eq!(charge.tenant_wallet, payer.to_string());
        assert_eq!(charge.platform_wallet, cfg.vault);

        // The same intent always maps to the same charge id (idempotent identity).
        cfg.bps = 200;
        let again = build_sniper_fee_charge(
            &cfg,
            "snipe-xyz",
            500_000_000,
            &payer,
            Venue::PumpFun.as_str(),
        )
        .unwrap();
        assert_eq!(again.charge_id, charge.charge_id);
    }

    #[test]
    fn a_sniper_fee_charge_attributes_the_executing_route_venue() {
        // Batch 39: the projection is attributed to the venue the fee was
        // assessed on. The direct-curve seam keeps pump.fun; the Raydium CPMM
        // entry seam records raydium-cpmm. The charge identity is venue-agnostic
        // (one intent → one charge), so only the venue label differs.
        let payer = Pubkey::new_unique();
        let cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: 100,
            min_fee_lamports: 10_000,
            ..Default::default()
        };
        let curve = build_sniper_fee_charge(
            &cfg,
            "snipe-route",
            500_000_000,
            &payer,
            Venue::PumpFun.as_str(),
        )
        .expect("curve charge builds");
        let cpmm = build_sniper_fee_charge(
            &cfg,
            "snipe-route",
            500_000_000,
            &payer,
            Venue::RaydiumCpmm.as_str(),
        )
        .expect("cpmm charge builds");
        assert_eq!(curve.venue, "pump.fun");
        assert_eq!(cpmm.venue, "raydium-cpmm");
        assert_eq!(cpmm.venue, Venue::RaydiumCpmm.as_str());
        // Same intent → same deterministic charge id regardless of route label.
        assert_eq!(curve.charge_id, cpmm.charge_id);
        assert_eq!(cpmm.fee_micros, 5_000);
    }

    #[test]
    fn a_sniper_fee_charge_attributes_the_launchlab_route_venue() {
        // Batch 40: the LaunchLab entry seam records raydium-launchlab. The
        // charge identity stays intent-derived, so the route label never forks
        // the idempotent charge id.
        let payer = Pubkey::new_unique();
        let cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: 100,
            min_fee_lamports: 10_000,
            ..Default::default()
        };
        let ll = build_sniper_fee_charge(
            &cfg,
            "snipe-ll",
            500_000_000,
            &payer,
            Venue::RaydiumLaunchLab.as_str(),
        )
        .expect("launchlab charge builds");
        assert_eq!(ll.venue, "raydium-launchlab");
        assert_eq!(ll.venue, Venue::RaydiumLaunchLab.as_str());
        assert_eq!(ll.charge_id, "sniper-fee:snipe-ll");
        assert_eq!(ll.fee_micros, 5_000);
        let curve = build_sniper_fee_charge(
            &cfg,
            "snipe-ll",
            500_000_000,
            &payer,
            Venue::PumpFun.as_str(),
        )
        .unwrap();
        assert_eq!(curve.charge_id, ll.charge_id);
    }

    #[test]
    fn an_out_of_bound_rate_is_refused_not_wrapped() {
        let payer = Pubkey::new_unique();
        let cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: u64::from(u16::MAX) + 1, // beyond the u16 policy bound
            ..Default::default()
        };
        assert!(build_sniper_fee_charge(
            &cfg,
            "snipe-big",
            1_000_000,
            &payer,
            Venue::PumpFun.as_str()
        )
        .is_err());
    }
}

//! Atomic SOL fee instruction preparation for copy routes.
//!
//! Fee instruction preparation alone is not proof that a transaction landed.
//! A separately verified direct fee leg is posted as a tenant fee expense in
//! the global accounting ledger.
//!
//! Part A adds the two halves of realized revenue around that same fact:
//! * [`freeze_direct_fee_policy`] runs BEFORE the broadcast and records the
//!   intent-time rate (0077), so a later config change cannot restate history;
//! * after the leg is verified, the platform side is recognized through
//!   `bot_core::billing::revenue` (0081), once per (org, intent, surface).
//!
//! Neither step collects money, and neither turns an assessed fee into
//! revenue: only the verified leg does.
use bot_core::accounting::{AccountingEvent, Applied, EventKind};
use bot_core::config::PlatformFeeConfig;
use bot_core::error::{BotError, BotResult};
use bot_core::events::AppEvent;
use bot_core::models::{BotModule, ExecutionMode, Venue};
use bot_core::state::Shared;
use chrono::Utc;
use solana_kit::confirmed_fee::ConfirmedDirectFee;
use solana_kit::fee_transfer::{build_fee_transfer_ix, compute_fee, FeeSkipReason};
use solana_sdk::{instruction::Instruction, pubkey::Pubkey, signature::Signature};
use std::sync::Arc;
use tracing::warn;

use bot_core::billing::revenue::lamports_to_micros;

/// Prepare a direct-route fee and audit the assessment. Invalid configured
/// vaults fail closed rather than silently omitting an otherwise charged fee.
pub fn direct_fee_instruction(
    state: &Shared,
    payer: &Pubkey,
    notional_lamports: u64,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
) -> BotResult<Option<Instruction>> {
    let decision = compute_fee(notional_lamports, cfg);
    // A System Program transfer from an account to itself cannot establish
    // platform revenue. Refuse before broadcasting rather than later treating
    // the resulting no-op as a collected fee.
    if decision.reason == FeeSkipReason::Charged
        && solana_kit::fee_transfer::vault_pubkey(cfg).as_ref() == Some(payer)
    {
        state.events.publish(AppEvent::Audit {
            ts: chrono::Utc::now(),
            actor: "copy".into(),
            action: "copy.platform_fee.assessed".into(),
            target: Some(intent_id.to_string()),
            outcome: format!(
                "reason={:?} notional_lamports={} fee_lamports={} status=rejected_self_transfer",
                decision.reason, notional_lamports, decision.lamports
            ),
        });
        return Err(BotError::invalid(
            "copy platform fee vault must differ from payer",
        ));
    }
    let instruction = build_fee_transfer_ix(payer, notional_lamports, cfg);
    if decision.reason == FeeSkipReason::Charged && instruction.is_none() {
        state.events.publish(AppEvent::Audit {
            ts: chrono::Utc::now(),
            actor: "copy".into(),
            action: "copy.platform_fee.assessed".into(),
            target: Some(intent_id.to_string()),
            outcome: format!(
                "reason={:?} notional_lamports={} fee_lamports={} status=rejected_invalid_vault",
                decision.reason, notional_lamports, decision.lamports
            ),
        });
        return Err(BotError::invalid(
            "copy platform fee vault is not a valid Solana public key",
        ));
    }
    state.events.publish(AppEvent::Audit {
        ts: chrono::Utc::now(),
        actor: "copy".into(),
        action: "copy.platform_fee.assessed".into(),
        target: Some(intent_id.to_string()),
        outcome: format!(
            "reason={:?} notional_lamports={} fee_lamports={} status=prepared",
            decision.reason, notional_lamports, decision.lamports
        ),
    });
    Ok(instruction.map(|(instruction, _)| instruction))
}

/// Record one locally verified native-SOL fee leg as a tenant fee expense in
/// the global ledger. The idempotency identity is the exact transaction
/// signature, destination vault and lamport amount, so a confirmed replay
/// cannot charge the wallet's accounting book twice. This is NOT platform
/// revenue, a vault reconciliation, or proof of a later payout.
pub(crate) async fn book_verified_direct_fee(
    state: &Shared,
    proof: &ConfirmedDirectFee,
    intent_id: &str,
    notional_lamports: u64,
) -> Applied {
    // One transaction signature is one fact. Payer, vault and amount remain
    // in the payload, so a replay claiming different economics under the
    // same signature is a conflict, not a second fee event.
    let reference_id = format!("confirmed-direct-fee:{}", proof.signature);
    let event = AccountingEvent {
        kind: EventKind::Fee,
        module: BotModule::Copy,
        venue: Venue::PumpFun,
        wallet: proof.payer.to_string(),
        strategy: "copy".into(),
        asset: "SOL".into(),
        quote_asset: "SOL".into(),
        side: None,
        quantity: 0.0,
        price: None,
        quote_amount: 0.0,
        fee: bot_core::maths::lamports_to_sol(proof.lamports),
        mode: ExecutionMode::Live,
        reference_id,
        correlation_id: Some(format!("confirmed-direct-fee:{}", proof.signature)),
        position_id: None,
        trade_id: None,
        counterparty_wallet: Some(proof.vault.to_string()),
        ts: Utc::now(),
        detail: format!(
            "intent={} slot={} payer={} vault={} verified_direct_fee_lamports={}",
            intent_id.trim(),
            proof.slot,
            proof.payer,
            proof.vault,
            proof.lamports
        ),
    };
    let applied = state.submit_ledger_event(BotModule::Copy, event).await;
    // Only a NEW tenant expense recognizes revenue. A duplicate proof is the
    // same fact, and the revenue ledger is idempotent on (org, intent,
    // surface) anyway — but asking twice would publish a misleading audit.
    if matches!(applied, Applied::New(_)) {
        recognize_direct_fee_revenue(state, proof, intent_id, notional_lamports).await;
    }
    applied
}

/// Freeze the intent-time fee policy for a direct-route copy fee, BEFORE the
/// money-moving broadcast. Thin wrapper over the shared core helper so every
/// SOL-fee surface records the same snapshot shape.
pub async fn freeze_direct_fee_policy(
    state: &Shared,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    mode: ExecutionMode,
) {
    bot_core::billing::revenue::freeze_sol_fee_policy(
        state,
        cfg,
        intent_id,
        mode,
        bot_core::billing::platform_fee::FeeSurface::Copy,
        "copy",
    )
    .await;
}

/// Recognize the platform side of a VERIFIED direct fee leg. Called only after
/// the tenant expense was booked from chain proof, so the evidence is a
/// confirmed fill and the amount is the proven one.
async fn recognize_direct_fee_revenue(
    state: &Shared,
    proof: &ConfirmedDirectFee,
    intent_id: &str,
    notional_lamports: u64,
) {
    // No silent paths: an absent poster is still an audited outcome, and a
    // disabled poster produces its own explicit `skipped:disabled` inside
    // `recognize` (with metrics), so it is NOT short-circuited here.
    let Some(poster) = state.revenue() else {
        state.events.publish(AppEvent::Audit {
            ts: Utc::now(),
            actor: "copy".into(),
            action: "copy.platform_revenue".into(),
            target: Some(intent_id.to_string()),
            outcome: "skipped:no_poster".into(),
        });
        return;
    };
    let fact = bot_core::billing::revenue::RevenueFact {
        organization_id: None, // deployment organization, resolved by the sink
        intent_id: intent_id.to_string(),
        surface: bot_core::billing::platform_fee::FeeSurface::Copy,
        mode: ExecutionMode::Live,
        evidence: bot_core::trading_repository::platform_revenue::RevenueEvidence::ConfirmedFill,
        reference_id: proof.signature.to_string(),
        asset: "SOL".into(),
        notional_micros: lamports_to_micros(notional_lamports),
        proven_fee: Some(bot_core::billing::revenue::ProvenFee::Converted {
            micros: lamports_to_micros(proof.lamports),
            slack_micros: 1,
        }),
        wallet: Some(proof.payer.to_string()),
        trade_id: None,
        position_id: None,
        occurred_at: Utc::now(),
    };
    let outcome = poster.recognize(&fact).await;
    state.events.publish(AppEvent::Audit {
        ts: Utc::now(),
        actor: "copy".into(),
        action: "copy.platform_revenue".into(),
        target: Some(intent_id.to_string()),
        outcome: outcome.label(),
    });
}

fn applied_label(applied: &Applied) -> &'static str {
    match applied {
        Applied::New(_) => "new",
        Applied::Duplicate => "duplicate",
        Applied::Rejected(_) => "rejected",
    }
}

/// Verify a direct fee leg only after the execution reports a live
/// confirmation, then post that exact leg to the global ledger. A missing,
/// ambiguous, unverifiable or tampered transaction remains unresolved and
/// books no fee. RPC data, commitment and provider honesty remain trusted.
pub async fn audit_confirmed_direct_fee(
    state: &Shared,
    rpc: &solana_kit::rpc::Rpc,
    payer: &Pubkey,
    notional_lamports: u64,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    result: &solana_kit::execute::ExecutionResult,
) {
    // Classify the finished attempt, not the current mutable mode: a kill
    // switch may have changed live to simulate after broadcast.
    if result.paper || result.status != solana_kit::execute::ExecStatus::Confirmed {
        return;
    }
    let decision = compute_fee(notional_lamports, cfg);
    if decision.reason != FeeSkipReason::Charged {
        return;
    }
    let proof = async {
        // A signature that never left the process cannot establish a fee,
        // even if a test fixture or stale result carries one.
        let broadcast = result
            .broadcast_signature()
            .ok_or_else(|| BotError::invalid("missing confirmed broadcast signature"))?;
        let signature: Signature = broadcast
            .parse()
            .map_err(|_| BotError::invalid("invalid confirmed signature"))?;
        let vault = solana_kit::fee_transfer::vault_pubkey(cfg)
            .ok_or_else(|| BotError::invalid("invalid fee vault"))?;
        let transaction = rpc
            .get_transaction(&signature)
            .await?
            .ok_or_else(|| BotError::invalid("confirmed transaction unavailable"))?;
        solana_kit::confirmed_fee::verify_confirmed_direct_fee(
            &transaction,
            &signature,
            payer,
            &vault,
            decision.lamports,
        )
    }
    .await;
    let outcome = match proof {
        Ok(verified) => {
            let applied =
                book_verified_direct_fee(state, &verified, intent_id, notional_lamports).await;
            format!(
                "status=verified_direct_leg slot={} fee_lamports={} ledger={}",
                verified.slot,
                verified.lamports,
                applied_label(&applied)
            )
        }
        Err(error) => format!(
            "status=unresolved_direct_leg fee_lamports={} error={error}",
            decision.lamports
        ),
    };
    state.events.publish(AppEvent::Audit {
        ts: chrono::Utc::now(),
        actor: "copy".into(),
        action: "copy.platform_fee.confirmation".into(),
        target: Some(intent_id.to_string()),
        outcome,
    });
}

/// Apply Jupiter fee using a SOL notional, checking the configured destination
/// is an initialized WSOL token account before producing a fee-bearing quote.
/// Audit means prepared, not collected; reconciliation must establish landing.
pub async fn jupiter_fee_request(
    state: &Shared,
    rpc: &solana_kit::rpc::Rpc,
    request: solana_kit::jupiter::QuoteRequest,
    notional_lamports: u64,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    actor: &str,
) -> BotResult<solana_kit::jupiter::QuoteRequest> {
    let prepared =
        solana_kit::fee_transfer::prepare_jupiter_fee_request(rpc, request, cfg, notional_lamports)
            .await;
    let (request, decision) = match prepared {
        Ok(value) => value,
        Err(error) => {
            let decision = compute_fee(notional_lamports, cfg);
            state.events.publish(AppEvent::Audit {
                ts: chrono::Utc::now(),
                actor: actor.into(),
                action: format!("{actor}.platform_fee.assessed"),
                target: Some(intent_id.to_string()),
                outcome: format!(
                    "reason={:?} notional_lamports={} fee_lamports={} status=rejected_jupiter_fee_preparation",
                    decision.reason, notional_lamports, decision.lamports
                ),
            });
            return Err(error);
        }
    };
    state.events.publish(AppEvent::Audit {
        ts: chrono::Utc::now(),
        actor: actor.into(),
        action: format!("{actor}.platform_fee.assessed"),
        target: Some(intent_id.to_string()),
        outcome: format!(
            "reason={:?} notional_lamports={} fee_lamports={} status=prepared",
            decision.reason, notional_lamports, decision.lamports
        ),
    });
    Ok(request)
}

/// Validate the account's token program, WSOL mint and initialized state.
pub fn validate_wsol_fee_account(account: &solana_sdk::account::Account) -> BotResult<()> {
    solana_kit::fee_transfer::validate_wsol_fee_account(account)
}

// ---- Batch 32: the tenant's immutable fee PROJECTION journal, execution-wired ----
//
// The realized-revenue ledger (0081) is the platform side, recognized only from
// a verified leg. The tenant PROJECTION journal (0076) is the tenant's own
// per-surface fee statement: an immutable, idempotent projection of the fee a
// mirror is assessed, tied to the intent-time policy (0077). It is explicitly
// NOT evidence of a confirmed transfer or settled revenue. Until this batch no
// execution path wrote it — the store existed and was tested in isolation, but
// a tenant's `platform_fee_projections` stayed empty while its mirrors were
// assessed fees. The entry direct-curve seam now records it under the acting
// organization.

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

/// Tenant-scoped immutable fee-projection sink. The server binds a PostgreSQL
/// implementation over the tenant fee repositories; without it (operator mode,
/// or a factory that does not bind one) the engine records no projection and
/// behaviour is unchanged. Implementations MUST scope every write to the acting
/// organization and fail closed on a mismatch.
#[async_trait::async_trait]
pub trait CopyFeeProjection: Send + Sync {
    /// Freeze the intent-time policy for this tenant (idempotent) and record the
    /// immutable projection linked to it. Best effort: a backend failure is
    /// logged + metered and reported as [`FeeProjectionStatus::Refused`]; it
    /// never fails the trade.
    async fn project_fee(
        &self,
        organization: bot_core::tenant::OrganizationId,
        intent_id: &str,
        charge: &bot_core::billing::platform_fee::PlatformFeeCharge,
        mode: ExecutionMode,
    ) -> FeeProjectionStatus;
}

/// Build the deterministic direct-curve fee charge for one mirror intent.
///
/// The charge id is derived from the intent id, so a replayed feed event or a
/// post-crash retry maps onto the SAME projection (idempotent), never a second
/// charge. The policy mirrors [`freeze_direct_fee_policy`] exactly (bps, no cap,
/// minimum in micros) so the frozen intent policy and the projection agree.
/// Refuses fail-closed when the configured rate exceeds the policy bound.
pub(crate) fn build_direct_fee_charge(
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
) -> BotResult<bot_core::billing::platform_fee::PlatformFeeCharge> {
    build_route_fee_charge(
        cfg,
        intent_id,
        notional_lamports,
        payer,
        Venue::PumpFun.as_str(),
        cfg.vault.clone(),
    )
}

/// Build the deterministic Jupiter-route fee charge for one mirror intent
/// (batch 34). Same identity, policy and assessment as the direct route; the
/// venue is the aggregator and the platform wallet is the validated WSOL fee
/// token account Jupiter deducts into (not the native-SOL vault).
pub(crate) fn build_jupiter_fee_charge(
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
) -> BotResult<bot_core::billing::platform_fee::PlatformFeeCharge> {
    build_route_fee_charge(
        cfg,
        intent_id,
        notional_lamports,
        payer,
        Venue::Jupiter.as_str(),
        cfg.jupiter_fee_account.clone(),
    )
}

/// Shared route charge builder: one deterministic `copy-fee:{intent}` identity,
/// one policy shape (bps, no cap, minimum in micros) and one assessment, with
/// the route's venue and fee destination. Refuses fail-closed when the
/// configured rate exceeds the policy bound.
fn build_route_fee_charge(
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
    venue: &str,
    platform_wallet: String,
) -> BotResult<bot_core::billing::platform_fee::PlatformFeeCharge> {
    use bot_core::billing::platform_fee::{FeeSurface, PlatformFeeCharge, PlatformFeePolicy};
    let bps = u16::try_from(cfg.bps)
        .map_err(|_| BotError::invalid("copy platform fee rate exceeds the policy bound"))?;
    let policy = PlatformFeePolicy::new(bps, None, lamports_to_micros(cfg.min_fee_lamports))
        .map_err(|e| BotError::invalid(format!("copy platform fee policy: {e}")))?;
    let charge = PlatformFeeCharge::assess(
        format!("copy-fee:{intent_id}"),
        // The acting organization is stamped by the sink's write scope; the
        // charge carries the payer wallet as the tenant book identity here and
        // the sink re-binds organization_id to the acting tenant before SQL.
        payer.to_string(),
        venue,
        "SOL",
        lamports_to_micros(notional_lamports),
        policy,
        payer.to_string(),
        platform_wallet,
    )
    .map_err(|e| BotError::invalid(format!("copy platform fee assessment: {e}")))?;
    Ok(charge.with_surface(FeeSurface::Copy))
}

/// Record the tenant's fee projection at the entry direct-curve seam.
///
/// No-op without a tenant context or a bound projection sink (operator mode is
/// unchanged). The charge's `organization_id` is re-bound to the acting tenant
/// by the sink before any write; a refusal is audited, never silently dropped,
/// and never fails the mirror.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn project_tenant_direct_fee(
    state: &Shared,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    projection: Option<&Arc<dyn CopyFeeProjection>>,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
    mode: ExecutionMode,
) {
    project_tenant_charge(
        state,
        tenant,
        projection,
        build_direct_fee_charge(cfg, intent_id, notional_lamports, payer),
        intent_id,
        mode,
    )
    .await;
}

/// Record the tenant's fee projection at a Jupiter-route seam (batch 34).
/// Same contract as the direct seam: no-op without a tenant context or a bound
/// sink, the sink re-binds the acting organization, a refusal is audited and
/// never fails the mirror. The charge carries the aggregator venue and the WSOL
/// fee account; the notional is the SOL amount the fee was assessed on.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn project_tenant_jupiter_fee(
    state: &Shared,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    projection: Option<&Arc<dyn CopyFeeProjection>>,
    cfg: &PlatformFeeConfig,
    intent_id: &str,
    notional_lamports: u64,
    payer: &Pubkey,
    mode: ExecutionMode,
) {
    project_tenant_charge(
        state,
        tenant,
        projection,
        build_jupiter_fee_charge(cfg, intent_id, notional_lamports, payer),
        intent_id,
        mode,
    )
    .await;
}

/// Shared projection terminal: stamp the acting organization onto the charge,
/// hand it to the bound sink (which freezes the intent policy then records the
/// immutable projection), and audit the closed-vocabulary outcome.
async fn project_tenant_charge(
    state: &Shared,
    tenant: Option<&solana_kit::tenant_signing_context::TenantSigningContext>,
    projection: Option<&Arc<dyn CopyFeeProjection>>,
    charge: BotResult<bot_core::billing::platform_fee::PlatformFeeCharge>,
    intent_id: &str,
    mode: ExecutionMode,
) {
    let (Some(ctx), Some(projection)) = (tenant, projection) else {
        return;
    };
    let organization = ctx.organization_id();
    let status = match charge {
        Ok(mut charge) => {
            // The sink owns the acting organization; stamp it onto the charge so
            // the repository's org assertion and the write scope agree.
            charge.organization_id = organization.to_string();
            projection
                .project_fee(organization, intent_id, &charge, mode)
                .await
        }
        Err(error) => {
            warn!(%intent_id, %error, "copy fee projection charge refused");
            FeeProjectionStatus::Refused
        }
    };
    state.events.publish(AppEvent::Audit {
        ts: Utc::now(),
        actor: "copy".into(),
        action: "copy.platform_fee.projection".into(),
        target: Some(intent_id.to_string()),
        outcome: format!("status={}", status.label()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::accounting::{Account, EventKind};
    use bot_core::config::AppConfig;
    use bot_core::state::AppState;
    use solana_sdk::signature::{Keypair, Signer};

    // ---- Batch 32: the deterministic direct-curve fee charge ----

    #[test]
    fn a_direct_fee_charge_carries_the_intent_identity_policy_and_surface() {
        use bot_core::billing::platform_fee::FeeSurface;
        let payer = Pubkey::new_unique();
        let mut cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: 100,
            min_fee_lamports: 10_000,
            ..Default::default()
        };
        let charge = build_direct_fee_charge(&cfg, "intent-xyz", 500_000_000, &payer)
            .expect("charge builds");
        assert_eq!(charge.charge_id, "copy-fee:intent-xyz");
        assert_eq!(charge.surface, Some(FeeSurface::Copy));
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
        let again = build_direct_fee_charge(&cfg, "intent-xyz", 500_000_000, &payer).unwrap();
        assert_eq!(again.charge_id, charge.charge_id);
    }

    #[test]
    fn an_out_of_bound_rate_is_refused_not_wrapped() {
        let payer = Pubkey::new_unique();
        let cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps: u64::from(u16::MAX) + 1, // beyond the u16 policy bound
            ..Default::default()
        };
        assert!(build_direct_fee_charge(&cfg, "intent-big", 1_000_000, &payer).is_err());
    }

    // ---- Batch 34: the deterministic Jupiter-route fee charge ----

    #[test]
    fn a_jupiter_fee_charge_carries_the_aggregator_venue_and_wsol_destination() {
        use bot_core::billing::platform_fee::FeeSurface;
        let payer = Pubkey::new_unique();
        let wsol_account = Pubkey::new_unique().to_string();
        let mut cfg = PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            jupiter_fee_account: wsol_account.clone(),
            bps: 100,
            min_fee_lamports: 10_000,
        };
        let charge = build_jupiter_fee_charge(&cfg, "intent-jup", 500_000_000, &payer)
            .expect("charge builds");
        assert_eq!(charge.charge_id, "copy-fee:intent-jup");
        assert_eq!(charge.surface, Some(FeeSurface::Copy));
        assert_eq!(charge.asset, "SOL");
        assert_eq!(charge.venue, Venue::Jupiter.as_str());
        // The Jupiter fee lands in the WSOL token account, not the SOL vault.
        assert_eq!(charge.platform_wallet, wsol_account);
        assert_ne!(charge.platform_wallet, cfg.vault);
        assert_eq!(charge.policy.fee_bps, 100);
        assert_eq!(charge.policy.minimum_micros, lamports_to_micros(10_000));
        assert_eq!(charge.notional_micros, 500_000);
        assert_eq!(charge.fee_micros, 5_000);

        // Same intent -> same charge id (idempotent identity), route-stable.
        cfg.bps = 200;
        let again = build_jupiter_fee_charge(&cfg, "intent-jup", 500_000_000, &payer).unwrap();
        assert_eq!(again.charge_id, charge.charge_id);
    }

    #[test]
    fn a_jupiter_out_of_bound_rate_is_refused_not_wrapped() {
        let payer = Pubkey::new_unique();
        let cfg = PlatformFeeConfig {
            jupiter_fee_account: Pubkey::new_unique().to_string(),
            bps: u64::from(u16::MAX) + 1,
            ..Default::default()
        };
        assert!(build_jupiter_fee_charge(&cfg, "intent-jup-big", 1_000_000, &payer).is_err());
    }

    #[tokio::test]
    async fn verified_fee_is_exact_balanced_and_idempotent_per_signature() {
        let state = AppState::new(AppConfig::from_defaults());
        let payer = Keypair::new();
        let vault = Pubkey::new_unique();
        let proof = ConfirmedDirectFee {
            signature: payer.sign_message(b"verified platform fee"),
            slot: 77,
            payer: payer.pubkey(),
            vault,
            lamports: 12_345,
        };
        assert!(
            book_verified_direct_fee(&state, &proof, "intent-a", 1_000_000_000)
                .await
                .is_new()
        );
        assert_eq!(
            book_verified_direct_fee(&state, &proof, "intent-b", 1_000_000_000).await,
            Applied::Duplicate
        );
        let mut conflicting = proof.clone();
        conflicting.lamports = 22_000;
        assert!(matches!(
            book_verified_direct_fee(&state, &conflicting, "intent-c", 1_000_000_000).await,
            Applied::Rejected(_)
        ));

        let events = state.ledger().events().await;
        assert_eq!(events.len(), 1, "one transaction is one fee fact");
        let event = &events[0].event;
        assert_eq!(event.kind, EventKind::Fee);
        assert_eq!(event.module, BotModule::Copy);
        assert_eq!(event.venue, Venue::PumpFun);
        assert_eq!(event.mode, ExecutionMode::Live);
        assert_eq!(event.fee, bot_core::maths::lamports_to_sol(12_345));
        assert_eq!(event.quote_amount, 0.0);
        assert_eq!(
            event.counterparty_wallet.as_deref(),
            Some(vault.to_string().as_str())
        );
        let entry = state
            .ledger()
            .entry(&events[0].event_id)
            .await
            .expect("balanced fee entry");
        assert!(entry.is_balanced());
        assert!((entry.net(Account::Cash) + event.fee).abs() < 1e-12);
        assert!((entry.net(Account::Fees) - event.fee).abs() < 1e-12);
    }

    // ---- Part A §B: realized revenue around the verified direct leg ----

    use bot_core::billing::revenue::{RevenuePoster, RevenueRefusal, RevenueSink};
    use bot_core::config::PlatformRevenueConfig;
    use bot_core::tenant::OrganizationId;
    use bot_core::trading_repository::fee_policy_snapshot::IntentFeePolicy;
    use bot_core::trading_repository::platform_revenue::{RealizedRevenue, RevenuePostOutcome};
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// In-memory stand-in for the 0077/0081 stores: same identities, same
    /// idempotency, no PostgreSQL. The refusal paths must behave identically.
    #[derive(Default)]
    struct MemSink {
        frozen: Mutex<HashMap<String, IntentFeePolicy>>,
        posted: Mutex<Vec<RealizedRevenue>>,
    }

    #[async_trait::async_trait]
    impl RevenueSink for MemSink {
        async fn frozen_policy(
            &self,
            _org: OrganizationId,
            intent_id: &str,
        ) -> Result<Option<IntentFeePolicy>, String> {
            Ok(self.frozen.lock().await.get(intent_id).cloned())
        }
        async fn post(&self, row: &RealizedRevenue) -> Result<RevenuePostOutcome, RevenueRefusal> {
            let mut posted = self.posted.lock().await;
            if let Some(existing) = posted.iter().find(|r| {
                r.organization_id == row.organization_id
                    && r.intent_id == row.intent_id
                    && r.surface == row.surface
            }) {
                return if existing.fee_micros == row.fee_micros
                    && existing.reference_id == row.reference_id
                {
                    Ok(RevenuePostOutcome::IdenticalReplay)
                } else {
                    Err(RevenueRefusal::Conflict)
                };
            }
            posted.push(row.clone());
            Ok(RevenuePostOutcome::Inserted)
        }
        async fn deployment_organization(&self) -> Result<Option<OrganizationId>, String> {
            // One fixed deployment org, like `db/deployment_org.rs` resolves.
            Ok(Some(
                OrganizationId::parse("00000000-0000-0000-0000-0000000000d1")
                    .expect("static deployment org uuid"),
            ))
        }
        async fn freeze(&self, snapshot: &IntentFeePolicy) -> Result<(), RevenueRefusal> {
            let mut frozen = self.frozen.lock().await;
            match frozen.get(&snapshot.intent_id) {
                Some(existing) if existing != snapshot => Err(RevenueRefusal::Conflict),
                Some(_) => Ok(()),
                None => {
                    frozen.insert(snapshot.intent_id.clone(), snapshot.clone());
                    Ok(())
                }
            }
        }
    }

    fn revenue_cfg(enabled: bool) -> PlatformRevenueConfig {
        PlatformRevenueConfig {
            enabled,
            ..PlatformRevenueConfig::default()
        }
    }

    fn fee_cfg(bps: u64) -> PlatformFeeConfig {
        PlatformFeeConfig {
            vault: Pubkey::new_unique().to_string(),
            bps,
            min_fee_lamports: 1_000,
            ..PlatformFeeConfig::default()
        }
    }

    fn attach_poster(state: &AppState, sink: Arc<MemSink>, enabled: bool) {
        let poster = RevenuePoster::new(
            &revenue_cfg(enabled),
            Some(sink as Arc<dyn RevenueSink>),
            state.events.clone(),
        );
        state.attach_revenue(Arc::new(poster));
    }

    fn proof(lamports: u64) -> ConfirmedDirectFee {
        let payer = Keypair::new();
        ConfirmedDirectFee {
            signature: payer.sign_message(b"revenue seam proof"),
            slot: 9,
            payer: payer.pubkey(),
            vault: Pubkey::new_unique(),
            lamports,
        }
    }

    /// Collect the revenue/freeze audit outcomes published so far.
    fn drain_audits(
        events: &mut tokio::sync::broadcast::Receiver<Arc<AppEvent>>,
        action: &str,
    ) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let AppEvent::Audit {
                action: a, outcome, ..
            } = event.as_ref()
            {
                if a == action {
                    out.push(outcome.clone());
                }
            }
        }
        out
    }

    // 1 SOL notional = 1_000_000 micros; 50 bps → 5_000 micros = 5_000_000 lamports.
    const NOTIONAL: u64 = 1_000_000_000;
    const FEE_LAMPORTS: u64 = 5_000_000;

    #[tokio::test]
    async fn freeze_then_verified_leg_posts_realized_revenue_once() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), true);
        let mut events = state.events.subscribe();
        let cfg = fee_cfg(50);

        freeze_direct_fee_policy(&state, &cfg, "intent-r1", ExecutionMode::Live).await;
        assert_eq!(
            drain_audits(&mut events, "copy.platform_fee.policy_freeze"),
            vec!["frozen".to_string()]
        );

        let verified = proof(FEE_LAMPORTS);
        assert!(
            book_verified_direct_fee(&state, &verified, "intent-r1", NOTIONAL)
                .await
                .is_new()
        );
        assert_eq!(
            drain_audits(&mut events, "copy.platform_revenue"),
            vec!["posted".to_string()]
        );
        let posted = sink.posted.lock().await;
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].fee_micros, 5_000);
        assert_eq!(posted[0].notional_micros, 1_000_000);
        assert_eq!(posted[0].fee_bps, 50);
        assert_eq!(posted[0].mode, ExecutionMode::Live);
        assert_eq!(posted[0].reference_id, verified.signature.to_string());

        // The same confirmed fact replayed is a ledger duplicate and must
        // not produce a second revenue audit at all.
        assert_eq!(
            book_verified_direct_fee(&state, &verified, "intent-r1", NOTIONAL).await,
            Applied::Duplicate
        );
        assert!(drain_audits(&mut events, "copy.platform_revenue").is_empty());
        assert_eq!(posted.len(), 1);
    }

    #[tokio::test]
    async fn without_a_frozen_policy_revenue_is_refused_not_invented() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), true);
        let mut events = state.events.subscribe();
        // Tenant expense still books: the chain fact is real. Revenue does not.
        assert!(
            book_verified_direct_fee(&state, &proof(FEE_LAMPORTS), "intent-r2", NOTIONAL)
                .await
                .is_new()
        );
        assert_eq!(
            drain_audits(&mut events, "copy.platform_revenue"),
            vec!["refused:policy_not_frozen".to_string()]
        );
        assert!(sink.posted.lock().await.is_empty());
    }

    #[tokio::test]
    async fn a_fee_that_disagrees_with_the_frozen_policy_is_refused() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), true);
        let mut events = state.events.subscribe();
        freeze_direct_fee_policy(&state, &fee_cfg(50), "intent-r3", ExecutionMode::Live).await;
        let _ = drain_audits(&mut events, "copy.platform_fee.policy_freeze");
        // 6_000 micros proven vs 5_000 expected: far beyond the 1-micro
        // unit-granularity slack of the lamports→micros conversion.
        assert!(
            book_verified_direct_fee(&state, &proof(6_000_000), "intent-r3", NOTIONAL)
                .await
                .is_new()
        );
        assert_eq!(
            drain_audits(&mut events, "copy.platform_revenue"),
            vec!["refused:fee_mismatch".to_string()]
        );
        assert!(sink.posted.lock().await.is_empty());
    }

    #[tokio::test]
    async fn conversion_slack_posts_the_proven_amount_not_the_expected_one() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), true);
        freeze_direct_fee_policy(&state, &fee_cfg(50), "intent-r4", ExecutionMode::Live).await;
        // 4_999_999 lamports truncates to 4_999 micros: 1 micro below the
        // policy's 5_000, inside the declared conversion slack. The PROVEN
        // amount is what posts — never the rounded-up expectation.
        assert!(
            book_verified_direct_fee(&state, &proof(4_999_999), "intent-r4", NOTIONAL)
                .await
                .is_new()
        );
        let posted = sink.posted.lock().await;
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].fee_micros, 4_999);
    }

    #[tokio::test]
    async fn a_disabled_poster_is_an_explicit_audited_skip() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), false);
        let mut events = state.events.subscribe();
        freeze_direct_fee_policy(&state, &fee_cfg(50), "intent-r5", ExecutionMode::Live).await;
        assert!(drain_audits(&mut events, "copy.platform_fee.policy_freeze").is_empty());
        assert!(
            book_verified_direct_fee(&state, &proof(FEE_LAMPORTS), "intent-r5", NOTIONAL)
                .await
                .is_new()
        );
        assert_eq!(
            drain_audits(&mut events, "copy.platform_revenue"),
            vec!["skipped:disabled".to_string()]
        );
        assert!(sink.posted.lock().await.is_empty());
    }

    #[tokio::test]
    async fn no_poster_attached_is_still_audited() {
        let state = AppState::new(AppConfig::from_defaults());
        let mut events = state.events.subscribe();
        assert!(
            book_verified_direct_fee(&state, &proof(FEE_LAMPORTS), "intent-r6", NOTIONAL)
                .await
                .is_new()
        );
        assert_eq!(
            drain_audits(&mut events, "copy.platform_revenue"),
            vec!["skipped:no_poster".to_string()]
        );
    }

    #[tokio::test]
    async fn a_bps_beyond_the_policy_bound_is_refused_loudly() {
        let state = AppState::new(AppConfig::from_defaults());
        let sink = Arc::new(MemSink::default());
        attach_poster(&state, sink.clone(), true);
        let mut events = state.events.subscribe();
        let cfg = fee_cfg(70_000); // > u16::MAX: cannot be a 0..500 bps policy
        freeze_direct_fee_policy(&state, &cfg, "intent-r7", ExecutionMode::Live).await;
        let audits = drain_audits(&mut events, "copy.platform_fee.policy_freeze");
        assert_eq!(audits.len(), 1);
        assert!(audits[0].contains("refused"), "{audits:?}");
        assert!(audits[0].contains("bps_out_of_range"), "{audits:?}");
        assert!(sink.frozen.lock().await.is_empty());
    }

    #[test]
    fn lamports_to_micros_truncates_and_never_overstates() {
        assert_eq!(lamports_to_micros(0), 0);
        assert_eq!(lamports_to_micros(999), 0);
        assert_eq!(lamports_to_micros(1_000), 1);
        assert_eq!(lamports_to_micros(12_999), 12);
        // u64::MAX lamports is ~1.8e16 micros — still inside i64, so the
        // conversion stays exact at the micro granularity even at the top
        // of the range (the i64::MAX fallback is pure defence).
        assert_eq!(lamports_to_micros(u64::MAX), 18_446_744_073_709_551);
    }
}

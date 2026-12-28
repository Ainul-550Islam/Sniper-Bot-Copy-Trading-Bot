//! Operational runner for the abandoned module-control claim sweep (#61).
//!
//! Invoked from the cluster-singleton `Recovery` leased worker next to
//! `run_maintenance`. It never deletes an in-flight claim: doing so could let
//! a client retry execute an already-applied kill-switch or module override a
//! second time. Instead it alerts on every abandoned claim and safely prunes
//! only completed claims past retention, on the privileged `bot_system`
//! connection. Every failure is metered and logged; a failed inspection is
//! never reported as a clean sweep.

use std::sync::Arc;

use bot_core::db::Database;
use bot_core::obs::metrics::global;
use tracing::{debug, error};

use crate::ops::control_claim_sweep::{
    abandoned_before_ms, completed_before_ms, COMPLETED_RETENTION_MS, IN_FLIGHT_TTL_MS,
    MAX_ORGS_PER_SWEEP,
};

// Literals mirrored here so the startup source guard in
// `control_claim_sweep.rs` pins the exact metric and alert names in the
// production runner rather than accepting an imported symbol name.
const ABANDONED_METRIC: &str = "bot_abandoned_control_claims_total";
const PRUNED_METRIC: &str = "bot_pruned_completed_control_claims_total";
const SWEEP_ERROR_METRIC: &str = "bot_control_claim_sweep_errors_total";
const ALERT_MESSAGE: &str =
    "abandoned module-control claim in flight — operator verification required";

/// Inspect and safely maintain `tenant_module_control_idempotency` once.
pub async fn run_control_claim_sweep(db: &Arc<Database>) {
    let store =
        crate::trading_data_plane::module_control_store::ModuleControlStore::new(Some(db.clone()));
    let now_ms = chrono::Utc::now().timestamp_millis();

    let (Some(abandoned_before_ms), Some(completed_before_ms)) = (
        abandoned_before_ms(now_ms, IN_FLIGHT_TTL_MS),
        completed_before_ms(now_ms, COMPLETED_RETENTION_MS),
    ) else {
        error!(
            now_ms,
            "control claim sweep clock/bounds invalid — sweep skipped"
        );
        global()
            .counter(
                SWEEP_ERROR_METRIC,
                "Control-claim sweep failures (fail closed, no deletion attempted).",
                &[],
            )
            .inc();
        return;
    };
    let (Some(abandoned_before), Some(completed_before)) = (
        chrono::DateTime::from_timestamp_millis(abandoned_before_ms),
        chrono::DateTime::from_timestamp_millis(completed_before_ms),
    ) else {
        error!(
            now_ms,
            "control claim sweep timestamp out of range — sweep skipped"
        );
        global()
            .counter(
                SWEEP_ERROR_METRIC,
                "Control-claim sweep failures (fail closed, no deletion attempted).",
                &[],
            )
            .inc();
        return;
    };

    let orgs = match store.list_claim_organizations(MAX_ORGS_PER_SWEEP).await {
        Ok(orgs) => orgs,
        Err(e) => {
            error!(
                error = %e,
                "control claim organization enumeration failed — no claims inspected or pruned"
            );
            global()
                .counter(
                    SWEEP_ERROR_METRIC,
                    "Control-claim sweep failures (fail closed, no deletion attempted).",
                    &[],
                )
                .inc();
            return;
        }
    };
    if orgs.is_empty() {
        return;
    }
    debug!(organizations = orgs.len(), "control claim sweep started");

    for org in orgs {
        // 1. Alert on abandoned in-flight claims; NEVER delete them.
        match store
            .list_abandoned_control_tokens(org, abandoned_before)
            .await
        {
            Ok(claims) => {
                let count = claims.len() as u64;
                for claim in &claims {
                    error!(
                        organization_id = %org,
                        module = %claim.module,
                        created_at = %claim.created_at,
                        "{ALERT_MESSAGE}"
                    );
                }
                if count > 0 {
                    global()
                        .counter(
                            ABANDONED_METRIC,
                            "Abandoned in-flight module-control idempotency claims requiring operator verification.",
                            &[],
                        )
                        .inc_by(count);
                }
            }
            Err(e) => {
                error!(
                    organization_id = %org,
                    error = %e,
                    "abandoned control claim inspection failed"
                );
                global()
                    .counter(
                        SWEEP_ERROR_METRIC,
                        "Control-claim sweep failures (fail closed, no deletion attempted).",
                        &[],
                    )
                    .inc();
            }
        }

        // 2. Prune only completed claims past retention (outcome IS NOT NULL).
        match store
            .prune_completed_control_tokens(org, completed_before)
            .await
        {
            Ok(0) => {}
            Ok(pruned) => {
                global()
                    .counter(
                        PRUNED_METRIC,
                        "Completed module-control idempotency claims safely pruned past retention.",
                        &[],
                    )
                    .inc_by(pruned);
                debug!(organization_id = %org, pruned, "completed control claims pruned");
            }
            Err(e) => {
                error!(
                    organization_id = %org,
                    error = %e,
                    "completed control claim prune failed"
                );
                global()
                    .counter(
                        SWEEP_ERROR_METRIC,
                        "Control-claim sweep failures (fail closed, no deletion attempted).",
                        &[],
                    )
                    .inc();
            }
        }
    }
}

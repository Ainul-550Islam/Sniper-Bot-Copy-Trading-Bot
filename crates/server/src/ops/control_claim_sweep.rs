//! Source-enforced contract for the abandoned module-control claim sweep
//! (`docs/KNOWN-LIMITATIONS.md` #61).
//!
//! `ops/control_claim_reaper.rs` defines the *decision table* and exact SQL
//! statements, and `trading_data_plane/module_control_store.rs` exposes the
//! durable store methods — but those methods are worthless if nothing in the
//! running server ever calls them. This guard pins the operational sweep:
//!
//! * enumerate only organizations that actually have claim rows, under the
//!   privileged `bot_system` `system_pool` and bounded per sweep;
//! * report every in-flight claim past TTL as an operator alert and a metric,
//!   **never** deleting it (deleting an abandoned in-flight claim can let a
//!   retry execute a money-safety control action a second time);
//! * prune only completed claims (`outcome IS NOT NULL`) past retention;
//! * fail closed on any store error, metering the failure instead of
//!   reporting a clean sweep.
//!
//! Std-only so the contract compiles and runs standalone.

use std::fmt;

use super::control_claim_reaper::{
    classify_claim, ClaimRecord, ReaperAction, SQL_LIST_ABANDONED, SQL_LIST_ORGANIZATIONS,
    SQL_PRUNE_COMPLETED,
};

/// In-flight claims older than 5 minutes are abandoned and need an operator.
pub const IN_FLIGHT_TTL_MS: i64 = 300_000;
/// Completed claims older than 24 hours are past idempotency retention.
pub const COMPLETED_RETENTION_MS: i64 = 86_400_000;
/// Cap organizations inspected in one sweep to bound database work.
pub const MAX_ORGS_PER_SWEEP: i64 = 500;

/// Counter incremented by the number of abandoned in-flight claims found.
pub const ABANDONED_METRIC: &str = "bot_abandoned_control_claims_total";
/// Counter incremented by the number of completed claims safely pruned.
pub const PRUNED_METRIC: &str = "bot_pruned_completed_control_claims_total";
/// Counter incremented when inspection, alerting or pruning fails.
pub const SWEEP_ERROR_METRIC: &str = "bot_control_claim_sweep_errors_total";
/// Log message an operator can alert on; no token or fingerprint is logged.
pub const ALERT_MESSAGE: &str =
    "abandoned module-control claim in flight — operator verification required";

/// Inclusive upper timestamp bound for abandoned in-flight claims.
pub fn abandoned_before_ms(now_ms: i64, in_flight_ttl_ms: i64) -> Option<i64> {
    if now_ms <= 0 || in_flight_ttl_ms <= 0 {
        return None;
    }
    now_ms.checked_sub(in_flight_ttl_ms)
}

/// Exclusive upper timestamp bound for completed claims eligible for pruning.
pub fn completed_before_ms(now_ms: i64, completed_retention_ms: i64) -> Option<i64> {
    if now_ms <= 0 || completed_retention_ms <= 0 {
        return None;
    }
    now_ms.checked_sub(completed_retention_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepViolation {
    /// A required source contract needle is missing.
    MissingContract(&'static str),
    /// The sweep can delete a claim whose outcome was never recorded.
    InFlightDeletionRisk,
}

impl fmt::Display for SweepViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "control claim sweep contract missing: {needle}")
            }
            Self::InFlightDeletionRisk => f.write_str(
                "control claim sweep must never delete an in-flight (outcome IS NULL) claim",
            ),
        }
    }
}

impl std::error::Error for SweepViolation {}

/// Pin the entire #61 chain: reaper SQL/decision table, durable store methods,
/// the operational runner and its startup wiring in `main.rs`.
pub fn verify_control_claim_sweep_source(
    runner_src: &str,
    store_src: &str,
    reaper_src: &str,
    main_src: &str,
) -> Result<(), SweepViolation> {
    let needle = |src: &str, expected: &'static str| -> Result<(), SweepViolation> {
        if src.contains(expected) {
            Ok(())
        } else {
            Err(SweepViolation::MissingContract(expected))
        }
    };

    for expected in [
        "list_claim_organizations(",
        "list_abandoned_control_tokens(",
        "prune_completed_control_tokens(",
        ABANDONED_METRIC,
        PRUNED_METRIC,
        SWEEP_ERROR_METRIC,
        ALERT_MESSAGE,
        "run_control_claim_sweep",
        "MAX_ORGS_PER_SWEEP",
    ] {
        needle(runner_src, expected)?;
    }
    for expected in [
        "pub async fn prune_completed_control_tokens(",
        "pub async fn list_abandoned_control_tokens(",
        "pub async fn list_claim_organizations(",
        "db.system_pool()",
        "SQL_PRUNE_COMPLETED",
        "SQL_LIST_ABANDONED",
        "SQL_LIST_ORGANIZATIONS",
    ] {
        needle(store_src, expected)?;
    }
    for expected in [
        "ReaperAction::QuarantineAbandoned",
        "ReaperAction::PruneCompleted",
        SQL_PRUNE_COMPLETED,
        SQL_LIST_ABANDONED,
        SQL_LIST_ORGANIZATIONS,
        "outcome IS NOT NULL",
    ] {
        needle(reaper_src, expected)?;
    }
    for expected in [
        "verify_control_claim_sweep_source(",
        "run_control_claim_sweep(",
        "control_claim_sweep_runner",
    ] {
        needle(main_src, expected)?;
    }

    // The runner must never reach for a delete statement or the in-flight
    // release path: it only alerts and prunes completed rows through the store.
    if runner_src.contains("DELETE FROM")
        || runner_src.contains("release_control_token")
        || runner_src.contains("outcome IS NULL")
    {
        return Err(SweepViolation::InFlightDeletionRisk);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000_000;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ops/").to_string() + rel)
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
    }

    fn claim() -> ClaimRecord {
        ClaimRecord {
            module: "sniper".into(),
            token: "tok-1".into(),
            request_fingerprint: "fp-1".into(),
            created_at_ms: NOW - 1_000,
            completed_at_ms: None,
            outcome_present: false,
        }
    }

    #[test]
    fn production_sweep_chain_is_wired_and_honest() {
        let runner = read("control_claim_sweep_runner.rs");
        let store = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_data_plane/module_control_store.rs"
        ))
        .expect("store readable");
        let reaper = read("control_claim_reaper.rs");
        let main = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
            .expect("main readable");
        assert_eq!(
            verify_control_claim_sweep_source(&runner, &store, &reaper, &main),
            Ok(())
        );
    }

    #[test]
    fn bounds_are_positive_and_ordered() {
        let abandoned = abandoned_before_ms(NOW, IN_FLIGHT_TTL_MS).unwrap();
        let completed = completed_before_ms(NOW, COMPLETED_RETENTION_MS).unwrap();
        assert!(abandoned < NOW);
        assert!(completed < abandoned);
        assert_eq!(NOW - abandoned, IN_FLIGHT_TTL_MS);
        assert_eq!(NOW - completed, COMPLETED_RETENTION_MS);
        assert_eq!(abandoned_before_ms(NOW, 0), None);
        assert_eq!(completed_before_ms(0, COMPLETED_RETENTION_MS), None);
    }

    #[test]
    fn overflowing_clock_fails_closed() {
        assert_eq!(abandoned_before_ms(i64::MIN + 5, IN_FLIGHT_TTL_MS), None);
        assert_eq!(
            completed_before_ms(i64::MIN + 5, COMPLETED_RETENTION_MS),
            None
        );
    }

    #[test]
    fn abandoned_claim_is_never_a_prune() {
        let mut c = claim();
        c.created_at_ms = abandoned_before_ms(NOW, IN_FLIGHT_TTL_MS).unwrap() - 1;
        let d = classify_claim(&c, NOW, IN_FLIGHT_TTL_MS, COMPLETED_RETENTION_MS);
        assert_eq!(d.action, ReaperAction::QuarantineAbandoned);
        assert_ne!(d.action, ReaperAction::PruneCompleted);
    }

    #[test]
    fn completed_claim_past_retention_is_pruned() {
        let mut c = claim();
        c.created_at_ms = completed_before_ms(NOW, COMPLETED_RETENTION_MS).unwrap() - 10_000;
        c.completed_at_ms = Some(completed_before_ms(NOW, COMPLETED_RETENTION_MS).unwrap() - 1);
        c.outcome_present = true;
        assert_eq!(
            classify_claim(&c, NOW, IN_FLIGHT_TTL_MS, COMPLETED_RETENTION_MS).action,
            ReaperAction::PruneCompleted
        );
    }

    #[test]
    fn inconsistent_rows_are_refused_not_pruned() {
        let mut c = claim();
        c.completed_at_ms = Some(NOW - 1_000); // outcome missing
        assert_eq!(
            classify_claim(&c, NOW, IN_FLIGHT_TTL_MS, COMPLETED_RETENTION_MS).action,
            ReaperAction::RefuseInconsistent
        );
        c.outcome_present = true;
        c.completed_at_ms = Some(NOW + 1); // future completion
        assert_eq!(
            classify_claim(&c, NOW, IN_FLIGHT_TTL_MS, COMPLETED_RETENTION_MS).action,
            ReaperAction::RefuseInconsistent
        );
    }

    #[test]
    fn runner_that_releases_in_flight_claims_is_refused() {
        let mut runner = read("control_claim_sweep_runner.rs");
        runner.push_str("\nrelease_control_token(org, module, token).await;\n");
        let store = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_data_plane/module_control_store.rs"
        ))
        .unwrap();
        let reaper = read("control_claim_reaper.rs");
        let main =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
        assert_eq!(
            verify_control_claim_sweep_source(&runner, &store, &reaper, &main),
            Err(SweepViolation::InFlightDeletionRisk)
        );
    }

    #[test]
    fn missing_store_system_pool_is_refused() {
        let runner = read("control_claim_sweep_runner.rs");
        let store = "pub async fn prune_completed_control_tokens() {}";
        let reaper = read("control_claim_reaper.rs");
        let main =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
        assert!(matches!(
            verify_control_claim_sweep_source(&runner, store, &reaper, &main),
            Err(SweepViolation::MissingContract(_))
        ));
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(SweepViolation::InFlightDeletionRisk
            .to_string()
            .contains("outcome IS NULL"));
        assert!(SweepViolation::MissingContract("x")
            .to_string()
            .contains("control claim sweep"));
    }
}

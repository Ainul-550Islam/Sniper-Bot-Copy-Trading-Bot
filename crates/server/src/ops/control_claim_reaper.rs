//! Safe classification and pruning of module-control idempotency claims.
//!
//! Addresses `docs/KNOWN-LIMITATIONS.md` #61 ("An abandoned idempotency claim
//! stays in flight") WITHOUT introducing a duplicate-execution bug.
//!
//! Background (migration `0090_module_control_idempotency.sql`):
//!
//! * A claim row `(organization_id, module, token)` is inserted BEFORE the
//!   control write; `outcome IS NULL` means IN FLIGHT (or the process died
//!   before recording the result).
//! * If an abandoned in-flight row is deleted on a timer, a client retrying
//!   the same token gets `Fresh` and may execute a money-safety control action
//!   a SECOND time while the first one actually landed. Auto-deleting such a
//!   row is therefore forbidden here.
//! * Completed rows (`outcome IS NOT NULL AND completed_at IS NOT NULL`) carry
//!   no such risk: deleting them only means a very old retry stops replaying
//!   the old result, which migration 0090 already documents as the retention
//!   contract.
//!
//! Policy:
//!
//! 1. `PruneCompleted` — delete only rows whose outcome was recorded AND whose
//!    completion is older than `completed_retention_ms`.
//! 2. `QuarantineAbandoned` — report in-flight rows older than
//!    `in_flight_ttl_ms` for operator alerting, NEVER auto-delete them.
//! 3. `RefuseInconsistent` — any row violating the 0090 CHECK constraint
//!    `((outcome IS NULL) = (completed_at IS NULL))`, impossible timestamps, or
//!    clock skew is refused (no delete, no quarantine).
//! 4. `operator_resolution_is_valid` validates an operator's explicit,
//!    verified resolution before any manual deletion of an abandoned row; it
//!    never performs a deletion itself.
//!
//! This module uses only `std`, so its decision table is compiled and tested
//! standalone with real assertions. The SQL statements below are the exact
//! bounded operations for `tenant_module_control_idempotency` under RLS.

/// The exact `control_result` outcome is intentionally NOT held here; only
/// its presence matters to the retention decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRecord {
    pub module: String,
    pub token: String,
    pub request_fingerprint: String,
    /// `created_at` in Unix milliseconds.
    pub created_at_ms: i64,
    /// `completed_at` in Unix milliseconds, or `None` while in flight.
    pub completed_at_ms: Option<i64>,
    /// Mirrors `(outcome IS NOT NULL)` from migration 0090.
    pub outcome_present: bool,
}

/// One claim's identity, safe for operator logs (no fingerprint or outcome).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClaimKey {
    pub module: String,
    pub token: String,
}

impl ClaimRecord {
    pub fn key(&self) -> ClaimKey {
        ClaimKey {
            module: self.module.clone(),
            token: self.token.clone(),
        }
    }
}

/// What the reaper is allowed to do with one claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReaperAction {
    /// Too fresh to touch.
    KeepFresh,
    /// Safe to delete: completed and past retention.
    PruneCompleted,
    /// In flight past TTL: alert operator, DO NOT delete automatically.
    QuarantineAbandoned,
    /// Violates schema/honesty invariants: refusal is fail-closed.
    RefuseInconsistent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimDecision {
    pub action: ReaperAction,
    pub reason: &'static str,
}

/// Deterministic plan for one sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapPlan {
    /// Claims safe to delete (`outcome IS NOT NULL`).
    pub prune: Vec<ClaimKey>,
    /// Abandoned in-flight claims requiring operator verification.
    pub quarantine: Vec<ClaimKey>,
    /// Rows violating invariants; surfaced as an integrity alarm.
    pub inconsistent: Vec<ClaimKey>,
    /// Number of claims still within their window.
    pub kept: usize,
}

/// Classify one claim. `now_ms`, `created_at_ms`, `completed_at_ms` are Unix ms.
pub fn classify_claim(
    c: &ClaimRecord,
    now_ms: i64,
    in_flight_ttl_ms: i64,
    completed_retention_ms: i64,
) -> ClaimDecision {
    let decide = |action, reason| ClaimDecision { action, reason };

    if c.module.trim().is_empty()
        || c.token.trim().is_empty()
        || c.request_fingerprint.trim().is_empty()
        || c.created_at_ms <= 0
        || now_ms < c.created_at_ms
        || in_flight_ttl_ms <= 0
        || completed_retention_ms <= 0
    {
        return decide(ReaperAction::RefuseInconsistent, "invalid claim or bounds");
    }

    match c.completed_at_ms {
        Some(completed) => {
            // 0090 CHECK: (outcome IS NULL) = (completed_at IS NULL).
            if !c.outcome_present
                || completed < c.created_at_ms
                || completed <= 0
                || completed > now_ms
            {
                return decide(
                    ReaperAction::RefuseInconsistent,
                    "completed row violates 0090 invariant",
                );
            }
            if now_ms.saturating_sub(completed) > completed_retention_ms {
                decide(ReaperAction::PruneCompleted, "completed past retention")
            } else {
                decide(ReaperAction::KeepFresh, "completed within retention")
            }
        }
        None => {
            if c.outcome_present {
                return decide(
                    ReaperAction::RefuseInconsistent,
                    "outcome without completed_at",
                );
            }
            if now_ms.saturating_sub(c.created_at_ms) > in_flight_ttl_ms {
                // Deliberately NOT Prune: a retry could double-execute.
                decide(
                    ReaperAction::QuarantineAbandoned,
                    "in flight past TTL; operator verification required",
                )
            } else {
                decide(ReaperAction::KeepFresh, "in flight within TTL")
            }
        }
    }
}

/// Build a deterministic, deduplicated plan for a batch of claims.
pub fn reap_plan(
    claims: &[ClaimRecord],
    now_ms: i64,
    in_flight_ttl_ms: i64,
    completed_retention_ms: i64,
) -> ReapPlan {
    let mut plan = ReapPlan::default();
    for c in claims {
        match classify_claim(c, now_ms, in_flight_ttl_ms, completed_retention_ms).action {
            ReaperAction::KeepFresh => plan.kept += 1,
            ReaperAction::PruneCompleted => plan.prune.push(c.key()),
            ReaperAction::QuarantineAbandoned => plan.quarantine.push(c.key()),
            ReaperAction::RefuseInconsistent => plan.inconsistent.push(c.key()),
        }
    }
    plan.prune.sort();
    plan.prune.dedup();
    plan.quarantine.sort();
    plan.quarantine.dedup();
    plan.inconsistent.sort();
    plan.inconsistent.dedup();
    plan
}

/// Explicit operator resolution of ONE abandoned in-flight claim.
///
/// This is a *validation* of the evidence an operator supplies before they
/// manually delete a row; it never authorizes an automatic delete. `verified_state`
/// must state whether the authoritative control row showed the action applied
/// or not, and `verified_at_ms` must be after the claim was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorResolution {
    pub organization_id: String,
    pub module: String,
    pub token: String,
    pub operator: String,
    pub reason: String,
    /// `"applied"` or `"not_applied"` — a human-verified authoritative state.
    pub verified_state: &'static str,
    /// Unix ms of the authoritative read.
    pub verified_at_ms: i64,
    /// Claim creation time in Unix ms.
    pub claim_created_at_ms: i64,
}

/// Returns `Ok(())` only when the resolution carries non-empty accountability
/// and a verification timestamp at or after the claim's creation.
pub fn operator_resolution_is_valid(r: &OperatorResolution) -> Result<(), &'static str> {
    if r.organization_id.trim().is_empty() {
        return Err("organization_id is required");
    }
    if r.module.trim().is_empty() || r.token.trim().is_empty() {
        return Err("module and token are required");
    }
    if r.operator.trim().is_empty() || r.reason.trim().is_empty() {
        return Err("operator and reason are required for audit accountability");
    }
    if !matches!(r.verified_state, "applied" | "not_applied") {
        return Err("verified_state must be applied or not_applied");
    }
    if r.claim_created_at_ms <= 0 || r.verified_at_ms < r.claim_created_at_ms {
        return Err("verified_at_ms must be at or after claim creation");
    }
    Ok(())
}

/// Delete ONLY claims with a recorded outcome past retention.
/// Must run on the `bot_system` system pool: migration 0090 grants `bot_app`
/// only SELECT/INSERT/UPDATE, so a tenant-bound role cannot delete claims.
pub const SQL_PRUNE_COMPLETED: &str = "\
DELETE FROM tenant_module_control_idempotency
 WHERE organization_id = $1
   AND outcome IS NOT NULL
   AND completed_at IS NOT NULL
   AND completed_at < $2
RETURNING module, token";

/// List abandoned in-flight claims for operator alerting. Never deletes.
pub const SQL_LIST_ABANDONED: &str = "\
SELECT module, token, request_fingerprint, created_at
  FROM tenant_module_control_idempotency
 WHERE organization_id = $1
   AND outcome IS NULL
   AND completed_at IS NULL
   AND created_at < $2
 ORDER BY created_at ASC";

/// Enumerate organizations that actually have claim rows, bounded per sweep.
/// Read on the privileged `system_pool` with no tenant GUC so a replica does
/// not silently conclude there are no claims in other tenants.
pub const SQL_LIST_ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id
  FROM tenant_module_control_idempotency
 ORDER BY organization_id ASC
 LIMIT $1";

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: i64 = 300_000; // 5 minutes
    const RETENTION: i64 = 86_400_000; // 1 day
    const NOW: i64 = 1_000_000_000_000;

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
    fn fresh_in_flight_claim_is_kept() {
        let d = classify_claim(&claim(), NOW, TTL, RETENTION);
        assert_eq!(d.action, ReaperAction::KeepFresh);
    }

    #[test]
    fn abandoned_in_flight_is_quarantined_never_deleted() {
        let mut c = claim();
        c.created_at_ms = NOW - TTL - 1;
        let d = classify_claim(&c, NOW, TTL, RETENTION);
        assert_eq!(d.action, ReaperAction::QuarantineAbandoned);
        assert!(d.reason.contains("operator verification"));
    }

    #[test]
    fn completed_claim_within_retention_is_kept() {
        let mut c = claim();
        c.completed_at_ms = Some(NOW - 1_000);
        c.outcome_present = true;
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::KeepFresh
        );
    }

    #[test]
    fn completed_claim_past_retention_is_pruned() {
        let mut c = claim();
        c.created_at_ms = NOW - RETENTION - 5_000;
        c.completed_at_ms = Some(NOW - RETENTION - 1);
        c.outcome_present = true;
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::PruneCompleted
        );
    }

    #[test]
    fn check_constraint_violations_are_refused() {
        let mut c = claim();
        c.completed_at_ms = Some(NOW - 1_000); // outcome missing
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
        let mut c = claim();
        c.outcome_present = true; // completed_at missing
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
        let mut c = claim();
        c.completed_at_ms = Some(NOW + 1); // future completion
        c.outcome_present = true;
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
    }

    #[test]
    fn invalid_timestamps_and_zero_bounds_are_refused() {
        let mut c = claim();
        c.created_at_ms = 0;
        assert_eq!(
            classify_claim(&c, NOW, TTL, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
        let c = claim();
        assert_eq!(
            classify_claim(&c, NOW, 0, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
        assert_eq!(
            classify_claim(&c, c.created_at_ms - 1, TTL, RETENTION).action,
            ReaperAction::RefuseInconsistent
        );
    }

    #[test]
    fn plan_is_deterministic_and_never_puts_in_flight_in_prune() {
        let mut abandoned = claim();
        abandoned.created_at_ms = NOW - TTL - 1;
        abandoned.token = "tok-b".into();
        let mut completed = claim();
        completed.created_at_ms = NOW - RETENTION - 10_000;
        completed.completed_at_ms = Some(NOW - RETENTION - 1);
        completed.outcome_present = true;
        completed.token = "tok-a".into();
        let mut broken = claim();
        broken.outcome_present = true;
        broken.token = "tok-c".into();

        let plan = reap_plan(
            &[
                abandoned.clone(),
                completed.clone(),
                broken,
                completed.clone(),
            ],
            NOW,
            TTL,
            RETENTION,
        );
        assert_eq!(plan.prune, vec![completed.key()]);
        assert_eq!(plan.quarantine, vec![abandoned.key()]);
        assert_eq!(plan.inconsistent.len(), 1);
        assert_eq!(plan.kept, 0);
    }

    #[test]
    fn operator_resolution_requires_accountability_and_post_claim_verification() {
        let base = OperatorResolution {
            organization_id: "org-1".into(),
            module: "sniper".into(),
            token: "tok-1".into(),
            operator: "alice".into(),
            reason: "verified tenant_module_controls version 7".into(),
            verified_state: "not_applied",
            verified_at_ms: NOW,
            claim_created_at_ms: NOW - 1_000,
        };
        assert_eq!(operator_resolution_is_valid(&base), Ok(()));
        let mut r = base.clone();
        r.operator = "  ".into();
        assert!(operator_resolution_is_valid(&r).is_err());
        let mut r = base.clone();
        r.reason.clear();
        assert!(operator_resolution_is_valid(&r).is_err());
        let mut r = base.clone();
        r.verified_state = "clear";
        assert!(operator_resolution_is_valid(&r).is_err());
        let mut r = base.clone();
        r.verified_at_ms = NOW - 2_000;
        assert!(operator_resolution_is_valid(&r).is_err());
    }

    #[test]
    fn sql_only_deletes_completed_rows() {
        assert!(SQL_PRUNE_COMPLETED.contains("outcome IS NOT NULL"));
        assert!(SQL_PRUNE_COMPLETED.contains("completed_at IS NOT NULL"));
        assert!(SQL_PRUNE_COMPLETED.contains("completed_at < $2"));
        assert!(!SQL_PRUNE_COMPLETED.contains("DELETE FROM tenant_module_controls"));
        assert!(SQL_LIST_ABANDONED.starts_with("SELECT"));
        assert!(SQL_LIST_ABANDONED.contains("outcome IS NULL"));
        assert!(SQL_LIST_ORGANIZATIONS.starts_with("SELECT DISTINCT organization_id"));
        assert!(SQL_LIST_ORGANIZATIONS.contains("LIMIT $1"));
    }
}

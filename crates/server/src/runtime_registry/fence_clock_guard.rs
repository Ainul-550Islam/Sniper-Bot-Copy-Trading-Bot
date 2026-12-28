//! Fail-closed clock-skew guard for tenant runtime fencing
//! (`docs/KNOWN-LIMITATIONS.md` #36 — clock skew across hosts / fencing).
//!
//! `TenantRuntimeRecord::is_heartbeat_fresh` used to accept ANY future-dated
//! heartbeat because `now - heartbeat_at <= max_age` is true for negative
//! ages, and `is_lease_live` accepted ANY future lease expiry. A skewed or
//! corrupt row from one host could therefore pin a dead runtime as live
//! forever, fencing healthy replicas away from money-moving work. This guard
//! pins bounded future skew and lease horizon in the real production sources.

use std::fmt;

pub const FUTURE_SKEW_TOLERANCE_SECS: i64 = 5;
pub const MAX_LEASE_HORIZON_SECS: i64 = 600;
pub const DEFAULT_MAX_HEARTBEAT_AGE_SECS: i64 = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceClockViolation {
    FutureHeartbeatAccepted,
    UnboundedLeaseAccepted,
    MissingContract(&'static str),
    MissingStartupAssert,
}

impl fmt::Display for FenceClockViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FutureHeartbeatAccepted => {
                f.write_str("future-dated runtime heartbeat accepted beyond clock-skew tolerance")
            }
            Self::UnboundedLeaseAccepted => {
                f.write_str("far-future runtime lease accepted beyond bounded horizon")
            }
            Self::MissingContract(needle) => {
                write!(f, "fence clock contract missing: {needle}")
            }
            Self::MissingStartupAssert => {
                f.write_str("fence clock guard is not asserted at startup")
            }
        }
    }
}

impl std::error::Error for FenceClockViolation {}

/// Pure heartbeat liveness policy: `age_secs = now - heartbeat_at`.
/// Small NTP skew is tolerated; large positive future dating fails closed.
pub fn heartbeat_is_fresh(age_secs: i64, max_age_secs: i64) -> bool {
    (-FUTURE_SKEW_TOLERANCE_SECS..=max_age_secs).contains(&age_secs)
}

/// Pure hard-lease liveness policy: `remaining_secs = lease_expires_at - now`.
/// Must be positive and within the bounded lease horizon.
pub fn lease_is_live(remaining_secs: i64) -> bool {
    (1..=MAX_LEASE_HORIZON_SECS).contains(&remaining_secs)
}

pub fn verify_fence_clock_source(
    model_src: &str,
    lease_src: &str,
    main_src: &str,
) -> Result<(), FenceClockViolation> {
    for needle in [
        "pub const FUTURE_SKEW_TOLERANCE: chrono::Duration = chrono::Duration::seconds(5);",
        "pub const MAX_LEASE_HORIZON: chrono::Duration = chrono::Duration::seconds(600);",
        "age >= -FUTURE_SKEW_TOLERANCE && age <= max_age",
        "remaining > chrono::Duration::zero() && remaining <= MAX_LEASE_HORIZON",
    ] {
        if !model_src.contains(needle) {
            return Err(FenceClockViolation::MissingContract(needle));
        }
    }
    for needle in [
        "if !record.is_heartbeat_fresh(now, policy.stale_after) {",
        "if !record.is_lease_live(now) {",
        "LeaseVerdict::HeartbeatStale",
        "LeaseVerdict::LeaseExpired",
    ] {
        if !lease_src.contains(needle) {
            return Err(FenceClockViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_fence_clock_source(") {
        return Err(FenceClockViolation::MissingStartupAssert);
    }
    // Runtime invariants on the pure policy mirror.
    if heartbeat_is_fresh(-3600, DEFAULT_MAX_HEARTBEAT_AGE_SECS) || lease_is_live(365 * 24 * 3600) {
        return Err(FenceClockViolation::FutureHeartbeatAccepted);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn production() -> Result<(), FenceClockViolation> {
        verify_fence_clock_source(
            &root("runtime_registry/model.rs"),
            &root("runtime_registry/lease.rs"),
            &root("main.rs"),
        )
    }

    #[test]
    fn production_fence_clock_contract_passes() {
        assert_eq!(production(), Ok(()));
    }

    #[test]
    fn heartbeat_bounds_tolerate_small_skew_only() {
        let max = DEFAULT_MAX_HEARTBEAT_AGE_SECS;
        assert!(heartbeat_is_fresh(0, max));
        assert!(heartbeat_is_fresh(5, max));
        assert!(heartbeat_is_fresh(-3, max));
        assert!(!heartbeat_is_fresh(-6, max));
        assert!(!heartbeat_is_fresh(-3600, max));
        assert!(!heartbeat_is_fresh(max + 1, max));
    }

    #[test]
    fn lease_bounds_reject_far_future_and_expired() {
        assert!(lease_is_live(1));
        assert!(lease_is_live(600));
        assert!(!lease_is_live(0));
        assert!(!lease_is_live(-1));
        assert!(!lease_is_live(601));
        assert!(!lease_is_live(365 * 24 * 3600));
    }

    #[test]
    fn reverting_to_unbounded_heartbeat_fails_closed() {
        let bad = root("runtime_registry/model.rs").replace(
            "age >= -FUTURE_SKEW_TOLERANCE && age <= max_age",
            "age <= max_age",
        );
        assert_eq!(
            verify_fence_clock_source(&bad, &root("runtime_registry/lease.rs"), &root("main.rs")),
            Err(FenceClockViolation::MissingContract(
                "age >= -FUTURE_SKEW_TOLERANCE && age <= max_age"
            ))
        );
    }

    #[test]
    fn reverting_to_unbounded_lease_fails_closed() {
        let bad = root("runtime_registry/model.rs").replace(
            "remaining > chrono::Duration::zero() && remaining <= MAX_LEASE_HORIZON",
            "now < expires",
        );
        assert_eq!(
            verify_fence_clock_source(&bad, &root("runtime_registry/lease.rs"), &root("main.rs")),
            Err(FenceClockViolation::MissingContract(
                "remaining > chrono::Duration::zero() && remaining <= MAX_LEASE_HORIZON"
            ))
        );
    }

    #[test]
    fn dropping_the_startup_assert_fails_closed() {
        let bad_main = root("main.rs").replace("verify_fence_clock_source(", "");
        assert_eq!(
            verify_fence_clock_source(
                &root("runtime_registry/model.rs"),
                &root("runtime_registry/lease.rs"),
                &bad_main
            ),
            Err(FenceClockViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violations_have_actionable_display() {
        assert!(FenceClockViolation::FutureHeartbeatAccepted
            .to_string()
            .contains("future-dated"));
        assert!(FenceClockViolation::UnboundedLeaseAccepted
            .to_string()
            .contains("far-future"));
    }
}

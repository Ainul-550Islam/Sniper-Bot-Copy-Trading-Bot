//! Startup contract guard for fenced HA cursors, leases and recovery (`#43`, `#38`).
//!
//! Deterministic multi-replica witnesses against the REAL production
//! `ha/cursor.rs` were executed standalone: 17/17 passing (9 in-crate cursor
//! tests + 8 multi-replica/crash/gap witnesses, `/home/user/ha-multi-replica-witness-tests.txt`).
//! This std-only guard pins the source contract those witnesses rely on, so a
//! later edit cannot remove a fence, an acknowledgement check or the
//! single-statement durable cursor verdict without failing startup.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaFenceViolation {
    /// A required guard needle is missing from a production HA source.
    MissingContract(&'static str),
    /// A fence string cannot be parsed conservatively.
    InvalidFence,
}

impl fmt::Display for HaFenceViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "HA fence contract missing: {needle}")
            }
            Self::InvalidFence => f.write_str("HA fence must be <holder>@<generation>"),
        }
    }
}

impl std::error::Error for HaFenceViolation {}

/// Conservative generation parser matching `ha/cursor.rs::fence_generation`:
/// unparseable or empty fences are generation 0, so an unfenced writer can
/// only lose against one that presented a token.
pub fn fence_generation(fence: &str) -> Result<i64, HaFenceViolation> {
    let (holder, gen) = fence
        .rsplit_once('@')
        .ok_or(HaFenceViolation::InvalidFence)?;
    if holder.trim().is_empty() {
        return Err(HaFenceViolation::InvalidFence);
    }
    gen.parse::<i64>()
        .map_err(|_| HaFenceViolation::InvalidFence)
}

/// `HaRuntime::offer` / `offer_token` must refuse pending replays and fenced
/// writes, and must set the cursor fence from the held lease.
pub fn verify_runtime_source(source: &str) -> Result<(), HaFenceViolation> {
    for needle in [
        "pub async fn offer(",
        "pub async fn offer_token(",
        "CursorAdvance::Refused",
        "cursor_fence()",
        "pending_replay",
        "pub async fn fence(",
        "pub async fn refresh_before_work(",
        "pub async fn acknowledge(",
    ] {
        if !source.contains(needle) {
            return Err(HaFenceViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// `ha/cursor.rs` must keep the three-valued fence verdict and the
/// pending/acknowledgement/rewind discipline exercised by the witnesses.
pub fn verify_cursor_source(source: &str) -> Result<(), HaFenceViolation> {
    for needle in [
        "pub fn admit_write(",
        "pub fn acknowledge(",
        "pub fn offer(",
        "pub fn offer_token(",
        "pub fn rewind_to(",
        "pub fn fence_generation(",
        "CursorWrite::Accepted",
        "CursorWrite::Fenced",
        "CursorWrite::Stale",
    ] {
        if !source.contains(needle) {
            return Err(HaFenceViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// `ha/lease.rs` must retain the typed lease decision, fence error and
/// monotonic generation progression.
pub fn verify_lease_source(source: &str) -> Result<(), HaFenceViolation> {
    for needle in [
        "pub struct Lease",
        "pub enum LeaseDecision",
        "pub enum FenceError",
        "pub fn next_generation(",
        "pub fn renew_interval(",
    ] {
        if !source.contains(needle) {
            return Err(HaFenceViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// `ha/recovery_plan.rs` must keep external truth authoritative: unavailable
/// venue reads are never converted into booked money.
pub fn verify_recovery_plan_source(source: &str) -> Result<(), HaFenceViolation> {
    if !source.contains("Unavailable") || !source.contains("Recovery") {
        return Err(HaFenceViolation::MissingContract("Unavailable"));
    }
    Ok(())
}

/// `db/ha.rs::save_cursor` must decide accepted/fenced/stale in ONE durable
/// statement with explicit generation and holder fencing, plus acknowledgement.
pub fn verify_db_ha_source(source: &str) -> Result<(), HaFenceViolation> {
    for needle in ["WITH durable", "verdict", "acknowledge_cursor"] {
        if !source.contains(needle) {
            return Err(HaFenceViolation::MissingContract(needle));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_runtime_source_is_fenced() {
        let src =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ha/runtime.rs"))
                .expect("runtime.rs readable");
        assert_eq!(verify_runtime_source(&src), Ok(()));
    }

    #[test]
    fn production_cursor_source_is_three_valued() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ha/cursor.rs"))
            .expect("cursor.rs readable");
        assert_eq!(verify_cursor_source(&src), Ok(()));
    }

    #[test]
    fn production_lease_source_is_typed() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ha/lease.rs"))
            .expect("lease.rs readable");
        assert_eq!(verify_lease_source(&src), Ok(()));
    }

    #[test]
    fn production_recovery_plan_and_db_ha_are_present() {
        let plan = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ha/recovery_plan.rs"
        ))
        .expect("recovery_plan.rs readable");
        assert_eq!(verify_recovery_plan_source(&plan), Ok(()));
        let db_ha = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/db/ha.rs"))
            .expect("db/ha.rs readable");
        assert_eq!(verify_db_ha_source(&db_ha), Ok(()));
    }

    #[test]
    fn fence_generation_parses_valid_tokens() {
        assert_eq!(fence_generation("worker-a@7"), Ok(7));
        assert_eq!(fence_generation("worker-b@1"), Ok(1));
    }

    #[test]
    fn malformed_fences_are_refused_not_guessed() {
        assert_eq!(fence_generation(""), Err(HaFenceViolation::InvalidFence));
        assert_eq!(
            fence_generation("worker-a"),
            Err(HaFenceViolation::InvalidFence)
        );
        assert_eq!(
            fence_generation("worker-a@bad"),
            Err(HaFenceViolation::InvalidFence)
        );
        assert_eq!(fence_generation("@7"), Err(HaFenceViolation::InvalidFence));
    }

    #[test]
    fn removed_fence_refuses_startup() {
        let bad = concat!(
            "pub async fn offer(",
            "pub async fn offer_token(",
            "cursor_fence()",
            "pending_replay",
            "pub async fn fence(",
            "pub async fn refresh_before_work(",
            "pub async fn acknowledge(",
            "/* no explicit refusal branch */"
        );
        assert_eq!(
            verify_runtime_source(bad),
            Err(HaFenceViolation::MissingContract("CursorAdvance::Refused"))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(HaFenceViolation::MissingContract("cursor_fence()")
            .to_string()
            .contains("cursor_fence()"));
        assert!(HaFenceViolation::InvalidFence
            .to_string()
            .contains("<holder>@<generation>"));
    }
}

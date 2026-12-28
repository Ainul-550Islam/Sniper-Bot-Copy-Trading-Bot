//! Fail-closed reconciliation-enqueue contract (`docs/KNOWN-LIMITATIONS.md` #45).
//!
//! A reconciliation claim is the *only* durable record that an ambiguous
//! money-moving attempt still needs external-truth verification. Dropping an
//! enqueue behind a `debug!` or `let _ =` used to leave a broadcast, fill or
//! open live position with NO reconciliation claim and NO operator-visible
//! trace. This std-only guard pins the invariant on every enqueue path:
//!
//! * Money-path enqueue failures in `server/src/persist.rs` must park a
//!   dead-letter failure (`park_money_failure`, `park_fill_failure` or
//!   `park_money_failure_to`) with the typed `FillPersistenceStage`.
//! * Core sweeps must return the failed `(kind, subject, reason)` records via
//!   checked APIs, emit an `error!` and increment a dedicated counter, and
//!   never classify a failed enqueue as an enqueued subject.
//! * Startup live-position re-verification must log `error!`, increment
//!   `bot_startup_position_recon_enqueue_failed_total`, and collect the
//!   unverified position ids instead of silently skipping them.
//!
//! Accounting must balance: `enqueued + failures == candidates`; otherwise a
//! subject disappeared between the read and the queue write. After
//! `MAX_CONSECUTIVE_ENQUEUE_FAILURES` consecutive failures the queue is
//! presumed unavailable and the caller must stop sweeping rather than
//! continuing with a broken durability path.

use std::fmt;

/// Consecutive enqueue failures after which the queue is treated as down.
pub const MAX_CONSECUTIVE_ENQUEUE_FAILURES: usize = 3;

/// Counter incremented by core enqueue paths when a claim cannot be written.
pub const ENQUEUE_METRIC: &str = "bot_recon_enqueue_failures_total";
/// Counter incremented by startup when a live position cannot be queued.
pub const STARTUP_ENQUEUE_METRIC: &str = "bot_startup_position_recon_enqueue_failed_total";

/// Typed reason a reconciliation enqueue was rejected or lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueFailure {
    pub kind: String,
    pub subject: String,
    pub reason: String,
}

/// The only honest dispositions for a failed enqueue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueDisposition {
    /// Written to the durable money-failure dead letter for operators.
    ParkedDeadLetter,
    /// Held by a symbol/entry gate because the claim could not be recorded.
    GateHeld,
    /// Returned to the caller in a checked result (caller must act on it).
    CheckedReturn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconEnqueueViolation {
    /// A failure was logged at debug level or discarded with `let _ =`.
    SilentDrop,
    /// Candidates were neither enqueued nor accounted for as failures.
    UnaccountedSubject,
    /// Consecutive failures exceeded the circuit-breaker threshold.
    QueueUnavailable,
    /// A money-path enqueue error branch does not park a dead letter.
    MissingPark,
    /// A required core/startup contract needle is absent from the source.
    MissingContract(&'static str),
}

impl fmt::Display for ReconEnqueueViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SilentDrop => {
                f.write_str("failed reconciliation enqueue must not be silently dropped")
            }
            Self::UnaccountedSubject => {
                f.write_str("candidates were neither enqueued nor returned as failures")
            }
            Self::QueueUnavailable => {
                f.write_str("reconciliation queue is unavailable — stop sweeping and gate")
            }
            Self::MissingPark => {
                f.write_str("money-path recon enqueue failure must park a dead letter")
            }
            Self::MissingContract(needle) => {
                write!(f, "recon enqueue source contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for ReconEnqueueViolation {}

/// Resolve the required disposition from the observable handling flags.
/// A failure with none of the three handlers is a silent drop.
pub fn classify_disposition(
    parked_dead_letter: bool,
    gate_held: bool,
    checked_return: bool,
) -> Result<EnqueueDisposition, ReconEnqueueViolation> {
    if parked_dead_letter {
        Ok(EnqueueDisposition::ParkedDeadLetter)
    } else if gate_held {
        Ok(EnqueueDisposition::GateHeld)
    } else if checked_return {
        Ok(EnqueueDisposition::CheckedReturn)
    } else {
        Err(ReconEnqueueViolation::SilentDrop)
    }
}

/// Every candidate seen by a sweep must be either enqueued or returned as a
/// failure; a shortfall means a subject silently disappeared.
pub fn verify_sweep_accounting(
    candidates: usize,
    enqueued: usize,
    failures: usize,
) -> Result<(), ReconEnqueueViolation> {
    if enqueued.saturating_add(failures) != candidates {
        return Err(ReconEnqueueViolation::UnaccountedSubject);
    }
    Ok(())
}

/// Circuit-breaker policy: never keep sweeping against a queue that fails
/// `MAX_CONSECUTIVE_ENQUEUE_FAILURES` times in a row.
pub fn check_queue_health(consecutive_failures: usize) -> Result<(), ReconEnqueueViolation> {
    if consecutive_failures >= MAX_CONSECUTIVE_ENQUEUE_FAILURES {
        return Err(ReconEnqueueViolation::QueueUnavailable);
    }
    Ok(())
}

/// Verify every `ReconRepo::...enqueue(` failure branch in `persist.rs` parks
/// a dead-letter failure instead of only logging.
pub fn verify_persist_enqueue_source(source: &str) -> Result<(), ReconEnqueueViolation> {
    let mut checked = 0usize;
    for (pos, _) in source.match_indices(".enqueue(") {
        let start = source[..pos].rfind("if let Err(").unwrap_or(0);
        let end = (pos + 900).min(source.len());
        let window = &source[start..end];
        if !window.contains("park_money_failure")
            && !window.contains("park_fill_failure")
            && !window.contains("park_money_failure_to")
        {
            return Err(ReconEnqueueViolation::MissingPark);
        }
        checked += 1;
    }
    if checked < 4 {
        return Err(ReconEnqueueViolation::MissingContract(
            "four money-path enqueue call sites",
        ));
    }
    Ok(())
}

/// Verify `recovery.rs` exposes checked sweep APIs, returns failures from
/// `RecoveryWorker::enqueue`, and counts failures with `error!` + metric.
pub fn verify_recovery_enqueue_source(source: &str) -> Result<(), ReconEnqueueViolation> {
    for needle in [
        "pub mod recon_enqueue_guard;",
        "pub async fn sweep_unresolved_transactions_checked(",
        "pub async fn sweep_orphan_intents_checked(",
        "pub struct ReconEnqueueOutcome",
        "pub struct OrphanSweepOutcome",
        "Result<(), recon_enqueue_guard::EnqueueFailure>",
        "ENQUEUE_METRIC",
        "error!(",
    ] {
        if !source.contains(needle) {
            return Err(ReconEnqueueViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// Verify the server startup pass never writes `let _ = repo.enqueue` and
/// instead logs, meters and records unverified live positions.
pub fn verify_server_startup_enqueue_source(source: &str) -> Result<(), ReconEnqueueViolation> {
    for needle in [
        "STARTUP_ENQUEUE_METRIC",
        "startup position re-verification enqueue FAILED",
        "unverified.push(p.id.clone())",
        "recon_enqueue_guard::verify_persist_enqueue_source",
        "recon_enqueue_guard::verify_recovery_enqueue_source",
        "recon_enqueue_guard::verify_server_startup_enqueue_source",
    ] {
        if !source.contains(needle) {
            return Err(ReconEnqueueViolation::MissingContract(needle));
        }
    }
    if source.contains("let _ = repo.enqueue(") {
        return Err(ReconEnqueueViolation::SilentDrop);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_persist_source_parks_every_enqueue_failure() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/persist.rs"
        ))
        .expect("persist.rs readable");
        assert_eq!(verify_persist_enqueue_source(&src), Ok(()));
    }

    #[test]
    fn production_recovery_source_is_checked() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/recovery.rs"))
            .expect("recovery.rs readable");
        assert_eq!(verify_recovery_enqueue_source(&src), Ok(()));
    }

    #[test]
    fn production_server_startup_source_is_honest() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .expect("main.rs readable");
        assert_eq!(verify_server_startup_enqueue_source(&src), Ok(()));
    }

    #[test]
    fn silent_drop_is_refused() {
        assert_eq!(
            classify_disposition(false, false, false),
            Err(ReconEnqueueViolation::SilentDrop)
        );
        assert_eq!(
            classify_disposition(false, false, true),
            Ok(EnqueueDisposition::CheckedReturn)
        );
        assert_eq!(
            classify_disposition(false, true, false),
            Ok(EnqueueDisposition::GateHeld)
        );
        assert_eq!(
            classify_disposition(true, false, false),
            Ok(EnqueueDisposition::ParkedDeadLetter)
        );
    }

    #[test]
    fn sweep_accounting_rejects_a_vanished_subject() {
        assert_eq!(verify_sweep_accounting(10, 7, 3), Ok(()));
        assert_eq!(
            verify_sweep_accounting(10, 7, 2),
            Err(ReconEnqueueViolation::UnaccountedSubject)
        );
        assert_eq!(
            verify_sweep_accounting(10, 11, 0),
            Err(ReconEnqueueViolation::UnaccountedSubject)
        );
    }

    #[test]
    fn queue_health_breaks_the_circuit() {
        assert_eq!(check_queue_health(0), Ok(()));
        assert_eq!(check_queue_health(2), Ok(()));
        assert_eq!(
            check_queue_health(3),
            Err(ReconEnqueueViolation::QueueUnavailable)
        );
    }

    #[test]
    fn missing_park_in_money_path_fails_closed() {
        let bad = r#"
            if let Err(e) = ReconRepo::new(self.db.clone()).enqueue(kind, sig).await {
                debug!(error = %e, "recon enqueue failed");
            }
            if let Err(e) = ReconRepo::new(self.db.clone()).enqueue("transaction", sig).await {
                warn!(error = %e, "recon enqueue failed");
            }
            if let Err(e) = ReconRepo::new(self.db.clone()).enqueue("position", &id).await {
                warn!(error = %e, "recon enqueue failed");
            }
            if let Err(e) = ReconRepo::new(self.db.clone()).enqueue("intent", &id).await {
                warn!(error = %e, "recon enqueue failed");
            }
        "#;
        assert_eq!(
            verify_persist_enqueue_source(bad),
            Err(ReconEnqueueViolation::MissingPark)
        );
    }

    #[test]
    fn ignored_startup_enqueue_fails_closed() {
        let bad = "let _ = repo.enqueue(kind, &p.id).await;";
        assert_eq!(
            verify_server_startup_enqueue_source(bad),
            Err(ReconEnqueueViolation::MissingContract(
                "STARTUP_ENQUEUE_METRIC"
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(ReconEnqueueViolation::SilentDrop
            .to_string()
            .contains("silently dropped"));
        assert!(ReconEnqueueViolation::QueueUnavailable
            .to_string()
            .contains("stop sweeping"));
    }
}

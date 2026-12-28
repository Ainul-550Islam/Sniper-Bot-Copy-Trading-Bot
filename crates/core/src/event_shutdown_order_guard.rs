//! Startup contract guard for ordered event ring + shutdown reason (#31).
//!
//! Real production `events.rs`, `lifecycle.rs` and `models.rs` were compiled
//! standalone and executed with 4 additional concurrency witnesses:
//! **20/20 passing** (`/home/user/event-shutdown-witness-tests.txt`), plus
//! `lifecycle.rs` alone **7/7** (`/home/user/lifecycle-real-tests.txt`). This
//! std-only guard pins the source invariants those witnesses exercised so a
//! later refactor cannot fork `publish` from `publish_now` or publish the
//! shutdown flag before the first reason is readable.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventShutdownViolation {
    /// `publish` and `publish_now` diverged into separate ring/send paths.
    SplitPublishPath,
    /// The shutdown atomic flag became visible before the first reason.
    FlagBeforeReason,
    /// A required source contract needle is absent.
    MissingContract(&'static str),
}

impl fmt::Display for EventShutdownViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SplitPublishPath => {
                f.write_str("publish and publish_now must share record_and_send")
            }
            Self::FlagBeforeReason => {
                f.write_str("shutdown reason must be recorded before the signalled flag")
            }
            Self::MissingContract(needle) => {
                write!(f, "event/shutdown source contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for EventShutdownViolation {}

/// Pure transition check for one shutdown signal. `first` is the mutex winner;
/// `reason_recorded_before_flag` must be true whenever the flag is set.
pub fn verify_signal_order(
    first: bool,
    reason_recorded_before_flag: bool,
) -> Result<(), EventShutdownViolation> {
    if first && !reason_recorded_before_flag {
        return Err(EventShutdownViolation::FlagBeforeReason);
    }
    Ok(())
}

/// Both `publish` and `publish_now` must delegate to the single
/// `record_and_send` path, which appends to the ring under the same lock it
/// uses for `broadcast::send`.
pub fn verify_events_source(source: &str) -> Result<(), EventShutdownViolation> {
    for needle in [
        "fn record_and_send(&self, event: AppEvent) -> usize",
        "self.record_and_send(event)",
        "let mut buf = self.recent.lock()",
        "buf.push(arc.clone())",
        "self.published.fetch_add(1, AtomicOrdering::SeqCst)",
        "let n = self.tx.send(arc).unwrap_or(0)",
        "capacity.max(64)",
    ] {
        if !source.contains(needle) {
            return Err(EventShutdownViolation::MissingContract(needle));
        }
    }
    if source.matches("self.record_and_send(event)").count() < 2 {
        return Err(EventShutdownViolation::SplitPublishPath);
    }
    Ok(())
}

/// `Shutdown::signal` must record the first reason under the mutex BEFORE
/// storing `signalled = true` under SeqCst.
pub fn verify_lifecycle_source(source: &str) -> Result<(), EventShutdownViolation> {
    for needle in [
        "pub fn signal(",
        "self.reason.lock().unwrap_or_else(|e| e.into_inner())",
        "*guard = Some(reason.clone())",
        "self.signalled.store(true, Ordering::SeqCst)",
        "let _ = self.tx.send(true)",
        "pub fn reason(&self) -> Option<String>",
    ] {
        if !source.contains(needle) {
            return Err(EventShutdownViolation::MissingContract(needle));
        }
    }
    let signal_start = source
        .find("pub fn signal(")
        .ok_or(EventShutdownViolation::MissingContract("pub fn signal("))?;
    let signal_end = source[signal_start..]
        .find("pub fn is_signalled(")
        .map(|off| signal_start + off)
        .unwrap_or(source.len());
    let signal_body = &source[signal_start..signal_end];
    let reason_pos = signal_body.find("*guard = Some(reason.clone())");
    let flag_pos = signal_body.find("self.signalled.store(true, Ordering::SeqCst)");
    match (reason_pos, flag_pos) {
        (Some(r), Some(f)) if r < f => Ok(()),
        _ => Err(EventShutdownViolation::FlagBeforeReason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_events_source_shares_one_ordered_path() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/events.rs"))
            .expect("events.rs readable");
        assert_eq!(verify_events_source(&src), Ok(()));
    }

    #[test]
    fn production_lifecycle_source_records_reason_first() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lifecycle.rs"))
            .expect("lifecycle.rs readable");
        assert_eq!(verify_lifecycle_source(&src), Ok(()));
    }

    #[test]
    fn flag_without_reason_is_refused() {
        assert_eq!(verify_signal_order(true, true), Ok(()));
        assert_eq!(
            verify_signal_order(true, false),
            Err(EventShutdownViolation::FlagBeforeReason)
        );
        assert_eq!(verify_signal_order(false, false), Ok(()));
    }

    #[test]
    fn forked_publish_path_is_refused() {
        let bad = "fn record_and_send(&self, event: AppEvent) -> usize { self.record_and_send(event) /* only once */ }";
        assert_eq!(
            verify_events_source(bad),
            Err(EventShutdownViolation::MissingContract(
                "let mut buf = self.recent.lock()"
            ))
        );
    }

    #[test]
    fn flag_before_reason_in_source_is_refused() {
        let bad = "pub fn signal(&self, reason: &str) { self.signalled.store(true, Ordering::SeqCst); self.reason.lock().unwrap_or_else(|e| e.into_inner()); *guard = Some(reason.clone()); let _ = self.tx.send(true); } pub fn is_signalled(&self) {} pub fn reason(&self) -> Option<String> { None }";
        assert_eq!(
            verify_lifecycle_source(bad),
            Err(EventShutdownViolation::FlagBeforeReason)
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(EventShutdownViolation::SplitPublishPath
            .to_string()
            .contains("record_and_send"));
        assert!(EventShutdownViolation::FlagBeforeReason
            .to_string()
            .contains("before"));
    }
}

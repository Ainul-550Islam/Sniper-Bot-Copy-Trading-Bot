//! Shared reporting-window bounds and ordering policy
//! (`docs/KNOWN-LIMITATIONS.md` #40).
//!
//! A caller must never silently receive data for a different period than
//! requested. Handlers parse RFC3339 timestamps with `chrono` and fail closed
//! on malformed input; this `std`-only policy is the single source of truth
//! for the maximum window length and start/end ordering across report export,
//! audit export and execution-history windows.

/// Maximum allowed reporting window, in days (`reports` / `audit_export`).
pub const MAX_WINDOW_DAYS: i64 = 366;

/// Maximum allowed reporting window, in milliseconds (`366 * 86_400_000`).
pub const MAX_WINDOW_MS: i64 = MAX_WINDOW_DAYS * 86_400_000;

/// Execution-history window cap, in days (kept distinct from report export).
pub const EXECUTIONS_MAX_WINDOW_DAYS: i64 = 365;

/// Milliseconds in one UTC day.
pub const DAY_MS: i64 = 86_400_000;

/// Why a parsed reporting window was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowViolation {
    /// `end <= start` where a strictly non-empty window is required, or
    /// `end < start` where an empty window is allowed.
    ReversedOrEmpty,
    /// `end - start` exceeds [`MAX_WINDOW_MS`] (or overflows `i64`).
    TooLarge,
}

impl WindowViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowViolation::ReversedOrEmpty => "reversed_or_empty_window",
            WindowViolation::TooLarge => "report_window_too_large",
        }
    }
}

/// Validate an epoch-millisecond `[start_ms, end_ms]` reporting window.
///
/// `max_window_ms` is the endpoint's documented cap (366 days for report and
/// audit export, 365 days for execution history). `allow_empty` preserves the
/// endpoint difference: report export permits `end == start` (an empty
/// period), while audit export and execution history require `start < end`.
/// Every endpoint rejects reversed or oversized windows, with checked
/// subtraction so extreme timestamps cannot panic or overflow.
pub fn validate_window(
    start_ms: i64,
    end_ms: i64,
    max_window_ms: i64,
    allow_empty: bool,
) -> Result<(), WindowViolation> {
    let reversed = if allow_empty {
        end_ms < start_ms
    } else {
        end_ms <= start_ms
    };
    if reversed {
        return Err(WindowViolation::ReversedOrEmpty);
    }
    match end_ms.checked_sub(start_ms) {
        Some(span) if span <= max_window_ms => Ok(()),
        _ => Err(WindowViolation::TooLarge),
    }
}

/// Stable HTTP error label for a rejected window.
pub fn http_error_label(violation: WindowViolation) -> &'static str {
    match violation {
        WindowViolation::ReversedOrEmpty => "invalid_report_window",
        WindowViolation::TooLarge => "report_window_too_large",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_windows_pass() {
        assert_eq!(validate_window(0, 1, MAX_WINDOW_MS, false), Ok(()));
        assert_eq!(
            validate_window(0, MAX_WINDOW_MS, MAX_WINDOW_MS, false),
            Ok(())
        );
        assert_eq!(
            validate_window(0, MAX_WINDOW_MS, MAX_WINDOW_MS, true),
            Ok(())
        );
        assert_eq!(MAX_WINDOW_DAYS, 366);
        assert_eq!(EXECUTIONS_MAX_WINDOW_DAYS, 365);
        assert_eq!(
            validate_window(
                0,
                EXECUTIONS_MAX_WINDOW_DAYS * DAY_MS,
                EXECUTIONS_MAX_WINDOW_DAYS * DAY_MS,
                false
            ),
            Ok(())
        );
        assert_eq!(
            validate_window(0, MAX_WINDOW_MS, EXECUTIONS_MAX_WINDOW_DAYS * DAY_MS, false),
            Err(WindowViolation::TooLarge)
        );
    }

    #[test]
    fn reversed_windows_are_always_refused() {
        assert_eq!(
            validate_window(100, 99, MAX_WINDOW_MS, true),
            Err(WindowViolation::ReversedOrEmpty)
        );
        assert_eq!(
            validate_window(100, 99, MAX_WINDOW_MS, false),
            Err(WindowViolation::ReversedOrEmpty)
        );
    }

    #[test]
    fn empty_window_policy_is_explicit() {
        assert_eq!(validate_window(100, 100, MAX_WINDOW_MS, true), Ok(()));
        assert_eq!(
            validate_window(100, 100, MAX_WINDOW_MS, false),
            Err(WindowViolation::ReversedOrEmpty)
        );
    }

    #[test]
    fn oversized_windows_are_refused() {
        assert_eq!(
            validate_window(0, MAX_WINDOW_MS + 1, MAX_WINDOW_MS, false),
            Err(WindowViolation::TooLarge)
        );
        assert_eq!(
            validate_window(-MAX_WINDOW_MS, MAX_WINDOW_MS, MAX_WINDOW_MS, false),
            Err(WindowViolation::TooLarge)
        );
    }

    #[test]
    fn extreme_timestamps_overflow_safely() {
        assert_eq!(
            validate_window(i64::MIN, i64::MAX, MAX_WINDOW_MS, false),
            Err(WindowViolation::TooLarge)
        );
        assert_eq!(
            validate_window(i64::MAX, i64::MIN, MAX_WINDOW_MS, false),
            Err(WindowViolation::ReversedOrEmpty)
        );
    }

    #[test]
    fn labels_are_stable() {
        assert_eq!(
            WindowViolation::ReversedOrEmpty.as_str(),
            "reversed_or_empty_window"
        );
        assert_eq!(
            WindowViolation::TooLarge.as_str(),
            "report_window_too_large"
        );
        assert_eq!(
            http_error_label(WindowViolation::ReversedOrEmpty),
            "invalid_report_window"
        );
        assert_eq!(
            http_error_label(WindowViolation::TooLarge),
            "report_window_too_large"
        );
    }
}

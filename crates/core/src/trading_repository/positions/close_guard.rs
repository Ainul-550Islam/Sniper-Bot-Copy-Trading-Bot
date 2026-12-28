//! Fail-closed exit-fill guard against concurrent close (#47).
//!
//! A copy exit fill must never book a trade, realised PnL or ledger event
//! against a position that another path has already closed, nor against a
//! stale snapshot whose `version` moved on. The guard checks five things
//! under one lock before any money is booked: the position exists, its
//! version equals the version the caller observed, its status is not
//! terminal, the sell quantity is finite and no larger than the live quantity,
//! and the exit signature is usable. A violation returns an error; the caller
//! aborts before recording a trade or accounting event.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitFillViolation {
    PositionMissing,
    VersionMismatch { expected: u64, actual: u64 },
    TerminalPosition(&'static str),
    NonFiniteQuantity,
    OversizedSell,
    BlankExitSignature,
}

impl fmt::Display for ExitFillViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PositionMissing => write!(f, "position no longer exists"),
            Self::VersionMismatch { expected, actual } => write!(
                f,
                "position version moved on: expected {expected}, live {actual}"
            ),
            Self::TerminalPosition(status) => {
                write!(
                    f,
                    "position is already terminal ({status}); cannot book exit"
                )
            }
            Self::NonFiniteQuantity => write!(f, "exit quantity is not finite"),
            Self::OversizedSell => write!(f, "exit quantity exceeds live position quantity"),
            Self::BlankExitSignature => write!(f, "exit fill requires a non-blank signature"),
        }
    }
}

impl std::error::Error for ExitFillViolation {}

pub const TERMINAL_STATUSES: [&str; 3] = ["closed", "stopped_out", "failed"];
pub const EXIT_FILL_GUARD_METRIC: &str = "bot_exit_fill_guard_refusals_total";
pub const QTY_EPSILON: f64 = 1e-9;

/// Pure, fail-closed verification of the live position snapshot under lock.
pub fn verify_exit_fill_snapshot(
    status: &str,
    version: u64,
    expected_version: u64,
    qty: f64,
    sell_qty: f64,
    exit_signature: Option<&str>,
) -> Result<(), ExitFillViolation> {
    if TERMINAL_STATUSES.contains(&status) {
        return Err(ExitFillViolation::TerminalPosition(
            TERMINAL_STATUSES
                .iter()
                .copied()
                .find(|s| *s == status)
                .unwrap_or("terminal"),
        ));
    }
    if version != expected_version {
        return Err(ExitFillViolation::VersionMismatch {
            expected: expected_version,
            actual: version,
        });
    }
    if !qty.is_finite() || !sell_qty.is_finite() || qty < 0.0 || sell_qty <= 0.0 {
        return Err(ExitFillViolation::NonFiniteQuantity);
    }
    if sell_qty > qty + QTY_EPSILON {
        return Err(ExitFillViolation::OversizedSell);
    }
    if exit_signature.map(str::trim).unwrap_or("").is_empty() {
        return Err(ExitFillViolation::BlankExitSignature);
    }
    Ok(())
}

pub fn metric_label(violation: ExitFillViolation) -> &'static str {
    match violation {
        ExitFillViolation::PositionMissing => "missing",
        ExitFillViolation::VersionMismatch { .. } => "stale_version",
        ExitFillViolation::TerminalPosition(_) => "terminal_position",
        ExitFillViolation::NonFiniteQuantity => "non_finite_quantity",
        ExitFillViolation::OversizedSell => "oversized_sell",
        ExitFillViolation::BlankExitSignature => "blank_signature",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_snapshot_passes() {
        assert_eq!(
            verify_exit_fill_snapshot("open", 7, 7, 10.0, 4.0, Some("sig1")),
            Ok(())
        );
        assert_eq!(
            verify_exit_fill_snapshot("closing", 0, 0, 1.0, 1.0, Some("sig2")),
            Ok(())
        );
    }

    #[test]
    fn terminal_position_refuses_book() {
        for status in TERMINAL_STATUSES {
            let err = verify_exit_fill_snapshot(status, 7, 7, 10.0, 4.0, Some("sig1"))
                .expect_err("terminal must refuse");
            assert!(matches!(err, ExitFillViolation::TerminalPosition(_)));
            assert_eq!(metric_label(err), "terminal_position");
        }
    }

    #[test]
    fn stale_version_refuses_book() {
        assert_eq!(
            verify_exit_fill_snapshot("open", 8, 7, 10.0, 4.0, Some("sig1")),
            Err(ExitFillViolation::VersionMismatch {
                expected: 7,
                actual: 8
            })
        );
    }

    #[test]
    fn oversized_and_non_finite_sell_refuse_book() {
        assert_eq!(
            verify_exit_fill_snapshot("open", 1, 1, 10.0, 10.001, Some("sig1")),
            Err(ExitFillViolation::OversizedSell)
        );
        assert_eq!(
            verify_exit_fill_snapshot("open", 1, 1, 10.0, f64::NAN, Some("sig1")),
            Err(ExitFillViolation::NonFiniteQuantity)
        );
        assert_eq!(
            verify_exit_fill_snapshot("open", 1, 1, 10.0, -1.0, Some("sig1")),
            Err(ExitFillViolation::NonFiniteQuantity)
        );
    }

    #[test]
    fn blank_signature_refuses_book() {
        assert_eq!(
            verify_exit_fill_snapshot("open", 1, 1, 10.0, 1.0, Some("  ")),
            Err(ExitFillViolation::BlankExitSignature)
        );
        assert_eq!(
            verify_exit_fill_snapshot("open", 1, 1, 10.0, 1.0, None),
            Err(ExitFillViolation::BlankExitSignature)
        );
    }
}

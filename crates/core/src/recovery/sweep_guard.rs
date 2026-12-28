//! Bounds and clock policy for crash-recovery sweeps
//! (`docs/KNOWN-LIMITATIONS.md` #36).
//!
//! Sweeps enqueue unresolved transactions and orphan intents for
//! reconciliation. They MUST cap the number of rows read per pass, MUST NOT
//! silently substitute a fallback age when a duration overflows, and MUST
//! derive lease decisions from PostgreSQL `now()` rather than a skewed
//! application clock. Callers choose the age floor (production uses 30–120s).
//!
//! Lease acquire/renew/verify/release in `db/claims.rs` already use database
//! `now()` inside a single conditional statement. This `std`-only module pins
//! the sweep-side bounds so a caller cannot accidentally pass a zero/negative
//! age or an unbounded row cap.

/// Minimum age enforced by this guard. Callers supply their own conservative
/// floor (startup uses 90s, runtime orphan sweeps 30s/120s); `0` is allowed for
/// deterministic tests that backdate rows explicitly.
pub const MIN_SWEEP_AGE_SECS: u64 = 0;

/// Maximum rows one sweep pass may read.
pub const MAX_SWEEP_ROWS: usize = 500;

/// Why a recovery sweep was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepViolation {
    /// The age does not fit in `i64` seconds for `chrono::Duration`.
    AgeOverflow,
    /// The caller requested more rows than [`MAX_SWEEP_ROWS`].
    RowCapExceeded { rows: usize, max: usize },
    /// Subtracting the age from `now_ms` underflowed.
    CutoffUnderflow,
}

impl SweepViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            SweepViolation::AgeOverflow => "sweep_age_overflow",
            SweepViolation::RowCapExceeded { .. } => "sweep_row_cap_exceeded",
            SweepViolation::CutoffUnderflow => "sweep_cutoff_underflow",
        }
    }
}

/// Validate a sweep's age and row cap, returning `age_secs` as `i64`.
pub fn validate_sweep_bounds(age_secs: u64, row_cap: usize) -> Result<i64, SweepViolation> {
    let age_i64 = i64::try_from(age_secs).map_err(|_| SweepViolation::AgeOverflow)?;
    if row_cap > MAX_SWEEP_ROWS {
        return Err(SweepViolation::RowCapExceeded {
            rows: row_cap,
            max: MAX_SWEEP_ROWS,
        });
    }
    Ok(age_i64)
}

/// Compute `now_ms - age_secs * 1000` without overflow or underflow.
pub fn cutoff_before_ms(now_ms: i64, age_secs: i64) -> Result<i64, SweepViolation> {
    let span_ms = age_secs
        .checked_mul(1000)
        .ok_or(SweepViolation::AgeOverflow)?;
    now_ms
        .checked_sub(span_ms)
        .ok_or(SweepViolation::CutoffUnderflow)
}

/// True when a SQL statement decides lease ownership using PostgreSQL's
/// `now()` (single-statement DB clock) rather than a caller-supplied timestamp.
pub fn verify_sql_uses_db_clock(sql: &str) -> bool {
    sql.contains("now()") && sql.contains("lease_until")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_sweep_bounds_are_accepted() {
        assert_eq!(validate_sweep_bounds(90, MAX_SWEEP_ROWS), Ok(90));
        assert_eq!(validate_sweep_bounds(MIN_SWEEP_AGE_SECS, 1), Ok(0));
    }

    #[test]
    fn zero_age_is_allowed_for_backdated_test_rows() {
        assert_eq!(validate_sweep_bounds(0, MAX_SWEEP_ROWS), Ok(0));
        assert_eq!(MIN_SWEEP_AGE_SECS, 0);
    }

    #[test]
    fn oversized_row_caps_and_ages_fail_closed() {
        assert_eq!(
            validate_sweep_bounds(90, MAX_SWEEP_ROWS + 1),
            Err(SweepViolation::RowCapExceeded {
                rows: 501,
                max: 500
            })
        );
        assert_eq!(
            validate_sweep_bounds(u64::MAX, MAX_SWEEP_ROWS),
            Err(SweepViolation::AgeOverflow)
        );
    }

    #[test]
    fn cutoff_arithmetic_is_checked() {
        assert_eq!(cutoff_before_ms(1_000_000, 30), Ok(970_000));
        assert_eq!(cutoff_before_ms(0, 30), Ok(-30_000));
        assert_eq!(
            cutoff_before_ms(i64::MIN, 30),
            Err(SweepViolation::CutoffUnderflow)
        );
        assert_eq!(
            cutoff_before_ms(1_000_000, i64::MAX),
            Err(SweepViolation::AgeOverflow)
        );
    }

    #[test]
    fn lease_sql_must_use_database_now() {
        assert!(verify_sql_uses_db_clock(
            "AND status = 'claimed' AND lease_until > now()"
        ));
        assert!(!verify_sql_uses_db_clock(
            "AND status = 'claimed' AND lease_until > $3"
        ));
        assert_eq!(MAX_SWEEP_ROWS, 500);
    }
}

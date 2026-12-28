//! Truncation-safe bounded reads for financial windows
//! (`docs/KNOWN-LIMITATIONS.md` #28).
//!
//! `tenant_positions_closed_between` and `tenant_trades_between` are reporting
//! inputs. Both previously ran `LIMIT 5000` / `LIMIT 10_000` and returned a
//! plain `Vec`, so a tenant whose window exceeded the cap silently received
//! PARTIAL PnL or volume with no indication that the sum was incomplete.
//!
//! Fix: request `cap + 1` rows (`SQL_CLOSED_POSITIONS_WINDOW`,
//! `SQL_TRADES_WINDOW`) and classify the result through [`classify_bounded_page`]:
//!
//! * `<= cap` rows → `truncated = false`;
//! * `cap + 1` rows → discard the probe row, return `cap` rows with
//!   `truncated = true` and refuse to publish a summary total;
//! * `> cap + 1` rows or `cap == 0` → `BoundedReadError` (inconsistent read or
//!   invalid bound), never a silent cap.
//!
//! This module is `std`-only so the whole classification table is tested
//! standalone with real assertions; the repository methods use it directly.

/// One bounded window read plus an explicit honesty flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedRead<T> {
    pub rows: Vec<T>,
    pub limit: usize,
    pub truncated: bool,
}

impl<T> BoundedRead<T> {
    /// True only when the window was fully read.
    pub fn is_complete(&self) -> bool {
        !self.truncated
    }

    /// Consume the page only if complete; refuse to summarize a capped window.
    pub fn into_complete_rows(self) -> Result<Vec<T>, BoundedReadError> {
        if self.truncated {
            Err(BoundedReadError::TruncatedWindow(self.limit))
        } else {
            Ok(self.rows)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedReadError {
    /// Caller passed a zero cap (would silently return no rows).
    ZeroLimit,
    /// Database returned more rows than `cap + 1`; the probe was not honoured.
    InconsistentProbe { limit: usize, fetched: usize },
    /// A caller asked for summary figures over a truncated window.
    TruncatedWindow(usize),
}

impl std::fmt::Display for BoundedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BoundedReadError::ZeroLimit => write!(f, "bounded read limit must be positive"),
            BoundedReadError::InconsistentProbe { limit, fetched } => write!(
                f,
                "bounded read returned {fetched} rows for cap {limit} (+1 probe)"
            ),
            BoundedReadError::TruncatedWindow(limit) => write!(
                f,
                "reporting window truncated at {limit} rows; refusing to summarize partial data"
            ),
        }
    }
}

/// How many rows to ask the database for so truncation is detectable.
pub fn probe_limit(cap: usize) -> Result<usize, BoundedReadError> {
    if cap == 0 {
        return Err(BoundedReadError::ZeroLimit);
    }
    cap.checked_add(1)
        .ok_or(BoundedReadError::InconsistentProbe {
            limit: cap,
            fetched: usize::MAX,
        })
}

/// Classify a `cap + 1` probe result into an explicit [`BoundedRead`].
pub fn classify_bounded_page<T>(
    mut fetched: Vec<T>,
    cap: usize,
) -> Result<BoundedRead<T>, BoundedReadError> {
    let probe = probe_limit(cap)?;
    if fetched.len() > probe {
        return Err(BoundedReadError::InconsistentProbe {
            limit: cap,
            fetched: fetched.len(),
        });
    }
    let truncated = fetched.len() == probe;
    if truncated {
        fetched.truncate(cap);
    }
    Ok(BoundedRead {
        rows: fetched,
        limit: cap,
        truncated,
    })
}

/// Exact SQL for the closed-positions reporting window: `LIMIT $4` is bound
/// to `probe_limit(CLOSED_POSITIONS_CAP)`, never to a bare constant.
pub const SQL_CLOSED_POSITIONS_WINDOW: &str = "\
SELECT * FROM positions
 WHERE organization_id = $1
   AND closed_at IS NOT NULL
   AND closed_at >= $2 AND closed_at < $3
 ORDER BY closed_at ASC, id ASC LIMIT $4";

/// Exact SQL for the trades reporting window.
pub const SQL_TRADES_WINDOW: &str = "\
SELECT * FROM trades
 WHERE organization_id = $1 AND ts >= $2 AND ts < $3
 ORDER BY ts ASC, id ASC LIMIT $4";

/// Caps preserved from the original queries, now made explicit and testable.
pub const CLOSED_POSITIONS_CAP: usize = 5_000;
pub const TRADES_CAP: usize = 10_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_limit_is_cap_plus_one_and_rejects_zero() {
        assert_eq!(probe_limit(5_000), Ok(5_001));
        assert_eq!(probe_limit(10_000), Ok(10_001));
        assert_eq!(probe_limit(0), Err(BoundedReadError::ZeroLimit));
    }

    #[test]
    fn empty_and_partial_windows_are_complete() {
        let empty = classify_bounded_page(Vec::<u32>::new(), 3).unwrap();
        assert_eq!(empty.rows, Vec::<u32>::new());
        assert!(empty.is_complete());
        assert_eq!(empty.into_complete_rows(), Ok(vec![]));

        let partial = classify_bounded_page(vec![1, 2], 3).unwrap();
        assert_eq!(partial.rows, vec![1, 2]);
        assert!(partial.is_complete());
        assert_eq!(partial.into_complete_rows(), Ok(vec![1, 2]));
    }

    #[test]
    fn exact_cap_rows_are_complete() {
        let page = classify_bounded_page(vec![1, 2, 3], 3).unwrap();
        assert_eq!(page.rows, vec![1, 2, 3]);
        assert!(page.is_complete(), "cap rows alone do not prove truncation");
    }

    #[test]
    fn cap_plus_one_probe_marks_truncated_and_drops_probe_row() {
        let page = classify_bounded_page(vec![1, 2, 3, 4], 3).unwrap();
        assert_eq!(page.rows, vec![1, 2, 3]);
        assert!(page.truncated);
        assert!(!page.is_complete());
        assert_eq!(
            page.into_complete_rows(),
            Err(BoundedReadError::TruncatedWindow(3))
        );
    }

    #[test]
    fn inconsistent_probe_is_refused() {
        assert_eq!(
            classify_bounded_page(vec![1, 2, 3, 4, 5], 3),
            Err(BoundedReadError::InconsistentProbe {
                limit: 3,
                fetched: 5
            })
        );
        assert_eq!(
            classify_bounded_page(vec![1], 0),
            Err(BoundedReadError::ZeroLimit)
        );
    }

    #[test]
    fn display_never_implies_a_complete_total() {
        let msg = BoundedReadError::TruncatedWindow(5_000).to_string();
        assert!(msg.contains("truncated"));
        assert!(msg.contains("refusing to summarize partial data"));
    }

    #[test]
    fn sql_uses_bound_parameter_and_stable_ordering() {
        for sql in [SQL_CLOSED_POSITIONS_WINDOW, SQL_TRADES_WINDOW] {
            assert!(sql.contains("LIMIT $4"));
            assert!(sql.contains("organization_id = $1"));
            assert!(sql.contains("ORDER BY"));
            assert!(!sql.contains("LIMIT 5000"));
            assert!(!sql.contains("LIMIT 10_000"));
        }
        assert!(SQL_CLOSED_POSITIONS_WINDOW.contains("closed_at >= $2"));
        assert!(SQL_CLOSED_POSITIONS_WINDOW.contains("closed_at < $3"));
        assert!(SQL_TRADES_WINDOW.contains("ts >= $2"));
        assert!(SQL_TRADES_WINDOW.contains("ts < $3"));
    }

    #[test]
    fn caps_match_the_documented_reporting_limits() {
        assert_eq!(CLOSED_POSITIONS_CAP, 5_000);
        assert_eq!(TRADES_CAP, 10_000);
        assert_eq!(probe_limit(CLOSED_POSITIONS_CAP), Ok(5_001));
        assert_eq!(probe_limit(TRADES_CAP), Ok(10_001));
    }
}

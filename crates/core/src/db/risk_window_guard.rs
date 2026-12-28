//! Shared UTC-day window for risk completeness guards and realized-PnL sums
//! (`docs/KNOWN-LIMITATIONS.md` #23).
//!
//! A future-dated unprojected Polymarket fill must not make today's risk
//! projection permanently "incomplete": the completeness query and the sum it
//! guards must ask the EXACT same half-open UTC day window `[start, end)`.
//!
//! Both SQL expressions live here so completeness and sum cannot drift apart,
//! and [`verify_completeness_matches_sum`] fails closed if a future edit ever
//! removes the upper bound or uses a different window expression.

/// Literal lower bound of today's UTC day, usable inside `concat!`.
macro_rules! utc_day_start_sql {
    () => {
        "date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'"
    };
}

/// Literal upper bound of today's UTC day (exclusive), usable inside `concat!`.
macro_rules! utc_day_end_sql {
    () => {
        "(date_trunc('day', now() AT TIME ZONE 'UTC') + INTERVAL '1 day') AT TIME ZONE 'UTC'"
    };
}

/// Lower bound of today's UTC day, evaluated once per statement snapshot.
pub const UTC_DAY_START_SQL: &str = utc_day_start_sql!();

/// Upper bound of today's UTC day (exclusive), evaluated on the SAME snapshot.
pub const UTC_DAY_END_SQL: &str = utc_day_end_sql!();

/// Milliseconds in one UTC day.
pub const DAY_MS: i64 = 86_400_000;

/// Half-open UTC day window `[start_ms, end_ms)` in Unix milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDayWindow {
    pub start_ms: i64,
    pub end_ms: i64,
}

impl UtcDayWindow {
    /// The UTC day containing `ts_ms`, using Euclidean division so pre-1970
    /// timestamps land on the correct day as well.
    pub fn containing(ts_ms: i64) -> Self {
        let day = ts_ms.div_euclid(DAY_MS);
        let start_ms = day * DAY_MS;
        Self {
            start_ms,
            end_ms: start_ms + DAY_MS,
        }
    }

    /// True iff `ts_ms` is inside `[start_ms, end_ms)` — midnight included,
    /// the next midnight excluded.
    pub fn contains(self, ts_ms: i64) -> bool {
        ts_ms >= self.start_ms && ts_ms < self.end_ms
    }

    /// The two SQL bound expressions this window corresponds to.
    pub fn sql_bounds(self) -> (&'static str, &'static str) {
        (UTC_DAY_START_SQL, UTC_DAY_END_SQL)
    }
}

/// A window-pair contract violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowViolation {
    /// The completeness query has no upper bound on its timestamp column.
    MissingUpperBound,
    /// The completeness query has a lower bound but no matching upper bound
    /// for the same column.
    UnpairedLowerBound,
    /// Completeness and sum use different UTC-day bound expressions.
    WindowDrift,
}

impl WindowViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowViolation::MissingUpperBound => "missing_upper_bound",
            WindowViolation::UnpairedLowerBound => "unpaired_lower_bound",
            WindowViolation::WindowDrift => "window_drift",
        }
    }
}

/// Check that one SQL statement bounds `column` by the shared half-open UTC
/// day window: `column >= START ... AND column < END`, in that order.
pub fn verify_sql_day_bounds(sql: &str, column: &str) -> Result<(), WindowViolation> {
    let lower = format!("{column} >= {UTC_DAY_START_SQL}");
    let upper = format!("{column} < {UTC_DAY_END_SQL}");
    let Some(lower_at) = sql.find(&lower) else {
        return Err(WindowViolation::WindowDrift);
    };
    let Some(upper_at) = sql.find(&upper) else {
        return Err(WindowViolation::MissingUpperBound);
    };
    if upper_at < lower_at {
        return Err(WindowViolation::UnpairedLowerBound);
    }
    Ok(())
}

/// Check that a completeness guard and the sum it guards use the SAME
/// half-open UTC-day bounds on their respective timestamp columns.
///
/// Called fail-closed by the risk oracle before it certifies a PnL figure.
pub fn verify_completeness_matches_sum(
    completeness_sql: &str,
    sum_sql: &str,
    completeness_column: &str,
    sum_column: &str,
) -> Result<(), WindowViolation> {
    verify_sql_day_bounds(completeness_sql, completeness_column)?;
    verify_sql_day_bounds(sum_sql, sum_column)?;
    if !completeness_sql.contains(UTC_DAY_START_SQL)
        || !completeness_sql.contains(UTC_DAY_END_SQL)
        || !sum_sql.contains(UTC_DAY_START_SQL)
        || !sum_sql.contains(UTC_DAY_END_SQL)
    {
        return Err(WindowViolation::WindowDrift);
    }
    Ok(())
}

/// True when a row's timestamp lies beyond today's upper bound and is
/// therefore correctly excluded from both completeness and sum.
pub fn is_future_dated_beyond(row_ts_ms: i64, window: UtcDayWindow) -> bool {
    row_ts_ms >= window.end_ms
}

// ---------------------------------------------------------------------------
// The three risk-oracle queries themselves, assembled from the ONE window.
// `claims.rs` executes these constants directly, so completeness and sum
// cannot drift apart in a later edit.
// ---------------------------------------------------------------------------

pub const SQL_DAILY_PNL_COMPLETE: &str = concat!(
    "SELECT NOT EXISTS (\n\
                                      SELECT 1 FROM positions p\n\
                                      WHERE ($1::uuid IS NULL OR p.organization_id = $1)\n\
                                        AND ($2::text IS NULL OR p.source = $2)\n\
                                        AND (\n\
                                            (p.closed_at >= ",
    utc_day_start_sql!(),
    "\n\
                                             AND p.closed_at < ",
    utc_day_end_sql!(),
    "\n\
                                             AND (p.realized_pnl_quote IS NULL OR\n\
                                                  p.opened_at < ",
    utc_day_start_sql!(),
    "))\n\
                                            OR\n\
                                            (p.status IN ('open','closing')\n\
                                             AND ((p.realized_at >= ",
    utc_day_start_sql!(),
    "\n\
                                                   AND p.realized_at < ",
    utc_day_end_sql!(),
    ")\n\
                                                  OR (p.realized_at IS NULL AND\n\
                                                      (p.realized_quote <> 0 OR COALESCE(p.realized_pnl_quote, 0) <> 0))))\n\
                                        )\n\
                                  ) AS complete"
);

pub const SQL_POLY_FILL_COMPLETE: &str = concat!(
    "SELECT NOT EXISTS (\n\
                                      SELECT 1 FROM poly_fills f\n\
                                      WHERE ($1::uuid IS NULL OR f.organization_id = $1)\n\
                                        AND f.ts >= ",
    utc_day_start_sql!(),
    "\n\
                                        AND f.ts < ",
    utc_day_end_sql!(),
    "\n\
                                        AND (f.position_id IS NULL OR NOT EXISTS (\n\
                                            SELECT 1 FROM positions p\n\
                                            WHERE p.organization_id = f.organization_id\n\
                                              AND p.id = f.position_id AND p.source = 'polymarket'\n\
                                              AND (f.side <> 'sell' OR\n\
                                                   (p.closed_at IS NOT NULL AND p.realized_pnl_quote IS NOT NULL))\n\
                                        ))\n\
                                  ) AS complete"
);

pub const SQL_REALIZED_TODAY: &str = concat!(
    "SELECT CASE WHEN COUNT(*) FILTER (WHERE realized_pnl_quote IS NULL) > 0\n\
                                         THEN NULL::double precision\n\
                                         ELSE COALESCE(SUM(realized_pnl_quote), 0)::double precision END AS pnl\n\
                                  FROM positions\n\
                                  WHERE closed_at IS NOT NULL\n\
                                    AND closed_at >= ",
    utc_day_start_sql!(),
    "\n\
                                    AND closed_at < ",
    utc_day_end_sql!(),
    "\n\
                                    AND ($1::uuid IS NULL OR organization_id = $1)\n\
                                    AND ($2::text IS NULL OR source = $2)"
);

/// Fail-closed check over the actual risk-oracle SQL constants: both
/// completeness guards and the realized-PnL sum must use the shared half-open
/// UTC-day bounds on their timestamp columns.
pub fn verify_claim_queries() -> Result<(), WindowViolation> {
    verify_completeness_matches_sum(
        SQL_DAILY_PNL_COMPLETE,
        SQL_REALIZED_TODAY,
        "p.closed_at",
        "closed_at",
    )?;
    verify_completeness_matches_sum(
        SQL_POLY_FILL_COMPLETE,
        SQL_REALIZED_TODAY,
        "f.ts",
        "closed_at",
    )?;
    verify_sql_day_bounds(SQL_DAILY_PNL_COMPLETE, "p.realized_at")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(col: &str) -> String {
        format!("SELECT 1 FROM t WHERE {col} >= {UTC_DAY_START_SQL} AND {col} < {UTC_DAY_END_SQL}")
    }

    #[test]
    fn half_open_window_includes_midnight_and_excludes_next_midnight() {
        let w = UtcDayWindow::containing(DAY_MS + 1234);
        assert_eq!(w.start_ms, DAY_MS);
        assert_eq!(w.end_ms, 2 * DAY_MS);
        assert!(w.contains(DAY_MS));
        assert!(w.contains(2 * DAY_MS - 1));
        assert!(!w.contains(2 * DAY_MS));
        assert!(!w.contains(DAY_MS - 1));
        assert_eq!(w.sql_bounds(), (UTC_DAY_START_SQL, UTC_DAY_END_SQL));
    }

    #[test]
    fn pre_epoch_timestamps_use_euclidean_day_bounds() {
        let w = UtcDayWindow::containing(-1);
        assert_eq!(w.start_ms, -DAY_MS);
        assert_eq!(w.end_ms, 0);
        assert!(w.contains(-1));
        assert!(!w.contains(0));
    }

    #[test]
    fn future_dated_rows_are_excluded() {
        let w = UtcDayWindow::containing(0);
        assert!(!is_future_dated_beyond(DAY_MS - 1, w));
        assert!(is_future_dated_beyond(DAY_MS, w));
        assert!(is_future_dated_beyond(DAY_MS + 99_999, w));
    }

    #[test]
    fn matching_completeness_and_sum_pass() {
        assert_eq!(
            verify_completeness_matches_sum(
                &sql("f.ts"),
                &sql("p.closed_at"),
                "f.ts",
                "p.closed_at"
            ),
            Ok(())
        );
    }

    #[test]
    fn upper_bound_removal_fails_closed() {
        let unbounded = format!("SELECT 1 FROM poly_fills WHERE f.ts >= {UTC_DAY_START_SQL}");
        assert_eq!(
            verify_sql_day_bounds(&unbounded, "f.ts"),
            Err(WindowViolation::MissingUpperBound)
        );
        assert_eq!(
            verify_completeness_matches_sum(&unbounded, &sql("p.closed_at"), "f.ts", "p.closed_at"),
            Err(WindowViolation::MissingUpperBound)
        );
    }

    #[test]
    fn different_window_expression_fails_closed() {
        let other_window =
            "SELECT 1 FROM t WHERE f.ts >= now() - INTERVAL '1 day' AND f.ts < now()";
        assert_eq!(
            verify_sql_day_bounds(other_window, "f.ts"),
            Err(WindowViolation::WindowDrift)
        );
        assert_eq!(
            verify_completeness_matches_sum(&sql("f.ts"), other_window, "f.ts", "f.ts"),
            Err(WindowViolation::WindowDrift)
        );
    }

    #[test]
    fn upper_bound_before_lower_bound_is_unpaired() {
        let out_of_order = format!(
            "SELECT 1 FROM t WHERE f.ts < {UTC_DAY_END_SQL} AND f.ts >= {UTC_DAY_START_SQL}"
        );
        assert_eq!(
            verify_sql_day_bounds(&out_of_order, "f.ts"),
            Err(WindowViolation::UnpairedLowerBound)
        );
    }

    #[test]
    fn the_risk_oracle_queries_share_one_utc_day_window() {
        assert_eq!(verify_claim_queries(), Ok(()));
        assert!(SQL_POLY_FILL_COMPLETE.contains("f.ts >= "));
        assert!(SQL_POLY_FILL_COMPLETE.contains("f.ts < "));
        assert!(SQL_REALIZED_TODAY.contains("closed_at < "));
    }

    #[test]
    fn violation_labels_are_stable() {
        assert_eq!(
            WindowViolation::MissingUpperBound.as_str(),
            "missing_upper_bound"
        );
        assert_eq!(
            WindowViolation::UnpairedLowerBound.as_str(),
            "unpaired_lower_bound"
        );
        assert_eq!(WindowViolation::WindowDrift.as_str(), "window_drift");
    }
}

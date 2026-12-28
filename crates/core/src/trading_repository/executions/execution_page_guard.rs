//! Honest bounded pages for tenant execution reads (`docs/KNOWN-LIMITATIONS.md` #28).
//!
//! `GET /api/tenant/executions` used `LIMIT 1000` (and `list_for_order` used
//! `LIMIT 500`) and returned a bare `{"items": rows}` with no truncation
//! signal, so a busy tenant silently received a partial execution log as if
//! it were complete. This std-only guard pins the replacement contract:
//!
//! * Repository checked APIs request `probe_limit(cap) = cap + 1` rows and
//!   pass them through `classify_bounded_page` (shared with reporting #28).
//! * Caller-supplied `limit` is validated, never silently clamped: `<= 0`,
//!   non-numeric, or `> MAX_EXECUTION_READ_LIMIT` is rejected.
//! * Every API response includes explicit `"truncated"` and `"complete"`
//!   flags derived from the checked page; a truncated page is never labelled
//!   complete.

use std::fmt;

/// Default page size when the caller omits `limit`.
pub const DEFAULT_EXECUTION_PAGE_LIMIT: usize = 1_000;
/// Maximum page size the repository and API will honour.
pub const MAX_EXECUTION_READ_LIMIT: usize = 10_000;
/// Legacy order-scoped execution page cap.
pub const ORDER_EXECUTION_CAP: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionPageViolation {
    /// Caller passed `0`, a negative number, or garbage.
    InvalidLimit,
    /// Caller asked for more than [`MAX_EXECUTION_READ_LIMIT`].
    LimitExceedsMax,
    /// A truncated page was presented as a complete result.
    TruncatedClaimedComplete,
    /// A required repository/API source contract needle is absent.
    MissingContract(&'static str),
}

impl fmt::Display for ExecutionPageViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit => f.write_str("execution page limit must be a positive integer"),
            Self::LimitExceedsMax => write!(
                f,
                "execution page limit exceeds maximum {MAX_EXECUTION_READ_LIMIT}"
            ),
            Self::TruncatedClaimedComplete => {
                f.write_str("truncated execution page must not be reported as complete")
            }
            Self::MissingContract(needle) => {
                write!(f, "execution bounded-read contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for ExecutionPageViolation {}

/// Validate an optional caller limit without silent clamping.
pub fn parse_execution_limit(
    raw: Option<&str>,
    default: usize,
    max: usize,
) -> Result<usize, ExecutionPageViolation> {
    let Some(text) = raw else {
        return if default == 0 || default > max {
            Err(ExecutionPageViolation::InvalidLimit)
        } else {
            Ok(default)
        };
    };
    let value: usize = text
        .trim()
        .parse()
        .map_err(|_| ExecutionPageViolation::InvalidLimit)?;
    if value == 0 {
        return Err(ExecutionPageViolation::InvalidLimit);
    }
    if value > max {
        return Err(ExecutionPageViolation::LimitExceedsMax);
    }
    Ok(value)
}

/// Fail-closed honesty check for a response built from a checked page.
pub fn verify_response_completeness(
    truncated: bool,
    claims_complete: bool,
) -> Result<(), ExecutionPageViolation> {
    if truncated && claims_complete {
        return Err(ExecutionPageViolation::TruncatedClaimedComplete);
    }
    Ok(())
}

/// Verify the repository exposes checked, `cap + 1` probe-backed reads for
/// both order-scoped and time-window execution queries.
pub fn verify_execution_read_source(source: &str) -> Result<(), ExecutionPageViolation> {
    for needle in [
        "pub async fn list_for_order_checked(",
        "pub async fn list_between_checked(",
        "probe_limit(",
        "classify_bounded_page(",
        "LIMIT $3",
        "LIMIT $4",
        "assert_rows_org(",
    ] {
        if !source.contains(needle) {
            return Err(ExecutionPageViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// Verify the API handler validates `limit` and publishes truncation instead
/// of returning a bare `"items": rows` payload.
pub fn verify_executions_api_source(source: &str) -> Result<(), ExecutionPageViolation> {
    for needle in [
        "parse_execution_limit(",
        "list_for_order_checked(",
        "list_between_checked(",
        "\"truncated\": page.truncated",
        "\"complete\": page.is_complete()",
        "\"limit\": page.limit",
    ] {
        if !source.contains(needle) {
            return Err(ExecutionPageViolation::MissingContract(needle));
        }
    }
    if source.contains("\"items\": rows") {
        return Err(ExecutionPageViolation::MissingContract(
            "bare items payload without truncation",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_execution_read_source_uses_checked_probes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_repository/executions/read.rs"
        ))
        .expect("executions/read.rs readable");
        assert_eq!(verify_execution_read_source(&src), Ok(()));
    }

    #[test]
    fn production_executions_api_source_is_honest() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/trading_data_plane/executions.rs"
        ))
        .expect("executions.rs readable");
        assert_eq!(verify_executions_api_source(&src), Ok(()));
    }

    #[test]
    fn caller_limit_never_silently_clamps() {
        assert_eq!(parse_execution_limit(None, 1_000, 10_000), Ok(1_000));
        assert_eq!(parse_execution_limit(Some("500"), 1_000, 10_000), Ok(500));
        assert_eq!(
            parse_execution_limit(Some("10001"), 1_000, 10_000),
            Err(ExecutionPageViolation::LimitExceedsMax)
        );
        assert_eq!(
            parse_execution_limit(Some("0"), 1_000, 10_000),
            Err(ExecutionPageViolation::InvalidLimit)
        );
        assert_eq!(
            parse_execution_limit(Some("-5"), 1_000, 10_000),
            Err(ExecutionPageViolation::InvalidLimit)
        );
        assert_eq!(
            parse_execution_limit(Some("abc"), 1_000, 10_000),
            Err(ExecutionPageViolation::InvalidLimit)
        );
    }

    #[test]
    fn truncated_page_cannot_claim_completion() {
        assert_eq!(verify_response_completeness(false, true), Ok(()));
        assert_eq!(verify_response_completeness(true, false), Ok(()));
        assert_eq!(
            verify_response_completeness(true, true),
            Err(ExecutionPageViolation::TruncatedClaimedComplete)
        );
    }

    #[test]
    fn bare_items_response_fails_closed() {
        let bad = "Json(json!({ \"organization_id\": org.to_string(), \"items\": rows }))";
        assert_eq!(
            verify_executions_api_source(bad),
            Err(ExecutionPageViolation::MissingContract(
                "parse_execution_limit("
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(ExecutionPageViolation::TruncatedClaimedComplete
            .to_string()
            .contains("complete"));
        assert!(ExecutionPageViolation::LimitExceedsMax
            .to_string()
            .contains("10000"));
    }
}

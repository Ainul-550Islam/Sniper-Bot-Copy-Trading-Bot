//! Bounded keyset pagination for the operator broadcast-reservation sweep
//! (`docs/KNOWN-LIMITATIONS.md` #24 / #78 follow-up).
//!
//! The repository (`BroadcastReservationRepo::ambiguous_page`) and service
//! (`ReservationSweepService::scan_from`) already return `has_more` /
//! `truncated`, `total_remaining` and `next_cursor` so an operator can walk
//! every ambiguous claim newest-lapse first. The HTTP read previously still
//! called `.scan(limit)` with a bare `LimitQuery`, silently hiding the
//! truncation signal from operators. This std-only guard pins the full
//! HTTP → service → repository cursor chain at startup and owns the strict
//! cursor parser so malformed cursors fail closed.

use chrono::{DateTime, Utc};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepCursorError {
    InvalidJson,
    MissingLeaseUntil,
    InvalidTimestamp,
    MissingTradeKey,
    UnexpectedField,
}

impl fmt::Display for SweepCursorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::InvalidJson => "cursor must be a JSON object",
            Self::MissingLeaseUntil => "cursor needs lease_until (RFC3339)",
            Self::InvalidTimestamp => "cursor lease_until must be RFC3339",
            Self::MissingTradeKey => "cursor needs a non-blank trade_key",
            Self::UnexpectedField => "cursor has unexpected fields",
        };
        f.write_str(text)
    }
}

impl std::error::Error for SweepCursorError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepCursor {
    pub lease_until: DateTime<Utc>,
    pub trade_key: String,
}

/// Parse the JSON cursor emitted by `ReservationSweep::next_cursor`.
/// Absent/blank means the first page; anything malformed fails closed.
pub fn parse_cursor(raw: Option<&str>) -> Result<Option<SweepCursor>, SweepCursorError> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|_| SweepCursorError::InvalidJson)?;
    let obj = value.as_object().ok_or(SweepCursorError::InvalidJson)?;
    if obj.len() != 2 || !obj.contains_key("lease_until") || !obj.contains_key("trade_key") {
        return Err(SweepCursorError::UnexpectedField);
    }
    let lease_str = obj
        .get("lease_until")
        .and_then(|v| v.as_str())
        .ok_or(SweepCursorError::MissingLeaseUntil)?;
    let lease_until = DateTime::parse_from_rfc3339(lease_str.trim())
        .map_err(|_| SweepCursorError::InvalidTimestamp)?
        .with_timezone(&Utc);
    let trade_key = obj
        .get("trade_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if trade_key.is_empty() {
        return Err(SweepCursorError::MissingTradeKey);
    }
    Ok(Some(SweepCursor {
        lease_until,
        trade_key,
    }))
}

/// The handler's page-size ceiling matches the repository's `limit.clamp(1, 1000)`.
pub fn clamp_limit(limit: Option<usize>) -> i64 {
    i64::try_from(limit.unwrap_or(100).clamp(1, 1000)).expect("clamped to 1000")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepCursorViolation {
    MissingContract(&'static str),
    TruncatedReadWithoutCursor,
    MissingStartupAssert,
}

impl fmt::Display for SweepCursorViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "reservation sweep cursor contract missing: {needle}")
            }
            Self::TruncatedReadWithoutCursor => {
                f.write_str("operator sweep read uses uncursored .scan(limit)")
            }
            Self::MissingStartupAssert => {
                f.write_str("reservation sweep cursor guard is not asserted at startup")
            }
        }
    }
}

impl std::error::Error for SweepCursorViolation {}

/// Brace-balanced body of `async fn <name>(...) { ... }`.
fn fn_body<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("fn {name}(");
    let start = src.find(&needle)?;
    let open = src[start..].find('{')? + start;
    let bytes = src.as_bytes();
    let mut i = open;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[open..=i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn verify_reservation_sweep_http_source(
    api_src: &str,
    recon_src: &str,
    repo_src: &str,
    main_src: &str,
) -> Result<(), SweepCursorViolation> {
    for needle in [
        "struct ReservationSweepQuery {",
        "Query(q): Query<ReservationSweepQuery>",
        "clamp_limit(q.limit)",
        "parse_cursor(q.cursor.as_deref())",
    ] {
        if !api_src.contains(needle) {
            return Err(SweepCursorViolation::MissingContract(needle));
        }
    }
    if let Some(body) = fn_body(api_src, "accounting_reservation_sweep") {
        if !body.contains(".scan_from(limit, cursor)") || body.contains(".scan(limit)") {
            return Err(SweepCursorViolation::TruncatedReadWithoutCursor);
        }
    } else {
        return Err(SweepCursorViolation::MissingContract(
            "async fn accounting_reservation_sweep(",
        ));
    }
    for needle in [
        "pub struct ReservationSweep {",
        "pub truncated: bool,",
        "pub total_remaining: i64,",
        "pub next_cursor: Option<serde_json::Value>,",
        "pub async fn scan_from(",
    ] {
        if !recon_src.contains(needle) {
            return Err(SweepCursorViolation::MissingContract(needle));
        }
    }
    for needle in [
        "pub async fn ambiguous_page(",
        "pub has_more: bool,",
        "pub total_remaining: i64,",
        "pub next_cursor:",
        "ORDER BY lease_until DESC, trade_key DESC",
    ] {
        if !repo_src.contains(needle) {
            return Err(SweepCursorViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_reservation_sweep_http_source(") {
        return Err(SweepCursorViolation::MissingStartupAssert);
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

    fn production() -> Result<(), SweepCursorViolation> {
        verify_reservation_sweep_http_source(
            &root("api.rs"),
            &root("recon.rs"),
            &root("../../core/src/db/repo.rs"),
            &root("main.rs"),
        )
    }

    #[test]
    fn production_cursor_chain_passes() {
        assert_eq!(production(), Ok(()));
    }

    #[test]
    fn cursor_round_trips_from_sweep_json_shape() {
        let ts = "2026-12-22T10:11:12.123456Z";
        let raw = format!(r#"{{"lease_until":"{ts}","trade_key":"ord-1"}}"#);
        let parsed = parse_cursor(Some(&raw)).unwrap().unwrap();
        assert_eq!(parsed.trade_key, "ord-1");
        assert_eq!(
            parsed.lease_until,
            DateTime::parse_from_rfc3339(ts)
                .unwrap()
                .with_timezone(&Utc)
        );
        assert_eq!(parse_cursor(None), Ok(None));
        assert_eq!(parse_cursor(Some("  ")), Ok(None));
    }

    #[test]
    fn malformed_cursors_fail_closed() {
        assert_eq!(
            parse_cursor(Some("not-json")),
            Err(SweepCursorError::InvalidJson)
        );
        assert_eq!(parse_cursor(Some("[]")), Err(SweepCursorError::InvalidJson));
        assert_eq!(
            parse_cursor(Some(r#"{"trade_key":"k"}"#)),
            Err(SweepCursorError::UnexpectedField)
        );
        assert_eq!(
            parse_cursor(Some(r#"{"lease_until":"yesterday","trade_key":"k"}"#)),
            Err(SweepCursorError::InvalidTimestamp)
        );
        assert_eq!(
            parse_cursor(Some(
                r#"{"lease_until":"2026-12-22T00:00:00Z","trade_key":"  "}"#
            )),
            Err(SweepCursorError::MissingTradeKey)
        );
        assert_eq!(
            parse_cursor(Some(
                r#"{"lease_until":"2026-12-22T00:00:00Z","trade_key":"k","extra":1}"#
            )),
            Err(SweepCursorError::UnexpectedField)
        );
    }

    #[test]
    fn limit_is_bounded() {
        assert_eq!(clamp_limit(None), 100);
        assert_eq!(clamp_limit(Some(0)), 1);
        assert_eq!(clamp_limit(Some(250)), 250);
        assert_eq!(clamp_limit(Some(999_999)), 1000);
    }

    #[test]
    fn reverting_to_uncursored_scan_fails_closed() {
        let bad_api = root("api.rs").replace(".scan_from(limit, cursor)", ".scan(limit)");
        assert_eq!(
            verify_reservation_sweep_http_source(
                &bad_api,
                &root("recon.rs"),
                &root("../../core/src/db/repo.rs"),
                &root("main.rs")
            ),
            Err(SweepCursorViolation::TruncatedReadWithoutCursor)
        );
    }

    #[test]
    fn dropping_cursor_or_startup_assert_fails_closed() {
        let bad_api = root("api.rs").replace("parse_cursor(q.cursor.as_deref())", "");
        assert_eq!(
            verify_reservation_sweep_http_source(
                &bad_api,
                &root("recon.rs"),
                &root("../../core/src/db/repo.rs"),
                &root("main.rs")
            ),
            Err(SweepCursorViolation::MissingContract(
                "parse_cursor(q.cursor.as_deref())"
            ))
        );
        let bad_main = root("main.rs").replace("verify_reservation_sweep_http_source(", "");
        assert_eq!(
            verify_reservation_sweep_http_source(
                &root("api.rs"),
                &root("recon.rs"),
                &root("../../core/src/db/repo.rs"),
                &bad_main
            ),
            Err(SweepCursorViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(SweepCursorViolation::TruncatedReadWithoutCursor
            .to_string()
            .contains("cursor"));
        assert!(SweepCursorError::InvalidTimestamp
            .to_string()
            .contains("RFC3339"));
    }
}

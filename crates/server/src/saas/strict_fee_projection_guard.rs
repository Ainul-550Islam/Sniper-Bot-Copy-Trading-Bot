//! Guard for the #49 strict fee-projection reporting caller.
//!
//! `TenantFeeProjectionStore::totals_by_surface_strict` existed but had no
//! production reporting caller: every operator revenue view used the
//! permissive ledger/permissive projection reads. This `std`-only guard pins
//! the operator-only `/api/saas/fee-projections/strict` reporting caller so
//! it ALWAYS uses the single-snapshot strict read, never falls back to
//! `totals_by_surface`, maps `unlinked_fee_projection` to a 409 refusal, and
//! labels its output as a projection (not settled revenue or cash receipts).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictProjectionReportViolation {
    /// A required reporting-caller contract is missing.
    MissingContract(&'static str),
    /// A forbidden permissive/ambiguous path reappeared.
    ForbiddenContract(&'static str),
}

impl std::fmt::Display for StrictProjectionReportViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "strict fee projection report missing: {needle}")
            }
            Self::ForbiddenContract(needle) => {
                write!(f, "strict fee projection report violated: {needle}")
            }
        }
    }
}

impl std::error::Error for StrictProjectionReportViolation {}

/// How the strict projection report turns a repository error into a response.
/// No variant ever publishes figures: a strict scope with an unlinked row is
/// a 409 refusal, and every other repository failure is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictReportErrorPolicy {
    /// `Conflict("unlinked_fee_projection")` → HTTP 409 refusal.
    ConflictUnlinked,
    /// `Storage(_)` → HTTP 503 storage_error.
    StorageUnavailable,
    /// `Validation(_)` → HTTP 400 invalid_asset (handler validates first).
    ValidationRejected,
    /// Any other error kind → HTTP 503, never a partial report.
    NeverPublish,
}

/// Classify a closed `RepositoryError::as_str()` label for strict reporting.
pub fn classify_strict_report_error(kind: &str) -> StrictReportErrorPolicy {
    match kind {
        "conflict" => StrictReportErrorPolicy::ConflictUnlinked,
        "storage" => StrictReportErrorPolicy::StorageUnavailable,
        "validation" => StrictReportErrorPolicy::ValidationRejected,
        _ => StrictReportErrorPolicy::NeverPublish,
    }
}

/// Pin the strict projection reporting caller, the strict repository read,
/// and the fail-closed startup assertion.
pub fn verify_strict_projection_report_source(
    report_src: &str,
    auth_src: &str,
    fee_src: &str,
    main_src: &str,
) -> Result<(), StrictProjectionReportViolation> {
    for needle in [
        "\"/api/saas/fee-projections/strict\"",
        "operator_context(&state, &headers, &q)",
        "TenantFeeProjectionStore::new(db).with_strict_intent_link()",
        ".totals_by_surface_strict(&TradingQueryScope::new(org), mode, &asset)",
        "classify_strict_report_error(e.as_str())",
        "StrictReportErrorPolicy::ConflictUnlinked",
        "StatusCode::CONFLICT",
        "\"unlinked_fee_projection\"",
        "\"evidence\": \"projection_only_not_settlement\"",
        "\"strict_intent_link\": true",
        "\"fee_micros\": r.1.to_string()",
    ] {
        if !report_src.contains(needle) {
            return Err(StrictProjectionReportViolation::MissingContract(needle));
        }
    }
    for forbidden in [".totals_by_surface(", "unwrap_or_default()"] {
        if report_src.contains(forbidden) {
            return Err(StrictProjectionReportViolation::ForbiddenContract(
                forbidden,
            ));
        }
    }
    for needle in [
        "pub async fn totals_by_surface_strict(",
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
        "SQL_COUNT_UNLINKED_PROJECTIONS",
        "RepositoryError::Conflict(\"unlinked_fee_projection\")",
    ] {
        if !fee_src.contains(needle) {
            return Err(StrictProjectionReportViolation::MissingContract(needle));
        }
    }
    if !auth_src.contains("is_platform_scope()") {
        return Err(StrictProjectionReportViolation::MissingContract(
            "is_platform_scope()",
        ));
    }
    if !main_src.contains("verify_strict_projection_report_source(") {
        return Err(StrictProjectionReportViolation::MissingContract(
            "verify_strict_projection_report_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn main_src() -> String {
        std::fs::read_to_string(format!("{}/src/main.rs", env!("CARGO_MANIFEST_DIR")))
            .expect("main.rs readable")
    }

    fn auth_src() -> String {
        src("src/saas/platform_revenue.rs")
    }

    fn verify_with(report: &str, fee: &str) -> Result<(), StrictProjectionReportViolation> {
        verify_strict_projection_report_source(report, &auth_src(), fee, &main_src())
    }

    #[test]
    fn production_strict_report_wiring_holds() {
        assert_eq!(
            verify_with(
                &src("src/saas/strict_fee_projection_report.rs"),
                &src("../core/src/trading_repository/platform_fee.rs"),
            ),
            Ok(())
        );
    }

    #[test]
    fn permissive_projection_fallback_is_refused() {
        let bad = format!(
            "{}\nlet _ = store.totals_by_surface(&scope, mode, &asset).await;",
            src("src/saas/strict_fee_projection_report.rs")
        );
        assert_eq!(
            verify_with(&bad, &src("../core/src/trading_repository/platform_fee.rs")),
            Err(StrictProjectionReportViolation::ForbiddenContract(
                ".totals_by_surface("
            ))
        );
    }

    #[test]
    fn strict_reader_call_is_required() {
        let bad = src("src/saas/strict_fee_projection_report.rs").replace(
            ".totals_by_surface_strict(&TradingQueryScope::new(org), mode, &asset)",
            "",
        );
        assert_eq!(
            verify_with(&bad, &src("../core/src/trading_repository/platform_fee.rs")),
            Err(StrictProjectionReportViolation::MissingContract(
                ".totals_by_surface_strict(&TradingQueryScope::new(org), mode, &asset)"
            ))
        );
    }

    #[test]
    fn strict_intent_link_policy_is_required() {
        let bad = src("src/saas/strict_fee_projection_report.rs")
            .replace(".with_strict_intent_link()", "");
        assert!(matches!(
            verify_with(&bad, &src("../core/src/trading_repository/platform_fee.rs")),
            Err(StrictProjectionReportViolation::MissingContract(_))
        ));
    }

    #[test]
    fn operator_only_authorization_is_required() {
        let bad = auth_src().replace("is_platform_scope()", "");
        assert_eq!(
            verify_strict_projection_report_source(
                &src("src/saas/strict_fee_projection_report.rs"),
                &bad,
                &src("../core/src/trading_repository/platform_fee.rs"),
                &main_src(),
            ),
            Err(StrictProjectionReportViolation::MissingContract(
                "is_platform_scope()"
            ))
        );
    }

    #[test]
    fn conflict_refusal_mapping_is_required() {
        let bad =
            src("src/saas/strict_fee_projection_report.rs").replace("StatusCode::CONFLICT", "");
        assert_eq!(
            verify_with(&bad, &src("../core/src/trading_repository/platform_fee.rs")),
            Err(StrictProjectionReportViolation::MissingContract(
                "StatusCode::CONFLICT"
            ))
        );
    }

    #[test]
    fn projection_not_settlement_honesty_label_is_required() {
        let bad = src("src/saas/strict_fee_projection_report.rs")
            .replace("\"evidence\": \"projection_only_not_settlement\"", "");
        assert_eq!(
            verify_with(&bad, &src("../core/src/trading_repository/platform_fee.rs")),
            Err(StrictProjectionReportViolation::MissingContract(
                "\"evidence\": \"projection_only_not_settlement\""
            ))
        );
    }

    #[test]
    fn split_snapshot_repository_read_is_refused() {
        let bad = src("../core/src/trading_repository/platform_fee.rs").replace(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "",
        );
        assert_eq!(
            verify_with(&src("src/saas/strict_fee_projection_report.rs"), &bad),
            Err(StrictProjectionReportViolation::MissingContract(
                "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"
            ))
        );
    }

    #[test]
    fn startup_assert_is_required() {
        let bad = main_src().replace("verify_strict_projection_report_source(", "");
        assert_eq!(
            verify_strict_projection_report_source(
                &src("src/saas/strict_fee_projection_report.rs"),
                &auth_src(),
                &src("../core/src/trading_repository/platform_fee.rs"),
                &bad,
            ),
            Err(StrictProjectionReportViolation::MissingContract(
                "verify_strict_projection_report_source("
            ))
        );
    }

    #[test]
    fn unlinked_conflict_never_publishes_figures() {
        assert_eq!(
            classify_strict_report_error("conflict"),
            StrictReportErrorPolicy::ConflictUnlinked
        );
        assert_eq!(
            classify_strict_report_error("storage"),
            StrictReportErrorPolicy::StorageUnavailable
        );
        assert_eq!(
            classify_strict_report_error("validation"),
            StrictReportErrorPolicy::ValidationRejected
        );
    }

    #[test]
    fn every_other_error_kind_fails_closed() {
        for kind in ["tenant_mismatch", "not_found", "stale_write", "", "unknown"] {
            assert_eq!(
                classify_strict_report_error(kind),
                StrictReportErrorPolicy::NeverPublish,
                "{kind}"
            );
        }
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(StrictProjectionReportViolation::MissingContract("x")
            .to_string()
            .contains("strict fee projection report missing"));
        assert!(StrictProjectionReportViolation::ForbiddenContract("x")
            .to_string()
            .contains("violated"));
    }
}

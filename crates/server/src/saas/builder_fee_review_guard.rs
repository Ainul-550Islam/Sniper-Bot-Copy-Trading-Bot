//! Guard for the #48 operator builder-fee review reporting surface.
//!
//! `module_polymarket::builder_fee_revenue_gate::aggregate_verified_observed_fees`
//! refuses the WHOLE total when any fill is missing an observation, has
//! unverified rounding, mismatches, an empty/duplicate id or overflows. This
//! `std`-only guard pins an operator-only reporting caller over that gate so
//! no partial or estimated builder fee can be published as revenue, and no
//! comparison is ever labelled a settled payout.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderFeeReviewViolation {
    /// A required reporting-caller contract is missing.
    MissingContract(&'static str),
    /// A forbidden settlement/fabrication path reappeared.
    ForbiddenContract(&'static str),
}

impl std::fmt::Display for BuilderFeeReviewViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "builder fee review report missing: {needle}")
            }
            Self::ForbiddenContract(needle) => {
                write!(f, "builder fee review report violated: {needle}")
            }
        }
    }
}

impl std::error::Error for BuilderFeeReviewViolation {}

/// Response policy for the closed `AggregationDeny::as_str()` vocabulary.
/// No variant publishes a partial or estimated revenue figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderReviewHttpPolicy {
    /// Any `AggregationDeny` → HTTP 409 whole-total refusal.
    ConflictRefusal,
    /// Invalid operator-supplied fill set (`PolyError::invalid`) → HTTP 422.
    InvalidFillSet,
    /// Unknown label → HTTP 503, never a partial report.
    NeverPublish,
}

/// Classify an observed-fee aggregation denial for the reporting caller.
pub fn classify_builder_review_deny(kind: &str) -> BuilderReviewHttpPolicy {
    match kind {
        "empty_fill_id"
        | "duplicate_fill_id"
        | "missing_observation"
        | "unverified_rounding"
        | "mismatch"
        | "overflow" => BuilderReviewHttpPolicy::ConflictRefusal,
        "invalid_fill_set" => BuilderReviewHttpPolicy::InvalidFillSet,
        _ => BuilderReviewHttpPolicy::NeverPublish,
    }
}

/// Pin the whole #48 reporting wire: operator-only authorization, real gate
/// decisions + aggregation, honest review-only labelling, no settlement claim.
pub fn verify_builder_fee_review_source(
    report_src: &str,
    auth_src: &str,
    gate_src: &str,
    reconcile_src: &str,
    main_src: &str,
) -> Result<(), BuilderFeeReviewViolation> {
    for needle in [
        "\"/api/saas/builder-fee-review\"",
        "operator_org(&state, &headers, &q)",
        "builder_fill_revenue_decisions(&fills)",
        "aggregate_verified_observed_fees(&items)",
        "classify_builder_review_deny(deny.as_str())",
        "BuilderReviewHttpPolicy::ConflictRefusal",
        "StatusCode::CONFLICT",
        "is_settlement_proof(",
        "\"evidence\": \"review_only_not_settled_payout\"",
        "\"settled\": false",
        "\"review_eligible_fee_micros\": total.to_string()",
    ] {
        if !report_src.contains(needle) {
            return Err(BuilderFeeReviewViolation::MissingContract(needle));
        }
    }
    for forbidden in [
        "RevenueEvidence::SettledPayout",
        "\"settled_payout\"",
        "unwrap_or_default()",
    ] {
        if report_src.contains(forbidden) {
            return Err(BuilderFeeReviewViolation::ForbiddenContract(forbidden));
        }
    }
    if !auth_src.contains("is_platform_scope()") {
        return Err(BuilderFeeReviewViolation::MissingContract(
            "is_platform_scope()",
        ));
    }
    for needle in [
        "pub fn aggregate_verified_observed_fees(",
        "pub fn is_settlement_proof(",
        "AggregationDeny::Overflow",
    ] {
        if !gate_src.contains(needle) {
            return Err(BuilderFeeReviewViolation::MissingContract(needle));
        }
    }
    if !reconcile_src.contains("pub fn builder_fill_revenue_decisions(") {
        return Err(BuilderFeeReviewViolation::MissingContract(
            "pub fn builder_fill_revenue_decisions(",
        ));
    }
    if !main_src.contains("verify_builder_fee_review_source(") {
        return Err(BuilderFeeReviewViolation::MissingContract(
            "verify_builder_fee_review_source(",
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
        src("src/main.rs")
    }

    fn auth_src() -> String {
        src("src/saas/platform_revenue.rs")
    }

    fn gate_src() -> String {
        src("../module-polymarket/src/builder_fee_revenue_gate.rs")
    }

    fn reconcile_src() -> String {
        src("../module-polymarket/src/reconcile.rs")
    }

    fn verify_with(report: &str) -> Result<(), BuilderFeeReviewViolation> {
        verify_builder_fee_review_source(
            report,
            &auth_src(),
            &gate_src(),
            &reconcile_src(),
            &main_src(),
        )
    }

    #[test]
    fn production_builder_fee_review_wiring_holds() {
        assert_eq!(
            verify_with(&src("src/saas/builder_fee_review_report.rs")),
            Ok(())
        );
    }

    #[test]
    fn gate_aggregation_call_is_required() {
        let bad = src("src/saas/builder_fee_review_report.rs")
            .replace("aggregate_verified_observed_fees(&items)", "");
        assert_eq!(
            verify_with(&bad),
            Err(BuilderFeeReviewViolation::MissingContract(
                "aggregate_verified_observed_fees(&items)"
            ))
        );
    }

    #[test]
    fn decision_chain_call_is_required() {
        let bad = src("src/saas/builder_fee_review_report.rs")
            .replace("builder_fill_revenue_decisions(&fills)", "");
        assert_eq!(
            verify_with(&bad),
            Err(BuilderFeeReviewViolation::MissingContract(
                "builder_fill_revenue_decisions(&fills)"
            ))
        );
    }

    #[test]
    fn settlement_claim_is_refused() {
        let bad = format!(
            "{}\nlet _ = RevenueEvidence::SettledPayout;",
            src("src/saas/builder_fee_review_report.rs")
        );
        assert_eq!(
            verify_with(&bad),
            Err(BuilderFeeReviewViolation::ForbiddenContract(
                "RevenueEvidence::SettledPayout"
            ))
        );
    }

    #[test]
    fn honesty_label_and_false_settled_flag_are_required() {
        let bad = src("src/saas/builder_fee_review_report.rs")
            .replace("\"settled\": false", "\"settled\": true");
        assert_eq!(
            verify_with(&bad),
            Err(BuilderFeeReviewViolation::MissingContract(
                "\"settled\": false"
            ))
        );
    }

    #[test]
    fn whole_total_conflict_refusal_is_required() {
        let bad = src("src/saas/builder_fee_review_report.rs").replace("StatusCode::CONFLICT", "");
        assert_eq!(
            verify_with(&bad),
            Err(BuilderFeeReviewViolation::MissingContract(
                "StatusCode::CONFLICT"
            ))
        );
    }

    #[test]
    fn operator_only_authorization_is_required() {
        let bad = auth_src().replace("is_platform_scope()", "");
        assert_eq!(
            verify_builder_fee_review_source(
                &src("src/saas/builder_fee_review_report.rs"),
                &bad,
                &gate_src(),
                &reconcile_src(),
                &main_src(),
            ),
            Err(BuilderFeeReviewViolation::MissingContract(
                "is_platform_scope()"
            ))
        );
    }

    #[test]
    fn upstream_gate_must_still_refuse_overflow() {
        let bad = gate_src().replace("AggregationDeny::Overflow", "");
        assert_eq!(
            verify_builder_fee_review_source(
                &src("src/saas/builder_fee_review_report.rs"),
                &auth_src(),
                &bad,
                &reconcile_src(),
                &main_src(),
            ),
            Err(BuilderFeeReviewViolation::MissingContract(
                "AggregationDeny::Overflow"
            ))
        );
    }

    #[test]
    fn startup_assert_is_required() {
        let bad = main_src().replace("verify_builder_fee_review_source(", "");
        assert_eq!(
            verify_builder_fee_review_source(
                &src("src/saas/builder_fee_review_report.rs"),
                &auth_src(),
                &gate_src(),
                &reconcile_src(),
                &bad,
            ),
            Err(BuilderFeeReviewViolation::MissingContract(
                "verify_builder_fee_review_source("
            ))
        );
    }

    #[test]
    fn every_aggregation_denial_refuses_the_whole_total() {
        for kind in [
            "empty_fill_id",
            "duplicate_fill_id",
            "missing_observation",
            "unverified_rounding",
            "mismatch",
            "overflow",
        ] {
            assert_eq!(
                classify_builder_review_deny(kind),
                BuilderReviewHttpPolicy::ConflictRefusal,
                "{kind}"
            );
        }
        assert_eq!(
            classify_builder_review_deny("invalid_fill_set"),
            BuilderReviewHttpPolicy::InvalidFillSet
        );
    }

    #[test]
    fn unknown_denial_kinds_fail_closed() {
        for kind in ["", "unknown", "tenant_mismatch", "storage"] {
            assert_eq!(
                classify_builder_review_deny(kind),
                BuilderReviewHttpPolicy::NeverPublish,
                "{kind}"
            );
        }
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(BuilderFeeReviewViolation::MissingContract("x")
            .to_string()
            .contains("builder fee review report missing"));
        assert!(BuilderFeeReviewViolation::ForbiddenContract("x")
            .to_string()
            .contains("violated"));
    }
}

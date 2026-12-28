//! Revenue-posting gate over Polymarket builder-fee comparisons
//! (`docs/KNOWN-LIMITATIONS.md` #48).
//!
//! `builder_revenue::estimate_builder_fee` produces floor/ceiling bounds, and
//! `builder_revenue::BuilderFeeEstimate::compare` compares them to an
//! independently reported per-fill fee. That comparison is NOT a payout, NOT
//! an accounting posting and NOT proof of collection. Only an `Exact`
//! observation is eligible for a posting REVIEW, and even then the amount
//! summed is the observed integer amount — never an invented estimate.
//!
//! Missing observations, unverified venue rounding, and mismatches are held
//! (reported, never booked), because booking them would fabricate revenue.

/// How one per-fill builder-fee comparison may be used downstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenueGateOutcome {
    /// Observed integer fee equals the exact rational estimate; eligible for
    /// an operator/accounting posting REVIEW, not a settlement claim.
    EligibleForPostingReview,
    /// No independent per-fill fee observation was supplied.
    HoldMissingObservation,
    /// Observed fee falls within floor/ceiling bounds but the venue's rounding
    /// rule is not proven, so the exact booked amount would be a guess.
    HoldUnverifiedRounding,
    /// Observed fee lies outside the estimate bounds; report the discrepancy.
    HoldMismatch,
}

impl RevenueGateOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            RevenueGateOutcome::EligibleForPostingReview => "eligible_for_posting_review",
            RevenueGateOutcome::HoldMissingObservation => "hold_missing_observation",
            RevenueGateOutcome::HoldUnverifiedRounding => "hold_unverified_rounding",
            RevenueGateOutcome::HoldMismatch => "hold_mismatch",
        }
    }

    /// Only exact observations may enter a revenue-posting review.
    pub fn is_review_eligible(self) -> bool {
        self == RevenueGateOutcome::EligibleForPostingReview
    }
}

/// What a comparison can prove. `SettledPayout` is intentionally NEVER
/// produced by this gate: payouts require independent venue/payment evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenueEvidence {
    /// An estimate/comparison exists, with no observed fee.
    ComparisonOnly,
    /// An exact per-fill observation exists; review eligible, not settled.
    EligibleForPostingReview,
    /// Independent proof of actual payout/collection.
    SettledPayout,
}

impl RevenueEvidence {
    pub fn as_str(self) -> &'static str {
        match self {
            RevenueEvidence::ComparisonOnly => "comparison_only",
            RevenueEvidence::EligibleForPostingReview => "eligible_for_posting_review",
            RevenueEvidence::SettledPayout => "settled_payout",
        }
    }
}

/// A fee comparison never proves payout or collection.
pub fn is_settlement_proof(evidence: RevenueEvidence) -> bool {
    evidence == RevenueEvidence::SettledPayout
}

/// Map a `builder_revenue::BuilderFeeComparison::as_str()` label to a
/// fail-closed revenue decision. Unknown labels are refused (`None`).
pub fn classify_comparison_label(label: &str) -> Option<RevenueGateOutcome> {
    match label {
        "exact" => Some(RevenueGateOutcome::EligibleForPostingReview),
        "missing_observation" => Some(RevenueGateOutcome::HoldMissingObservation),
        "within_unverified_rounding_bounds" => Some(RevenueGateOutcome::HoldUnverifiedRounding),
        "mismatch" => Some(RevenueGateOutcome::HoldMismatch),
        _ => None,
    }
}

/// Evidence level of a gated per-fill comparison. Never `SettledPayout`.
pub fn evidence_for(outcome: RevenueGateOutcome) -> RevenueEvidence {
    match outcome {
        RevenueGateOutcome::EligibleForPostingReview => RevenueEvidence::EligibleForPostingReview,
        _ => RevenueEvidence::ComparisonOnly,
    }
}

/// Why an observed-fee aggregation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregationDeny {
    EmptyFillId,
    DuplicateFillId,
    MissingObservation,
    UnverifiedRounding,
    Mismatch,
    Overflow,
}

impl AggregationDeny {
    pub fn as_str(self) -> &'static str {
        match self {
            AggregationDeny::EmptyFillId => "empty_fill_id",
            AggregationDeny::DuplicateFillId => "duplicate_fill_id",
            AggregationDeny::MissingObservation => "missing_observation",
            AggregationDeny::UnverifiedRounding => "unverified_rounding",
            AggregationDeny::Mismatch => "mismatch",
            AggregationDeny::Overflow => "overflow",
        }
    }
}

/// One gated per-fill observation for aggregation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeRevenueItem<'a> {
    pub fill_id: &'a str,
    pub observed_fee_micros: Option<u64>,
    pub outcome: RevenueGateOutcome,
}

/// Sum ONLY exact, uniquely identified, independently observed per-fill fees.
///
/// Any missing observation, unverified rounding, mismatch, duplicate/empty
/// fill id or arithmetic overflow rejects the WHOLE aggregation: a partial or
/// estimated revenue total would be worse than no total. The result is an
/// observed amount eligible for posting review, NOT settled payout cash.
pub fn aggregate_verified_observed_fees(
    items: &[FeeRevenueItem<'_>],
) -> Result<u64, AggregationDeny> {
    let mut seen: Vec<&str> = Vec::with_capacity(items.len());
    let mut total: u64 = 0;
    for item in items {
        if item.fill_id.trim().is_empty() {
            return Err(AggregationDeny::EmptyFillId);
        }
        if seen.contains(&item.fill_id) {
            return Err(AggregationDeny::DuplicateFillId);
        }
        seen.push(item.fill_id);
        match item.outcome {
            RevenueGateOutcome::EligibleForPostingReview => {}
            RevenueGateOutcome::HoldMissingObservation => {
                return Err(AggregationDeny::MissingObservation)
            }
            RevenueGateOutcome::HoldUnverifiedRounding => {
                return Err(AggregationDeny::UnverifiedRounding)
            }
            RevenueGateOutcome::HoldMismatch => return Err(AggregationDeny::Mismatch),
        }
        let observed = item
            .observed_fee_micros
            .ok_or(AggregationDeny::MissingObservation)?;
        total = total
            .checked_add(observed)
            .ok_or(AggregationDeny::Overflow)?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_comparison_is_review_eligible() {
        assert_eq!(
            classify_comparison_label("exact"),
            Some(RevenueGateOutcome::EligibleForPostingReview)
        );
        assert_eq!(
            classify_comparison_label("missing_observation"),
            Some(RevenueGateOutcome::HoldMissingObservation)
        );
        assert_eq!(
            classify_comparison_label("within_unverified_rounding_bounds"),
            Some(RevenueGateOutcome::HoldUnverifiedRounding)
        );
        assert_eq!(
            classify_comparison_label("mismatch"),
            Some(RevenueGateOutcome::HoldMismatch)
        );
        assert_eq!(classify_comparison_label("unknown"), None);
    }

    #[test]
    fn no_comparison_ever_proves_settlement_or_payout() {
        for label in [
            "exact",
            "missing_observation",
            "within_unverified_rounding_bounds",
            "mismatch",
        ] {
            let evidence = evidence_for(classify_comparison_label(label).unwrap());
            assert!(!is_settlement_proof(evidence), "{evidence:?}");
        }
        assert_eq!(
            evidence_for(RevenueGateOutcome::EligibleForPostingReview),
            RevenueEvidence::EligibleForPostingReview
        );
        assert_eq!(
            evidence_for(RevenueGateOutcome::HoldMismatch),
            RevenueEvidence::ComparisonOnly
        );
        assert_eq!(RevenueEvidence::SettledPayout.as_str(), "settled_payout");
    }

    #[test]
    fn exact_observed_fees_aggregate_to_the_observed_sum() {
        let items = [
            FeeRevenueItem {
                fill_id: "f-1",
                observed_fee_micros: Some(5_000_000),
                outcome: RevenueGateOutcome::EligibleForPostingReview,
            },
            FeeRevenueItem {
                fill_id: "f-2",
                observed_fee_micros: Some(10_000_000),
                outcome: RevenueGateOutcome::EligibleForPostingReview,
            },
        ];
        assert_eq!(aggregate_verified_observed_fees(&items), Ok(15_000_000));
        assert_eq!(aggregate_verified_observed_fees(&[]), Ok(0));
    }

    #[test]
    fn any_uncertain_or_disagreeing_fill_rejects_the_whole_total() {
        let exact = FeeRevenueItem {
            fill_id: "f-1",
            observed_fee_micros: Some(100),
            outcome: RevenueGateOutcome::EligibleForPostingReview,
        };
        for (outcome, observed, expected) in [
            (
                RevenueGateOutcome::HoldMissingObservation,
                None,
                AggregationDeny::MissingObservation,
            ),
            (
                RevenueGateOutcome::HoldUnverifiedRounding,
                Some(101),
                AggregationDeny::UnverifiedRounding,
            ),
            (
                RevenueGateOutcome::HoldMismatch,
                Some(999),
                AggregationDeny::Mismatch,
            ),
        ] {
            let items = [
                exact,
                FeeRevenueItem {
                    fill_id: "f-2",
                    observed_fee_micros: observed,
                    outcome,
                },
            ];
            assert_eq!(aggregate_verified_observed_fees(&items), Err(expected));
        }
    }

    #[test]
    fn duplicate_or_empty_ids_and_overflow_fail_closed() {
        let a = FeeRevenueItem {
            fill_id: "f-1",
            observed_fee_micros: Some(u64::MAX),
            outcome: RevenueGateOutcome::EligibleForPostingReview,
        };
        let duplicate = FeeRevenueItem {
            fill_id: "f-1",
            observed_fee_micros: Some(1),
            outcome: RevenueGateOutcome::EligibleForPostingReview,
        };
        assert_eq!(
            aggregate_verified_observed_fees(&[a, duplicate]),
            Err(AggregationDeny::DuplicateFillId)
        );
        assert_eq!(
            aggregate_verified_observed_fees(&[FeeRevenueItem {
                fill_id: " ",
                observed_fee_micros: Some(1),
                outcome: RevenueGateOutcome::EligibleForPostingReview,
            }]),
            Err(AggregationDeny::EmptyFillId)
        );
        let b = FeeRevenueItem {
            fill_id: "f-2",
            observed_fee_micros: Some(1),
            outcome: RevenueGateOutcome::EligibleForPostingReview,
        };
        assert_eq!(
            aggregate_verified_observed_fees(&[a, b]),
            Err(AggregationDeny::Overflow)
        );
    }

    #[test]
    fn stable_labels() {
        for o in [
            RevenueGateOutcome::EligibleForPostingReview,
            RevenueGateOutcome::HoldMissingObservation,
            RevenueGateOutcome::HoldUnverifiedRounding,
            RevenueGateOutcome::HoldMismatch,
        ] {
            assert!(!o.as_str().is_empty());
        }
        for d in [
            AggregationDeny::EmptyFillId,
            AggregationDeny::DuplicateFillId,
            AggregationDeny::MissingObservation,
            AggregationDeny::UnverifiedRounding,
            AggregationDeny::Mismatch,
            AggregationDeny::Overflow,
        ] {
            assert!(!d.as_str().is_empty());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderRevenueChainViolation {
    /// A required source contract needle is missing.
    MissingContract(&'static str),
    /// A comparison-based path claimed settled payout evidence.
    UnprovenSettlementClaim,
}

impl std::fmt::Display for BuilderRevenueChainViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "builder fee revenue chain contract missing: {needle}")
            }
            Self::UnprovenSettlementClaim => {
                f.write_str("builder fee comparison may never produce settled payout evidence")
            }
        }
    }
}

impl std::error::Error for BuilderRevenueChainViolation {}

/// Pin the full per-fill revenue chain: `builder_revenue::estimate_builder_fee`
/// → `BuilderFeeEstimate::compare` → `reconcile::compare_builder_fill_fees` →
/// this gate's `classify_comparison_label` / `aggregate_verified_observed_fees`.
pub fn verify_builder_revenue_chain(
    revenue_src: &str,
    reconcile_src: &str,
    main_src: &str,
) -> Result<(), BuilderRevenueChainViolation> {
    if reconcile_src.contains("RevenueEvidence::SettledPayout") {
        return Err(BuilderRevenueChainViolation::UnprovenSettlementClaim);
    }
    for needle in [
        "pub fn estimate_builder_fee(",
        "pub fn compare(&self, observed_micros: Option<u64>) -> BuilderFeeComparison",
        "WithinUnverifiedRoundingBounds",
        "MissingObservation",
        "Mismatch",
        "Exact",
    ] {
        if !revenue_src.contains(needle) {
            return Err(BuilderRevenueChainViolation::MissingContract(needle));
        }
    }
    for needle in [
        "crate::builder_revenue::estimate_builder_fee(",
        "estimate.compare(fill.observed_fee_micros)",
        "crate::builder_fee_revenue_gate::RevenueGateOutcome",
        "crate::builder_fee_revenue_gate::RevenueEvidence",
    ] {
        if !reconcile_src.contains(needle) {
            return Err(BuilderRevenueChainViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_builder_revenue_chain(") {
        return Err(BuilderRevenueChainViolation::MissingContract(
            "verify_builder_revenue_chain(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod chain_tests {
    use super::*;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/").to_string() + rel)
            .expect("source readable")
    }

    #[test]
    fn production_builder_revenue_chain_is_wired_and_fail_closed() {
        assert_eq!(
            verify_builder_revenue_chain(
                &read("builder_revenue.rs"),
                &read("reconcile.rs"),
                &std::fs::read_to_string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../server/src/main.rs"
                ))
                .unwrap(),
            ),
            Ok(())
        );
    }

    #[test]
    fn settled_payout_claim_is_refused() {
        let reconcile = format!(
            "{}\nlet _ = RevenueEvidence::SettledPayout;\n",
            read("reconcile.rs")
        );
        assert_eq!(
            verify_builder_revenue_chain(
                &read("builder_revenue.rs"),
                &reconcile,
                &std::fs::read_to_string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../server/src/main.rs"
                ))
                .unwrap(),
            ),
            Err(BuilderRevenueChainViolation::UnprovenSettlementClaim)
        );
    }

    #[test]
    fn broken_compare_wiring_is_refused() {
        let reconcile = read("reconcile.rs").replace(
            "estimate.compare(fill.observed_fee_micros)",
            "BuilderFeeComparison::Exact",
        );
        assert_eq!(
            verify_builder_revenue_chain(
                &read("builder_revenue.rs"),
                &reconcile,
                &std::fs::read_to_string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../server/src/main.rs"
                ))
                .unwrap(),
            ),
            Err(BuilderRevenueChainViolation::MissingContract(
                "estimate.compare(fill.observed_fee_micros)"
            ))
        );
    }

    #[test]
    fn chain_error_messages_are_actionable() {
        assert!(BuilderRevenueChainViolation::UnprovenSettlementClaim
            .to_string()
            .contains("settled payout"));
        assert!(BuilderRevenueChainViolation::MissingContract("x")
            .to_string()
            .contains("builder fee revenue"));
    }
}

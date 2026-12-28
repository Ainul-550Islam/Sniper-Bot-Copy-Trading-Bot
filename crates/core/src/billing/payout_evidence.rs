//! Fail-closed payout/collection evidence gate for platform revenue
//! (`docs/KNOWN-LIMITATIONS.md` #48).
//!
//! The existing pipeline proves and books *earned* fees:
//! `freeze_sol_fee_policy` → `PlatformRevenueRecognizer::recognize` →
//! `TenantRevenueLedger::post` → `/api/saas/platform-revenue`. That is a
//! durable per-surface ledger of REALIZED revenue, not proof that any payout
//! was ever fetched from a venue or collected into an operator account.
//!
//! Estimating a builder fee, comparing a per-fill observation, or posting a
//! confirmed fill can NEVER prove collection. Only an independently verified
//! transfer/payout observation can. This std-only gate accepts those
//! observations explicitly and refuses the WHOLE review total if any row is
//! unobserved, mismatched, duplicated or overflowing — so a future caller
//! cannot quietly label a fee estimate or a recognition row as "settled".
//!
//! This module performs NO network payout fetch and NO money movement. Its
//! output is a review-only evidence classification with `settled: false`.

use std::collections::BTreeMap;
use std::fmt;

/// Independently verified payout/collection transfer. Must come from a venue
/// payout API or a confirmed chain transfer — never from an estimate, a
/// comparison, or the realized revenue ledger itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutEvidence {
    /// Venue payout id or confirmed chain signature.
    pub reference: String,
    /// Amount ACTUALLY transferred, in integer micros of `asset`.
    pub amount_micros: i64,
    /// Asset of the transfer; must equal the fee row's asset.
    pub asset: String,
}

/// One recognized (posted) fee row whose collection is being reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedFeeRow<'a> {
    pub surface: &'a str,
    pub reference_id: &'a str,
    pub asset: &'a str,
    pub fee_micros: i64,
}

/// Per-row classification against an independent payout observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionDecision {
    EligibleForCollectionReview,
    HoldNoPayoutObservation,
    HoldReferenceMismatch,
    HoldAmountMismatch,
    HoldAssetMismatch,
    HoldDuplicatePayout,
}

impl CollectionDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EligibleForCollectionReview => "eligible_for_collection_review",
            Self::HoldNoPayoutObservation => "hold_no_payout_observation",
            Self::HoldReferenceMismatch => "hold_reference_mismatch",
            Self::HoldAmountMismatch => "hold_amount_mismatch",
            Self::HoldAssetMismatch => "hold_asset_mismatch",
            Self::HoldDuplicatePayout => "hold_duplicate_payout",
        }
    }

    pub fn is_review_eligible(self) -> bool {
        self == Self::EligibleForCollectionReview
    }
}

/// Why the whole collection review was refused. No partial total is ever
/// emitted: a single unmatched fee must not be washed out by matched ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutAggregateDeny {
    EmptyReference,
    NegativeAmount,
    EmptyAsset,
    NoPayoutObservation,
    DuplicatePayoutReference,
    ReferenceMismatch,
    AmountMismatch,
    AssetMismatch,
    Overflow,
}

impl PayoutAggregateDeny {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyReference => "empty_reference",
            Self::NegativeAmount => "negative_amount",
            Self::EmptyAsset => "empty_asset",
            Self::NoPayoutObservation => "no_payout_observation",
            Self::DuplicatePayoutReference => "duplicate_payout_reference",
            Self::ReferenceMismatch => "reference_mismatch",
            Self::AmountMismatch => "amount_mismatch",
            Self::AssetMismatch => "asset_mismatch",
            Self::Overflow => "overflow",
        }
    }
}

impl fmt::Display for PayoutAggregateDeny {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for PayoutAggregateDeny {}

/// One surface's reviewed collection total, in integer micros.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceCollection {
    pub surface: String,
    /// Sum of independently observed payout micros (never an estimate).
    pub observed_micros: i128,
    pub rows: i64,
}

/// Review-only report. `settled` is always `false`: no payout instruction,
/// no accounting posting and no claim that funds moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionReviewReport {
    pub surfaces: Vec<SurfaceCollection>,
    pub evidence: &'static str,
    pub settled: bool,
}

impl CollectionReviewReport {
    pub const EVIDENCE: &'static str = "payout_evidence_review_only";

    fn new(surfaces: Vec<SurfaceCollection>) -> Self {
        Self {
            surfaces,
            evidence: Self::EVIDENCE,
            settled: false,
        }
    }
}

/// Classify one recognized fee row against one supplied payout observation.
/// `None` is never silently treated as zero or as an estimate.
pub fn classify_payout_observation(
    row: &RecognizedFeeRow<'_>,
    observation: Option<&PayoutEvidence>,
) -> CollectionDecision {
    if row.fee_micros < 0 {
        return CollectionDecision::HoldAmountMismatch;
    }
    let Some(observed) = observation else {
        return CollectionDecision::HoldNoPayoutObservation;
    };
    if observed.amount_micros < 0 {
        return CollectionDecision::HoldAmountMismatch;
    }
    if observed.reference.trim() != row.reference_id.trim() {
        return CollectionDecision::HoldReferenceMismatch;
    }
    if observed.asset.trim() != row.asset.trim() {
        return CollectionDecision::HoldAssetMismatch;
    }
    if observed.amount_micros != row.fee_micros {
        return CollectionDecision::HoldAmountMismatch;
    }
    CollectionDecision::EligibleForCollectionReview
}

/// Review the whole set of recognized fee rows against independent payout
/// observations, keyed by payout reference.
///
/// Any bad identity, missing/mismatched/duplicate observation, or `i128`
/// overflow rejects the WHOLE review. Equal references across rows are
/// rejected so one payout can never be counted twice. The result is strictly
/// review-only (`settled: false`).
pub fn review_payout_evidence(
    rows: &[RecognizedFeeRow<'_>],
    observations: &[PayoutEvidence],
) -> Result<CollectionReviewReport, PayoutAggregateDeny> {
    let mut by_reference: BTreeMap<&str, &PayoutEvidence> = BTreeMap::new();
    for observed in observations {
        if observed.reference.trim().is_empty() {
            return Err(PayoutAggregateDeny::EmptyReference);
        }
        if observed.amount_micros < 0 {
            return Err(PayoutAggregateDeny::NegativeAmount);
        }
        if observed.asset.trim().is_empty() {
            return Err(PayoutAggregateDeny::EmptyAsset);
        }
        if by_reference
            .insert(observed.reference.trim(), observed)
            .is_some()
        {
            return Err(PayoutAggregateDeny::DuplicatePayoutReference);
        }
    }
    let mut seen_row_refs: Vec<&str> = Vec::with_capacity(rows.len());
    let mut totals: BTreeMap<&str, (i128, i64)> = BTreeMap::new();
    for row in rows {
        if row.reference_id.trim().is_empty() {
            return Err(PayoutAggregateDeny::EmptyReference);
        }
        if row.asset.trim().is_empty() {
            return Err(PayoutAggregateDeny::EmptyAsset);
        }
        if row.fee_micros < 0 {
            return Err(PayoutAggregateDeny::NegativeAmount);
        }
        if seen_row_refs.contains(&row.reference_id.trim()) {
            return Err(PayoutAggregateDeny::DuplicatePayoutReference);
        }
        seen_row_refs.push(row.reference_id.trim());
        let observation = by_reference.get(row.reference_id.trim()).copied();
        let decision = classify_payout_observation(row, observation);
        let deny = match decision {
            CollectionDecision::EligibleForCollectionReview => None,
            CollectionDecision::HoldNoPayoutObservation => {
                Some(PayoutAggregateDeny::NoPayoutObservation)
            }
            CollectionDecision::HoldReferenceMismatch => {
                Some(PayoutAggregateDeny::ReferenceMismatch)
            }
            CollectionDecision::HoldAmountMismatch => Some(PayoutAggregateDeny::AmountMismatch),
            CollectionDecision::HoldAssetMismatch => Some(PayoutAggregateDeny::AssetMismatch),
            CollectionDecision::HoldDuplicatePayout => {
                Some(PayoutAggregateDeny::DuplicatePayoutReference)
            }
        };
        if let Some(deny) = deny {
            return Err(deny);
        }
        let observed = observation.expect("eligible row has an observation");
        let entry = totals.entry(row.surface).or_insert((0, 0));
        entry.0 = entry
            .0
            .checked_add(i128::from(observed.amount_micros))
            .ok_or(PayoutAggregateDeny::Overflow)?;
        entry.1 = entry
            .1
            .checked_add(1)
            .ok_or(PayoutAggregateDeny::Overflow)?;
    }
    let surfaces = totals
        .into_iter()
        .map(|(surface, (observed_micros, rows))| SurfaceCollection {
            surface: surface.to_string(),
            observed_micros,
            rows,
        })
        .collect();
    Ok(CollectionReviewReport::new(surfaces))
}

/// Source-contract violation detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutEvidenceViolation {
    MissingContract(&'static str),
    UnprovenSettlementClaim,
}

impl fmt::Display for PayoutEvidenceViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "platform payout evidence contract missing: {needle}")
            }
            Self::UnprovenSettlementClaim => {
                f.write_str("a revenue estimate or realized fee may never be labelled settled")
            }
        }
    }
}

impl std::error::Error for PayoutEvidenceViolation {}

/// Pin the production chain:
/// `PlatformRevenueRecognizer::recognize` → `TenantRevenueLedger::post` →
/// durable per-surface `/api/saas/platform-revenue` reporting, and the
/// payout gate's refusal vocabulary. Also refuses any production source that
/// marks a realized-fee report as `settled: true` without payout evidence.
pub fn verify_payout_evidence_source(
    revenue_src: &str,
    ledger_src: &str,
    report_src: &str,
    gate_src: &str,
    main_src: &str,
) -> Result<(), PayoutEvidenceViolation> {
    for src in [revenue_src, ledger_src, report_src] {
        if src.contains("\"settled\": true") || src.contains("settled: true") {
            return Err(PayoutEvidenceViolation::UnprovenSettlementClaim);
        }
    }
    for needle in [
        "pub async fn recognize(&self, fact: &RevenueFact) -> RevenueOutcome",
        "pub enum ProvenFee",
        "RevenueOutcome::Posted(outcome)",
    ] {
        if !revenue_src.contains(needle) {
            return Err(PayoutEvidenceViolation::MissingContract(needle));
        }
    }
    for needle in [
        "pub async fn post(",
        "pub async fn totals_by_surface(",
        "ON CONFLICT (organization_id, intent_id, surface) DO NOTHING",
        "pub enum RevenueEvidence",
    ] {
        if !ledger_src.contains(needle) {
            return Err(PayoutEvidenceViolation::MissingContract(needle));
        }
    }
    for needle in [
        "\"/api/saas/platform-revenue\"",
        "TenantRevenueLedger::new(db)",
        ".totals_by_surface(&TradingQueryScope::new(org), mode, &asset)",
        "\"evidence\": \"realized\"",
        "\"operator_only\"",
    ] {
        if !report_src.contains(needle) {
            return Err(PayoutEvidenceViolation::MissingContract(needle));
        }
    }
    for needle in [
        "pub fn review_payout_evidence(",
        "pub fn classify_payout_observation(",
        "PayoutAggregateDeny::NoPayoutObservation",
        "CollectionReviewReport::EVIDENCE",
        "settled: false",
    ] {
        if !gate_src.contains(needle) {
            return Err(PayoutEvidenceViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_payout_evidence_source(") {
        return Err(PayoutEvidenceViolation::MissingContract(
            "verify_payout_evidence_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(reference: &str, amount_micros: i64, asset: &str) -> PayoutEvidence {
        PayoutEvidence {
            reference: reference.into(),
            amount_micros,
            asset: asset.into(),
        }
    }

    fn row<'a>(
        surface: &'a str,
        reference: &'a str,
        asset: &'a str,
        fee_micros: i64,
    ) -> RecognizedFeeRow<'a> {
        RecognizedFeeRow {
            surface,
            reference_id: reference,
            asset,
            fee_micros,
        }
    }

    fn production_sources() -> [String; 5] {
        let root = env!("CARGO_MANIFEST_DIR");
        [
            format!("{root}/src/billing/revenue.rs"),
            format!("{root}/src/trading_repository/platform_revenue.rs"),
            format!("{root}/../server/src/saas/platform_revenue.rs"),
            format!("{root}/src/billing/payout_evidence.rs"),
            format!("{root}/../server/src/main.rs"),
        ]
        .iter()
        .map(|p| std::fs::read_to_string(p).expect("production source readable"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("five sources")
    }

    #[test]
    fn exact_payout_observation_yields_review_only_report() {
        let rows = [
            row("copy", "sig-1", "SOL", 5_000_000),
            row("polymarket", "payout-2", "USDC", 2_500_000),
            row("copy", "sig-3", "SOL", 1_000_000),
        ];
        let observations = [
            observed("sig-1", 5_000_000, "SOL"),
            observed("payout-2", 2_500_000, "USDC"),
            observed("sig-3", 1_000_000, "SOL"),
        ];
        let report = review_payout_evidence(&rows, &observations).expect("all observed");
        assert!(!report.settled);
        assert_eq!(report.evidence, "payout_evidence_review_only");
        assert_eq!(report.surfaces.len(), 2);
        assert_eq!(report.surfaces[0].surface, "copy");
        assert_eq!(report.surfaces[0].observed_micros, 6_000_000);
        assert_eq!(report.surfaces[0].rows, 2);
        assert_eq!(report.surfaces[1].surface, "polymarket");
        assert_eq!(report.surfaces[1].observed_micros, 2_500_000);
        assert_eq!(report.surfaces[1].rows, 1);
    }

    #[test]
    fn empty_set_is_a_valid_empty_report_not_a_claim() {
        let report = review_payout_evidence(&[], &[]).expect("empty");
        assert!(report.surfaces.is_empty());
        assert!(!report.settled);
    }

    #[test]
    fn missing_observation_rejects_the_whole_review() {
        let rows = [
            row("copy", "sig-1", "SOL", 100),
            row("sniper", "sig-2", "SOL", 200),
        ];
        assert_eq!(
            review_payout_evidence(&rows, &[observed("sig-1", 100, "SOL")]),
            Err(PayoutAggregateDeny::NoPayoutObservation)
        );
        assert_eq!(
            classify_payout_observation(&rows[1], None),
            CollectionDecision::HoldNoPayoutObservation
        );
    }

    #[test]
    fn amount_asset_and_reference_mismatches_fail_closed() {
        let row = row("copy", "sig-1", "SOL", 100);
        assert_eq!(
            classify_payout_observation(&row, Some(&observed("other", 100, "SOL"))),
            CollectionDecision::HoldReferenceMismatch
        );
        assert_eq!(
            classify_payout_observation(&row, Some(&observed("sig-1", 99, "SOL"))),
            CollectionDecision::HoldAmountMismatch
        );
        assert_eq!(
            classify_payout_observation(&row, Some(&observed("sig-1", 100, "USDC"))),
            CollectionDecision::HoldAssetMismatch
        );
        assert_eq!(
            review_payout_evidence(&[row.clone()], &[observed("sig-1", 99, "SOL")]),
            Err(PayoutAggregateDeny::AmountMismatch)
        );
        assert_eq!(
            review_payout_evidence(&[row.clone()], &[observed("sig-1", 100, "USDC")]),
            Err(PayoutAggregateDeny::AssetMismatch)
        );
        assert_eq!(
            classify_payout_observation(&row, Some(&observed("sig-1", 100, "SOL"))),
            CollectionDecision::EligibleForCollectionReview
        );
    }

    #[test]
    fn duplicate_payouts_cannot_be_counted_twice() {
        let rows = [
            row("copy", "sig-1", "SOL", 100),
            row("copy", "sig-1", "SOL", 100),
        ];
        let observations = [observed("sig-1", 100, "SOL")];
        assert_eq!(
            review_payout_evidence(&rows, &observations),
            Err(PayoutAggregateDeny::DuplicatePayoutReference)
        );
        let duplicates = [observed("sig-1", 100, "SOL"), observed("sig-1", 100, "SOL")];
        assert_eq!(
            review_payout_evidence(&rows[..1], &duplicates),
            Err(PayoutAggregateDeny::DuplicatePayoutReference)
        );
    }

    #[test]
    fn invalid_identity_and_negative_amounts_are_refused() {
        let obs = observed("sig-1", 100, "SOL");
        assert_eq!(
            review_payout_evidence(&[row("copy", " ", "SOL", 100)], &[obs.clone()]),
            Err(PayoutAggregateDeny::EmptyReference)
        );
        assert_eq!(
            review_payout_evidence(&[row("copy", "sig-1", "", 100)], &[obs.clone()]),
            Err(PayoutAggregateDeny::EmptyAsset)
        );
        assert_eq!(
            review_payout_evidence(&[row("copy", "sig-1", "SOL", -1)], &[obs.clone()]),
            Err(PayoutAggregateDeny::NegativeAmount)
        );
        assert_eq!(
            review_payout_evidence(&[], &[observed(" ", 100, "SOL")]),
            Err(PayoutAggregateDeny::EmptyReference)
        );
        assert_eq!(
            review_payout_evidence(&[], &[observed("sig-1", -1, "SOL")]),
            Err(PayoutAggregateDeny::NegativeAmount)
        );
        assert_eq!(
            review_payout_evidence(&[], &[observed("sig-1", 100, " ")]),
            Err(PayoutAggregateDeny::EmptyAsset)
        );
    }

    #[test]
    fn large_integer_totals_do_not_overflow_i64() {
        let rows = [
            row("copy", "p-1", "SOL", i64::MAX),
            row("copy", "p-2", "SOL", i64::MAX),
        ];
        let observations = [
            observed("p-1", i64::MAX, "SOL"),
            observed("p-2", i64::MAX, "SOL"),
        ];
        let report = review_payout_evidence(&rows, &observations).expect("i128 accumulator");
        assert_eq!(report.surfaces[0].observed_micros, 2 * i128::from(i64::MAX));
    }

    #[test]
    fn stable_closed_vocabularies() {
        for d in [
            PayoutAggregateDeny::EmptyReference,
            PayoutAggregateDeny::NegativeAmount,
            PayoutAggregateDeny::EmptyAsset,
            PayoutAggregateDeny::NoPayoutObservation,
            PayoutAggregateDeny::DuplicatePayoutReference,
            PayoutAggregateDeny::ReferenceMismatch,
            PayoutAggregateDeny::AmountMismatch,
            PayoutAggregateDeny::AssetMismatch,
            PayoutAggregateDeny::Overflow,
        ] {
            assert!(!d.as_str().is_empty());
            assert_eq!(d.to_string(), d.as_str());
        }
        for c in [
            CollectionDecision::EligibleForCollectionReview,
            CollectionDecision::HoldNoPayoutObservation,
            CollectionDecision::HoldReferenceMismatch,
            CollectionDecision::HoldAmountMismatch,
            CollectionDecision::HoldAssetMismatch,
            CollectionDecision::HoldDuplicatePayout,
        ] {
            assert!(!c.as_str().is_empty());
            assert_eq!(
                c.is_review_eligible(),
                c == CollectionDecision::EligibleForCollectionReview
            );
        }
    }

    #[test]
    fn production_revenue_chain_and_report_pass_source_contract() {
        let [revenue, ledger, report, gate, main] = production_sources();
        assert_eq!(
            verify_payout_evidence_source(&revenue, &ledger, &report, &gate, &main),
            Ok(())
        );
    }

    #[test]
    fn settling_a_realized_fee_report_is_refused() {
        let [revenue, ledger, report, gate, main] = production_sources();
        let bad_report = format!("{report}\n\"settled\": true,\n");
        assert_eq!(
            verify_payout_evidence_source(&revenue, &ledger, &bad_report, &gate, &main),
            Err(PayoutEvidenceViolation::UnprovenSettlementClaim)
        );
    }

    #[test]
    fn removing_the_durable_report_or_startup_assert_fails_closed() {
        let [revenue, ledger, report, gate, main] = production_sources();
        assert_eq!(
            verify_payout_evidence_source(
                &revenue,
                &ledger,
                &report.replace("\"evidence\": \"realized\"", ""),
                &gate,
                &main
            ),
            Err(PayoutEvidenceViolation::MissingContract(
                "\"evidence\": \"realized\""
            ))
        );
        assert_eq!(
            verify_payout_evidence_source(
                &revenue,
                &ledger,
                &report,
                &gate,
                &main.replace("verify_payout_evidence_source(", "")
            ),
            Err(PayoutEvidenceViolation::MissingContract(
                "verify_payout_evidence_source("
            ))
        );
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(PayoutEvidenceViolation::UnprovenSettlementClaim
            .to_string()
            .contains("settled"));
        assert!(PayoutEvidenceViolation::MissingContract("x")
            .to_string()
            .contains("payout evidence"));
    }
}

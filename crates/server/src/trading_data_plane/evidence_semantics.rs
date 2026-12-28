//! Evidence and unit contract guard for the tenant trading data plane
//! (`docs/KNOWN-LIMITATIONS.md` #39).
//!
//! Analytics must never label a raw venue-denominated trade sum as USD, and a
//! health-registry sample must never be presented as `live_verified` proof of
//! a trade, a fill or a provider contract. This `std`-only module holds the
//! closed vocabulary so both handlers validate the JSON they actually emit
//! instead of relying on a comment or a source-string test.
//!
//! A violation is a fail-closed `500` contract error: no invented USD value
//! and no upgraded evidence label is ever served.

/// Only the global-ledger-fed accounting read model may be labelled `_usd`.
pub const USD_SOURCE: &str = "tenant_daily_accounting (global ledger, USD-quoted)";

/// The raw trades book carries venue units with no currency column.
pub const UNLABELLED_SOURCE: &str = "raw trades book (venue units, no currency)";

/// What `/api/tenant/integrations` may claim for a health sample.
pub const SAMPLED_EVIDENCE_LEVEL: &str = "sampled";

/// The only non-sampled level the integration health endpoint may emit.
pub const NOT_RUN_EVIDENCE_LEVEL: &str = "not_run";

/// Reserved for endpoints that actually carry venue/chain proof; forbidden
/// for health-registry samples.
pub const LIVE_VERIFIED_LEVEL: &str = "live_verified";

/// Exact meaning string emitted by the integration health endpoint.
pub const INTEGRATION_EVIDENCE_MEANING: &str = "sampled = a health-registry sample within the registry interval; live_verified is never claimed by this endpoint";

/// Closed allowlist of fields that may carry a `_usd` suffix.
pub const ANALYTICS_USD_FIELDS: [&str; 6] = [
    "realized_pnl_usd",
    "unrealized_pnl_usd",
    "total_volume_usd",
    "total_fees_usd",
    "pnl_series[].pnl_usd",
    "pnl_series[].cumulative_usd",
];

/// Fields sourced from the unlabelled raw trades book.
pub const ANALYTICS_UNLABELLED_FIELDS: [&str; 2] =
    ["module_breakdown[].volume", "module_breakdown[].fees"];

/// Legacy keys whose non-null numeric values used to misstate evidence:
/// `executions.latency_ms` is an API round-trip, NOT fill time, and a failed
/// execution attempt is NOT a reverted on-chain transaction.
pub const FORBIDDEN_LEGACY_METRICS: [&str; 2] = ["avg_fill_time_ms", "reverted_txs"];

/// Why an emitted response violated the evidence/unit contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceViolation {
    /// A field outside the approved allowlist claimed `_usd`, or an
    /// unlabelled field was not declared as such.
    UnlabelledMoneyField,
    /// The same field appeared in both the USD and unlabelled sets.
    OverlappingUnitSets,
    /// The USD source declaration is missing or blank.
    MissingUsdSource,
    /// A forbidden legacy metric was emitted with a non-null value.
    LegacyMetricLabel,
    /// A health sample claimed `live_verified`.
    ForbiddenLiveVerifiedClaim,
    /// An unknown evidence level appeared on the health endpoint.
    NonSampleHealthLevel,
}

impl EvidenceViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceViolation::UnlabelledMoneyField => "unlabelled_money_field",
            EvidenceViolation::OverlappingUnitSets => "overlapping_unit_sets",
            EvidenceViolation::MissingUsdSource => "missing_usd_source",
            EvidenceViolation::LegacyMetricLabel => "legacy_metric_label",
            EvidenceViolation::ForbiddenLiveVerifiedClaim => "forbidden_live_verified_claim",
            EvidenceViolation::NonSampleHealthLevel => "non_sample_health_level",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "unlabelled_money_field" => Some(EvidenceViolation::UnlabelledMoneyField),
            "overlapping_unit_sets" => Some(EvidenceViolation::OverlappingUnitSets),
            "missing_usd_source" => Some(EvidenceViolation::MissingUsdSource),
            "legacy_metric_label" => Some(EvidenceViolation::LegacyMetricLabel),
            "forbidden_live_verified_claim" => Some(EvidenceViolation::ForbiddenLiveVerifiedClaim),
            "non_sample_health_level" => Some(EvidenceViolation::NonSampleHealthLevel),
            _ => None,
        }
    }
}

/// Validate the unit declarations of an emitted analytics response.
///
/// `usd_fields`, `unlabelled_fields` and `usd_source` are read from the actual
/// JSON body; `forbidden_keys` lists legacy metric keys whose value is present
/// and non-null. No value is rewritten: a bad response is rejected wholesale.
pub fn validate_analytics_units(
    usd_fields: &[&str],
    unlabelled_fields: &[&str],
    usd_source: &str,
    forbidden_keys: &[&str],
) -> Result<(), EvidenceViolation> {
    if usd_source.trim().is_empty() {
        return Err(EvidenceViolation::MissingUsdSource);
    }
    for field in usd_fields {
        if !ANALYTICS_USD_FIELDS.contains(field) {
            return Err(EvidenceViolation::UnlabelledMoneyField);
        }
        if unlabelled_fields.contains(field) {
            return Err(EvidenceViolation::OverlappingUnitSets);
        }
    }
    for field in unlabelled_fields {
        if !ANALYTICS_UNLABELLED_FIELDS.contains(field) {
            return Err(EvidenceViolation::UnlabelledMoneyField);
        }
    }
    for key in forbidden_keys {
        if FORBIDDEN_LEGACY_METRICS.contains(key) {
            return Err(EvidenceViolation::LegacyMetricLabel);
        }
    }
    Ok(())
}

/// Validate the evidence level emitted by the integration health endpoint.
/// Only `sampled` (healthy sample) and `not_run` are permitted; `live_verified`
/// is never inferred from a health-registry sample.
pub fn validate_integration_level(level: &str) -> Result<(), EvidenceViolation> {
    if level == LIVE_VERIFIED_LEVEL {
        return Err(EvidenceViolation::ForbiddenLiveVerifiedClaim);
    }
    if level != SAMPLED_EVIDENCE_LEVEL && level != NOT_RUN_EVIDENCE_LEVEL {
        return Err(EvidenceViolation::NonSampleHealthLevel);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_violation_has_a_stable_parseable_label() {
        for v in [
            EvidenceViolation::UnlabelledMoneyField,
            EvidenceViolation::OverlappingUnitSets,
            EvidenceViolation::MissingUsdSource,
            EvidenceViolation::LegacyMetricLabel,
            EvidenceViolation::ForbiddenLiveVerifiedClaim,
            EvidenceViolation::NonSampleHealthLevel,
        ] {
            assert_eq!(EvidenceViolation::parse(v.as_str()), Some(v));
        }
        assert_eq!(EvidenceViolation::parse("unknown"), None);
    }

    #[test]
    fn the_current_analytics_contract_passes() {
        assert_eq!(
            validate_analytics_units(
                &ANALYTICS_USD_FIELDS,
                &ANALYTICS_UNLABELLED_FIELDS,
                USD_SOURCE,
                &[]
            ),
            Ok(())
        );
        assert_eq!(
            USD_SOURCE,
            "tenant_daily_accounting (global ledger, USD-quoted)"
        );
        assert_eq!(
            UNLABELLED_SOURCE,
            "raw trades book (venue units, no currency)"
        );
    }

    #[test]
    fn an_unapproved_usd_field_is_refused() {
        let mut bad = ANALYTICS_USD_FIELDS.to_vec();
        bad.push("module_breakdown[].volume");
        assert_eq!(
            validate_analytics_units(&bad, &ANALYTICS_UNLABELLED_FIELDS, USD_SOURCE, &[]),
            Err(EvidenceViolation::UnlabelledMoneyField)
        );
        assert_eq!(
            validate_analytics_units(&ANALYTICS_USD_FIELDS, &["pnl"], USD_SOURCE, &[]),
            Err(EvidenceViolation::UnlabelledMoneyField)
        );
    }

    #[test]
    fn overlap_missing_source_and_legacy_metrics_are_refused() {
        assert_eq!(
            validate_analytics_units(
                &["realized_pnl_usd"],
                &["realized_pnl_usd"],
                USD_SOURCE,
                &[]
            ),
            Err(EvidenceViolation::OverlappingUnitSets)
        );
        assert_eq!(
            validate_analytics_units(&ANALYTICS_USD_FIELDS, &[], "   ", &[]),
            Err(EvidenceViolation::MissingUsdSource)
        );
        assert_eq!(
            validate_analytics_units(
                &ANALYTICS_USD_FIELDS,
                &ANALYTICS_UNLABELLED_FIELDS,
                USD_SOURCE,
                &["avg_fill_time_ms"]
            ),
            Err(EvidenceViolation::LegacyMetricLabel)
        );
        assert_eq!(
            validate_analytics_units(
                &ANALYTICS_USD_FIELDS,
                &ANALYTICS_UNLABELLED_FIELDS,
                USD_SOURCE,
                &["reverted_txs"]
            ),
            Err(EvidenceViolation::LegacyMetricLabel)
        );
    }

    #[test]
    fn health_samples_never_claim_live_verified() {
        assert_eq!(validate_integration_level("sampled"), Ok(()));
        assert_eq!(validate_integration_level("not_run"), Ok(()));
        assert_eq!(
            validate_integration_level("live_verified"),
            Err(EvidenceViolation::ForbiddenLiveVerifiedClaim)
        );
        assert_eq!(
            validate_integration_level("verified"),
            Err(EvidenceViolation::NonSampleHealthLevel)
        );
        assert!(INTEGRATION_EVIDENCE_MEANING.contains("live_verified is never claimed"));
    }
}

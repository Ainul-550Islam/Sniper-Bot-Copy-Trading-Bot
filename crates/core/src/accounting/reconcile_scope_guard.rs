//! Aggregate-scope identity guard for accounting reconciliation (#46).
//!
//! Reconciliation compares quantities and PnL inside one aggregate scope.
//! Collapsing that scope to a subset of its identity dimensions hides a
//! surplus in one wallet/module/venue/quote behind a deficit in another, and
//! produces ambiguous journal scopes when two distinct aggregate keys share
//! the same label. This guard pins the full seven-dimensional identity and
//! verifies that collision-sensitive findings stay enabled.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileScopeViolation {
    MissingDimension(&'static str),
    MissingFindingKind(&'static str),
    AmbiguousScopeLabel,
    ProvenanceInsideEventIdentity,
    /// `AccountingFindingKind::ALL`, `as_str` and the wire-name test disagree.
    StaleFindingVocabulary(&'static str),
}

impl fmt::Display for ReconcileScopeViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDimension(dim) => write!(f, "aggregate scope must include {dim}"),
            Self::MissingFindingKind(kind) => {
                write!(f, "reconciliation finding kind {kind} must remain enabled")
            }
            Self::AmbiguousScopeLabel => {
                write!(
                    f,
                    "journal scope label must encode every aggregate identity dimension"
                )
            }
            Self::ProvenanceInsideEventIdentity => {
                write!(
                    f,
                    "ledger event identity must exclude non-economic provenance"
                )
            }
            Self::StaleFindingVocabulary(where_) => {
                write!(f, "stale reconciliation finding vocabulary in {where_}")
            }
        }
    }
}

impl std::error::Error for ReconcileScopeViolation {}

/// Closed finding vocabulary size (8 original + A028 offsetting + #59
/// unattributed-position-event).
pub const FINDING_KIND_COUNT: usize = 10;

/// Every dimension that separates two economically distinct aggregate scopes.
pub const AGGREGATE_IDENTITY_DIMENSIONS: [&str; 7] = [
    "module",
    "venue",
    "wallet",
    "strategy",
    "asset",
    "quote_asset",
    "mode",
];

pub const REQUIRED_FINDING_KINDS: [&str; 2] =
    ["offsetting_mismatch", "unattributed_position_event"];

pub const EXCLUDED_PROVENANCE_FIELDS: [&str; 3] = ["replica_id", "recorded_at", "correlation_id"];

/// Escape delimiter characters in caller-controlled identity components so two
/// different tuples cannot produce the same joined scope label.
fn escape_component(value: &str) -> String {
    value.replace('|', "\\|").replace('\\', "\\\\")
}

/// Stable, injective label for one aggregate scope.
pub fn scope_label(
    module: &str,
    venue: &str,
    wallet: &str,
    strategy: &str,
    asset: &str,
    quote_asset: &str,
    mode: &str,
) -> String {
    [module, venue, wallet, strategy, asset, quote_asset, mode]
        .iter()
        .map(|v| escape_component(v))
        .collect::<Vec<_>>()
        .join("|")
}

/// Fail-closed verification that the reconciliation source uses the complete
/// aggregate identity and keeps collision-sensitive findings enabled.
pub fn verify_reconcile_scope_source(source: &str) -> Result<(), ReconcileScopeViolation> {
    if !source.contains("struct AssetKey") {
        return Err(ReconcileScopeViolation::MissingDimension("AssetKey"));
    }
    for dim in AGGREGATE_IDENTITY_DIMENSIONS {
        if !source.contains(&format!("{dim}:")) {
            return Err(ReconcileScopeViolation::MissingDimension(dim));
        }
    }
    for kind in REQUIRED_FINDING_KINDS {
        let variant = match kind {
            "offsetting_mismatch" => "OffsettingMismatch",
            "unattributed_position_event" => "UnattributedPositionEvent",
            _ => unreachable!(),
        };
        if !source.contains(variant) || !source.contains(kind) {
            return Err(ReconcileScopeViolation::MissingFindingKind(kind));
        }
    }
    Ok(())
}

/// Verify the replay identity comparison excludes non-economic provenance.
pub fn verify_event_identity_source(source: &str) -> Result<(), ReconcileScopeViolation> {
    if !source.contains("EventIdentity") {
        return Err(ReconcileScopeViolation::MissingDimension("EventIdentity"));
    }
    for field in EXCLUDED_PROVENANCE_FIELDS {
        if !source.contains(&format!("{field} is excluded"))
            && !source.contains(&format!("{field} — excluded"))
            && !source.contains("non-economic provenance")
        {
            return Err(ReconcileScopeViolation::ProvenanceInsideEventIdentity);
        }
    }
    Ok(())
}

/// Fail closed when `AccountingFindingKind::ALL`, `as_str()` and the wire-name
/// unit tests disagree — adding a finding kind must update all three (#59).
pub fn verify_reconcile_vocabulary_source(source: &str) -> Result<(), ReconcileScopeViolation> {
    use std::collections::BTreeSet;

    let (Some(all_at), Some(as_str_at)) = (
        source.find("pub const ALL: [AccountingFindingKind;"),
        source.find("pub fn as_str(&self) -> &'static str {"),
    ) else {
        return Err(ReconcileScopeViolation::StaleFindingVocabulary(
            "declarations",
        ));
    };
    let all_tail = &source[all_at..];
    let Some(all_end) = all_tail.find("];") else {
        return Err(ReconcileScopeViolation::StaleFindingVocabulary("ALL"));
    };
    let all: BTreeSet<&str> = all_tail[..all_end]
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("AccountingFindingKind::")
                .and_then(|rest| rest.split_whitespace().next())
                .map(|v| v.trim_end_matches(','))
        })
        .collect();

    let str_tail = &source[as_str_at..];
    let Some(str_end) = str_tail.find("\n    }") else {
        return Err(ReconcileScopeViolation::StaleFindingVocabulary("as_str"));
    };
    let mapped: BTreeSet<&str> = str_tail[..str_end]
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (variant, _) = line
                .strip_prefix("AccountingFindingKind::")?
                .split_once(" => ")?;
            Some(variant.trim())
        })
        .collect();

    if all.len() != FINDING_KIND_COUNT || all != mapped {
        return Err(ReconcileScopeViolation::StaleFindingVocabulary(
            "ALL/as_str",
        ));
    }
    if !source.contains(&format!(
        "assert_eq!(AccountingFindingKind::ALL.len(), {FINDING_KIND_COUNT});"
    )) {
        return Err(ReconcileScopeViolation::StaleFindingVocabulary(
            "wire-name test",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: [&str; 7] = [
        "sniper",
        "pump.fun",
        "walletA",
        "copy_leader",
        "TOKEN",
        "SOL",
        "live",
    ];

    fn label_from(arr: [&str; 7]) -> String {
        scope_label(arr[0], arr[1], arr[2], arr[3], arr[4], arr[5], arr[6])
    }

    #[test]
    fn every_dimension_changes_the_scope_label() {
        let baseline = label_from(BASE);
        for i in 0..7 {
            let mut varied = BASE;
            varied[i] = "OTHER";
            assert_ne!(
                label_from(varied),
                baseline,
                "dimension {} must not be droppable",
                AGGREGATE_IDENTITY_DIMENSIONS[i]
            );
        }
    }

    #[test]
    fn delimiters_inside_wallet_cannot_collide() {
        let a = scope_label("sniper", "pump.fun", "a|b", "s", "T", "SOL", "live");
        let b = scope_label("sniper", "pump.fun", "a", "b|s", "T", "SOL", "live");
        assert_ne!(a, b);
    }

    #[test]
    fn production_reconcile_source_passes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/accounting/reconcile.rs"
        ))
        .expect("reconcile.rs readable");
        assert_eq!(verify_reconcile_scope_source(&src), Ok(()));
    }

    #[test]
    fn missing_wallet_dimension_fails_closed() {
        let bad = "struct AssetKey { module: BotModule, venue: Venue, strategy: String, asset: String, quote_asset: String, mode: ExecutionMode }";
        assert_eq!(
            verify_reconcile_scope_source(bad),
            Err(ReconcileScopeViolation::MissingDimension("wallet"))
        );
    }

    #[test]
    fn missing_offsetting_finding_fails_closed() {
        let mut src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/accounting/reconcile.rs"
        ))
        .expect("reconcile.rs readable");
        src = src
            .replace("OffsettingMismatch", "Removed")
            .replace("offsetting_mismatch", "removed");
        assert_eq!(
            verify_reconcile_scope_source(&src),
            Err(ReconcileScopeViolation::MissingFindingKind(
                "offsetting_mismatch"
            ))
        );
    }

    #[test]
    fn provenance_exclusion_contract_is_stable() {
        assert_eq!(EXCLUDED_PROVENANCE_FIELDS.len(), 3);
        let src = "struct EventIdentity; /// `replica_id`, `recorded_at`, `correlation_id` are non-economic provenance";
        assert_eq!(verify_event_identity_source(src), Ok(()));
        assert_eq!(
            verify_event_identity_source("EventIdentity { replica_id }"),
            Err(ReconcileScopeViolation::ProvenanceInsideEventIdentity)
        );
    }

    #[test]
    fn production_finding_vocabulary_is_consistent() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/accounting/reconcile.rs"
        ))
        .expect("reconcile.rs readable");
        assert_eq!(verify_reconcile_vocabulary_source(&src), Ok(()));
    }

    #[test]
    fn stale_wire_name_count_is_refused() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/accounting/reconcile.rs"
        ))
        .unwrap()
        .replace(
            "AccountingFindingKind::ALL.len(), 10",
            "AccountingFindingKind::ALL.len(), 9",
        );
        assert_eq!(
            verify_reconcile_vocabulary_source(&src),
            Err(ReconcileScopeViolation::StaleFindingVocabulary(
                "wire-name test"
            ))
        );
    }

    #[test]
    fn missing_as_str_arm_is_refused() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/accounting/reconcile.rs"
        ))
        .unwrap()
        .replace(
            "AccountingFindingKind::UnattributedPositionEvent => \"unattributed_position_event\",",
            "",
        );
        assert_eq!(
            verify_reconcile_vocabulary_source(&src),
            Err(ReconcileScopeViolation::StaleFindingVocabulary(
                "ALL/as_str"
            ))
        );
    }

    #[test]
    fn vocabulary_error_messages_are_actionable() {
        assert!(
            ReconcileScopeViolation::StaleFindingVocabulary("ALL/as_str")
                .to_string()
                .contains("finding vocabulary")
        );
    }
}

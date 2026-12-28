//! Fail-closed attribution gate for accounting reconciliation
//! (`docs/KNOWN-LIMITATIONS.md` #59, A028).
//!
//! `offsetting_mismatch` replays inventory-moving ledger events per
//! `position_id` inside an aggregate scope whose TOTAL already agrees. An
//! event journaled WITHOUT a `position_id` cannot be attributed, so it stays
//! in the scope total only. When two module positions share that scope and
//! their errors cancel, missing ids can therefore leave a genuine offsetting
//! pair completely invisible.
//!
//! This `std`-only policy decides when that blind spot must be surfaced as a
//! distinct `unattributed_position_event` finding. It is deliberately narrow:
//! * only when the aggregate total already agrees (otherwise
//!   `quantity_mismatch` owns the fact — no double counting);
//! * only when at least two candidate positions exist in the scope (one-sided
//!   errors are an aggregate finding too);
//! * only when at least one inventory-moving event in the scope has no
//!   `position_id`.
//!
//! The finding is `reported`, never repaired: inventing a `position_id` for a
//! legacy event would fabricate money attribution. An operator must backfill
//! ids from authoritative records.

/// Minimum number of distinct positions in one scope for offsetting errors to
/// be possible.
pub const MIN_POSITIONS_FOR_OFFSET_RISK: usize = 2;

/// Side of an inventory-moving event, mirroring `EventSide` without pulling
/// the accounting crate into this `std`-only policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
}

/// What reconciliation must do about attribution inside an agreeing scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributionDisposition {
    /// Every inventory-moving event carries a `position_id`; the per-position
    /// offsetting check ran on complete evidence.
    Attributable,
    /// The scope total agrees and >= 2 positions exist, but at least one
    /// inventory-moving event has no `position_id`: offsetting cannot be
    /// ruled out, so report the blind spot.
    ReportUnattributed,
    /// Either the aggregate total disagrees (`quantity_mismatch` owns it) or
    /// fewer than two positions exist in the scope (a one-sided error is an
    /// aggregate fact). Reporting here would double-count or add noise.
    AggregateOwns,
}

impl AttributionDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            AttributionDisposition::Attributable => "attributable",
            AttributionDisposition::ReportUnattributed => "report_unattributed",
            AttributionDisposition::AggregateOwns => "aggregate_owns",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "attributable" => Some(AttributionDisposition::Attributable),
            "report_unattributed" => Some(AttributionDisposition::ReportUnattributed),
            "aggregate_owns" => Some(AttributionDisposition::AggregateOwns),
            _ => None,
        }
    }

    /// True only when the operator is asked to backfill missing ids.
    pub fn requires_operator_backfill(self) -> bool {
        self == AttributionDisposition::ReportUnattributed
    }
}

/// Measured attribution state of one agreeing aggregate scope.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeAttribution {
    pub disposition: AttributionDisposition,
    pub position_count: usize,
    pub unattributed_count: usize,
    /// Sum of absolute quantities of the unattributed events (non-finite
    /// quantities are ignored rather than poisoning the reported number).
    pub unattributed_abs_qty: f64,
}

/// Classify attribution for one scope whose aggregate total already agrees.
///
/// `unattributed` holds `(quantity, side)` for each inventory-moving event in
/// this scope with `position_id == None`, in journal order. No id is invented
/// and no quantity is redistributed.
pub fn classify_scope_attribution(
    scope_total_agrees: bool,
    position_count: usize,
    unattributed: &[(f64, Side)],
) -> ScopeAttribution {
    let unattributed_abs_qty: f64 = unattributed
        .iter()
        .map(|(q, _)| if q.is_finite() { q.abs() } else { 0.0 })
        .sum();
    let disposition = if !scope_total_agrees || position_count < MIN_POSITIONS_FOR_OFFSET_RISK {
        AttributionDisposition::AggregateOwns
    } else if unattributed.is_empty() {
        AttributionDisposition::Attributable
    } else {
        AttributionDisposition::ReportUnattributed
    };
    ScopeAttribution {
        disposition,
        position_count,
        unattributed_count: unattributed.len(),
        unattributed_abs_qty,
    }
}

/// Stable label of the finding produced by [`AttributionDisposition::ReportUnattributed`].
pub const FINDING_KIND: &str = "unattributed_position_event";

/// Human-readable detail for the finding. States exactly what is missing and
/// why the clean aggregate total is not proof of per-position agreement.
pub fn finding_detail(scope_detail: &str, attribution: &ScopeAttribution) -> String {
    format!(
        "offsetting check cannot be completed in scope [{}]: {} candidate positions but {} inventory-moving ledger events have no position_id (abs qty {:.8}); the scope total agrees, so quantity_mismatch stays silent while an offsetting pair may be hidden — backfill ids from authoritative records, never invent them",
        scope_detail,
        attribution.position_count,
        attribution.unattributed_count,
        attribution.unattributed_abs_qty
    )
}

/// Reconciliation never repairs an unattributed event.
pub fn should_auto_backfill(_attribution: &ScopeAttribution) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_disposition_has_a_stable_parseable_label() {
        for d in [
            AttributionDisposition::Attributable,
            AttributionDisposition::ReportUnattributed,
            AttributionDisposition::AggregateOwns,
        ] {
            assert_eq!(AttributionDisposition::parse(d.as_str()), Some(d));
        }
        assert_eq!(AttributionDisposition::parse("unknown"), None);
        assert_eq!(FINDING_KIND, "unattributed_position_event");
    }

    #[test]
    fn agreeing_multi_position_scope_with_missing_id_is_reported() {
        let a = classify_scope_attribution(true, 2, &[(10.0, Side::Buy), (3.5, Side::Sell)]);
        assert_eq!(a.disposition, AttributionDisposition::ReportUnattributed);
        assert!(a.disposition.requires_operator_backfill());
        assert_eq!(a.unattributed_count, 2);
        assert!((a.unattributed_abs_qty - 13.5).abs() < 1e-12);
        assert!(!should_auto_backfill(&a));
        let detail = finding_detail("wallet=w strategy=s quote=USDC", &a);
        assert!(detail.contains("no position_id"));
        assert!(detail.contains("never invent them"));
    }

    #[test]
    fn agreeing_multi_position_scope_with_all_ids_is_attributable() {
        let a = classify_scope_attribution(true, 3, &[]);
        assert_eq!(a.disposition, AttributionDisposition::Attributable);
        assert!(!a.disposition.requires_operator_backfill());
        assert_eq!(a.unattributed_count, 0);
        assert_eq!(a.unattributed_abs_qty, 0.0);
    }

    #[test]
    fn aggregate_mismatch_owns_the_fact_no_double_count() {
        let a = classify_scope_attribution(false, 2, &[(5.0, Side::Buy)]);
        assert_eq!(a.disposition, AttributionDisposition::AggregateOwns);
        assert!(!a.disposition.requires_operator_backfill());
        assert_eq!(a.unattributed_count, 1);
    }

    #[test]
    fn single_position_scope_does_not_report_missing_id() {
        let a = classify_scope_attribution(true, 1, &[(7.0, Side::Sell)]);
        assert_eq!(a.disposition, AttributionDisposition::AggregateOwns);
        assert_eq!(a.unattributed_count, 1);
    }

    #[test]
    fn non_finite_quantities_do_not_poison_reported_sum() {
        let a = classify_scope_attribution(
            true,
            2,
            &[
                (2.0, Side::Buy),
                (f64::NAN, Side::Sell),
                (f64::INFINITY, Side::Buy),
            ],
        );
        assert_eq!(a.disposition, AttributionDisposition::ReportUnattributed);
        assert_eq!(a.unattributed_count, 3);
        assert!((a.unattributed_abs_qty - 2.0).abs() < 1e-12);
    }
}

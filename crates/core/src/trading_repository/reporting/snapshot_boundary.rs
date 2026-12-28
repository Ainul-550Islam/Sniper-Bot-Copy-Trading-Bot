//! Snapshot-boundary classification for composed tenant reports
//! (`docs/KNOWN-LIMITATIONS.md` #33).
//!
//! `TenantPnlReport::by_symbol` and `realized_between` share one SQL snapshot,
//! but `TenantReportingRepo::summary` composes four sections (orders,
//! positions, executions, realized PnL) from four independent pool queries. A
//! fill landing between those reads can make the composed response mix state
//! from different instants. This `std`-only module makes that boundary
//! explicit instead of implying a single transactional snapshot:
//!
//! * every section carries the exported PostgreSQL snapshot id it read under;
//! * only if ALL sections share one identical, non-blank snapshot id is the
//!   composed report classified as [`SnapshotConsistency::SingleSnapshot`];
//! * otherwise it is [`SnapshotConsistency::ComposedMixed`] — never silently
//!   promoted to "consistent";
//! * malformed clocks or missing sections fail closed as
//!   [`SnapshotConsistency::Malformed`].

/// When one composed-report section observed its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionBoundary {
    pub section: &'static str,
    /// Exported PostgreSQL snapshot id (`pg_export_snapshot()`), when the
    /// section ran inside a shared snapshot transaction.
    pub snapshot_id: Option<String>,
    /// Unix ms when the section's query completed.
    pub observed_at_ms: i64,
}

/// Time envelope plus per-section snapshot identities for one composed report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBoundary {
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub sections: Vec<SectionBoundary>,
}

/// Honest consistency verdict for a composed report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotConsistency {
    /// Every section read under the same exported PostgreSQL snapshot.
    SingleSnapshot(String),
    /// Sections were read independently; no single-snapshot claim is allowed.
    ComposedMixed,
    /// Malformed envelope or section data; never classify as consistent.
    Malformed,
}

impl SnapshotBoundary {
    pub fn classify(&self) -> SnapshotConsistency {
        classify_snapshot_boundary(self)
    }
}

/// Classify a composed report's snapshot boundary.
pub fn classify_snapshot_boundary(boundary: &SnapshotBoundary) -> SnapshotConsistency {
    if boundary.started_at_ms <= 0
        || boundary.ended_at_ms < boundary.started_at_ms
        || boundary.sections.is_empty()
    {
        return SnapshotConsistency::Malformed;
    }
    let mut shared: Option<&str> = None;
    for section in &boundary.sections {
        if section.section.trim().is_empty()
            || section.observed_at_ms < boundary.started_at_ms
            || section.observed_at_ms > boundary.ended_at_ms
        {
            return SnapshotConsistency::Malformed;
        }
        let Some(id) = section.snapshot_id.as_deref() else {
            return SnapshotConsistency::ComposedMixed;
        };
        if id.trim().is_empty() {
            return SnapshotConsistency::Malformed;
        }
        match shared {
            None => shared = Some(id),
            Some(first) if first != id => return SnapshotConsistency::ComposedMixed,
            Some(_) => {}
        }
    }
    match shared {
        Some(id) => SnapshotConsistency::SingleSnapshot(id.to_string()),
        None => SnapshotConsistency::Malformed,
    }
}

/// Start a read-only `REPEATABLE READ` transaction for a single composed view.
pub const SQL_BEGIN_REPEATABLE_READ_READ_ONLY: &str =
    "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Export the current transaction's snapshot id so follower transactions can
/// join it with `SET TRANSACTION SNAPSHOT '<id>'`.
pub const SQL_EXPORT_SNAPSHOT: &str = "SELECT pg_export_snapshot() AS snapshot";

#[cfg(test)]
mod tests {
    use super::*;

    fn section(name: &'static str, id: Option<&str>, at_ms: i64) -> SectionBoundary {
        SectionBoundary {
            section: name,
            snapshot_id: id.map(str::to_string),
            observed_at_ms: at_ms,
        }
    }

    fn boundary(sections: Vec<SectionBoundary>) -> SnapshotBoundary {
        SnapshotBoundary {
            started_at_ms: 1_000,
            ended_at_ms: 2_000,
            sections,
        }
    }

    #[test]
    fn all_sections_sharing_one_exported_snapshot_are_consistent() {
        let b = boundary(vec![
            section("orders", Some("000003A8-1"), 1_100),
            section("positions", Some("000003A8-1"), 1_200),
            section("executions", Some("000003A8-1"), 1_300),
            section("pnl", Some("000003A8-1"), 1_400),
        ]);
        assert_eq!(
            b.classify(),
            SnapshotConsistency::SingleSnapshot("000003A8-1".into())
        );
    }

    #[test]
    fn independent_pool_queries_are_explicitly_composed_mixed() {
        let b = boundary(vec![
            section("orders", None, 1_100),
            section("positions", None, 1_200),
            section("executions", None, 1_300),
            section("pnl", None, 1_400),
        ]);
        assert_eq!(b.classify(), SnapshotConsistency::ComposedMixed);
    }

    #[test]
    fn mixed_exported_snapshot_ids_are_composed_mixed() {
        let b = boundary(vec![
            section("orders", Some("snap-1"), 1_100),
            section("positions", Some("snap-2"), 1_200),
        ]);
        assert_eq!(b.classify(), SnapshotConsistency::ComposedMixed);
    }

    #[test]
    fn missing_snapshot_id_on_one_section_is_composed_mixed() {
        let b = boundary(vec![
            section("orders", Some("snap-1"), 1_100),
            section("positions", None, 1_200),
        ]);
        assert_eq!(b.classify(), SnapshotConsistency::ComposedMixed);
    }

    #[test]
    fn malformed_envelopes_fail_closed() {
        let bad_start = SnapshotBoundary {
            started_at_ms: 0,
            ended_at_ms: 2_000,
            sections: vec![section("orders", Some("s"), 1_100)],
        };
        assert_eq!(bad_start.classify(), SnapshotConsistency::Malformed);
        let reversed = SnapshotBoundary {
            started_at_ms: 2_000,
            ended_at_ms: 1_000,
            sections: vec![section("orders", Some("s"), 1_100)],
        };
        assert_eq!(reversed.classify(), SnapshotConsistency::Malformed);
        let empty = boundary(vec![]);
        assert_eq!(empty.classify(), SnapshotConsistency::Malformed);
    }

    #[test]
    fn out_of_envelope_section_observations_fail_closed() {
        let b = boundary(vec![section("orders", Some("s"), 999)]);
        assert_eq!(b.classify(), SnapshotConsistency::Malformed);
        let b = boundary(vec![section("orders", Some("s"), 2_001)]);
        assert_eq!(b.classify(), SnapshotConsistency::Malformed);
        let b = boundary(vec![SectionBoundary {
            section: " ",
            snapshot_id: Some("s".into()),
            observed_at_ms: 1_100,
        }]);
        assert_eq!(b.classify(), SnapshotConsistency::Malformed);
    }

    #[test]
    fn blank_snapshot_id_fails_closed() {
        let b = boundary(vec![section("orders", Some("  "), 1_100)]);
        assert_eq!(b.classify(), SnapshotConsistency::Malformed);
    }

    #[test]
    fn sql_contracts_declare_repeatable_read_and_snapshot_export() {
        assert!(SQL_BEGIN_REPEATABLE_READ_READ_ONLY.contains("REPEATABLE READ READ ONLY"));
        assert!(SQL_EXPORT_SNAPSHOT.contains("pg_export_snapshot()"));
    }
}

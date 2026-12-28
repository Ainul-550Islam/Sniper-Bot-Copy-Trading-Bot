//! Startup source guard for the #33 single-snapshot composed report wire.
//!
//! `TenantReportingRepo::summary_with_boundary` must read all four dashboard
//! sections under ONE exported PostgreSQL `REPEATABLE READ READ ONLY`
//! snapshot, on ONE transaction connection, with the acting tenant's RLS
//! context bound transaction-locally. This `std`-only guard pins those
//! production statements so a future refactor back to independent pool
//! queries (or a blank/unverified snapshot id) fails closed at startup
//! instead of silently reintroducing mixed-state reports.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotWiringViolation {
    /// A required statement/call is missing from the production source.
    MissingContract(&'static str),
    /// An explicitly forbidden pattern (independent parallel pool queries)
    /// reappeared in the orchestrating repository.
    ForbiddenContract(&'static str),
}

impl std::fmt::Display for SnapshotWiringViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "single-snapshot reporting contract missing: {needle}")
            }
            Self::ForbiddenContract(needle) => {
                write!(f, "single-snapshot reporting contract violated: {needle}")
            }
        }
    }
}

impl std::error::Error for SnapshotWiringViolation {}

/// Verify the whole #33 wire: one read-only repeatable-read transaction,
/// exported snapshot id stamped on every section, all four section queries
/// on that same connection, tenant GUC bound, and startup enforcement.
pub fn verify_summary_snapshot_wiring_source(
    report_mod_src: &str,
    orders_src: &str,
    positions_src: &str,
    executions_src: &str,
    pnl_src: &str,
    boundary_src: &str,
    main_src: &str,
) -> Result<(), SnapshotWiringViolation> {
    for needle in [
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
        "SELECT set_config('app.org_id', $1, true)",
        "SELECT pg_export_snapshot() AS snapshot",
        "self.db.pool().begin().await?",
        "self.orders.summary_on(scope, &mut tx).await",
        "self.positions.summary_on(scope, &mut tx).await",
        ".stats_between_on(scope, since, until, &mut tx)",
        ".realized_between_on(scope, since, until, &mut tx)",
        "snapshot_id: Some(snapshot_id.clone())",
        "SnapshotConsistency::SingleSnapshot(snapshot_id.clone())",
        "tx.commit().await?",
        "current_request_tenant()",
        "RepositoryError::TenantMismatch",
        "classify_snapshot_boundary",
    ] {
        // `classify_snapshot_boundary` lives in the boundary module; every
        // other needle must appear in the orchestrating report module.
        let haystack = if needle == "classify_snapshot_boundary" {
            boundary_src
        } else {
            report_mod_src
        };
        if !haystack.contains(needle) {
            return Err(SnapshotWiringViolation::MissingContract(needle));
        }
    }
    if report_mod_src.contains("tokio::join!") {
        return Err(SnapshotWiringViolation::ForbiddenContract("tokio::join!"));
    }
    for (name, src, needle) in [
        ("orders", orders_src, "pub(crate) async fn summary_on("),
        (
            "positions",
            positions_src,
            "pub(crate) async fn summary_on(",
        ),
        (
            "executions",
            executions_src,
            "pub(crate) async fn stats_between_on(",
        ),
        (
            "realized_pnl",
            pnl_src,
            "pub(crate) async fn realized_between_on(",
        ),
    ] {
        if !src.contains(needle) || !src.contains("fetch_one(&mut *conn)") {
            return Err(SnapshotWiringViolation::MissingContract(match name {
                "orders" | "positions" => "section *_on(&mut PgConnection) reader",
                "executions" => "executions stats_between_on(&mut PgConnection)",
                _ => "realized_between_on(&mut PgConnection)",
            }));
        }
        if !src.contains("WHERE organization_id = $1")
            && !src.contains("WHERE p.organization_id = $1")
        {
            return Err(SnapshotWiringViolation::MissingContract(
                "tenant-scoped SQL predicate",
            ));
        }
    }
    if !boundary_src.contains("SingleSnapshot")
        || !boundary_src.contains("ComposedMixed")
        || !boundary_src.contains("Malformed")
    {
        return Err(SnapshotWiringViolation::MissingContract(
            "SnapshotConsistency vocabulary",
        ));
    }
    if !main_src.contains("verify_summary_snapshot_wiring_source(") {
        return Err(SnapshotWiringViolation::MissingContract(
            "verify_summary_snapshot_wiring_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn main_src() -> String {
        std::fs::read_to_string(format!(
            "{}/../server/src/main.rs",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("main.rs readable")
    }

    fn verify_with(report: &str) -> Result<(), SnapshotWiringViolation> {
        verify_summary_snapshot_wiring_source(
            report,
            &src("trading_repository/reporting/orders.rs"),
            &src("trading_repository/reporting/positions.rs"),
            &src("trading_repository/reporting/executions.rs"),
            &src("trading_repository/reporting/pnl.rs"),
            &src("trading_repository/reporting/snapshot_boundary.rs"),
            &main_src(),
        )
    }

    #[test]
    fn production_composed_report_wiring_holds() {
        assert_eq!(
            verify_with(&src("trading_repository/reporting/mod.rs")),
            Ok(())
        );
    }

    #[test]
    fn repeatable_read_isolation_is_required() {
        let bad = src("trading_repository/reporting/mod.rs").replace(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "",
        );
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"
            ))
        );
    }

    #[test]
    fn exported_snapshot_is_required() {
        let bad = src("trading_repository/reporting/mod.rs")
            .replace("SELECT pg_export_snapshot() AS snapshot", "");
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                "SELECT pg_export_snapshot() AS snapshot"
            ))
        );
    }

    #[test]
    fn transaction_local_tenant_guc_is_required() {
        let bad = src("trading_repository/reporting/mod.rs")
            .replace("SELECT set_config('app.org_id', $1, true)", "");
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                "SELECT set_config('app.org_id', $1, true)"
            ))
        );
    }

    #[test]
    fn every_section_must_share_the_exported_snapshot() {
        let bad = src("trading_repository/reporting/mod.rs")
            .replace(".realized_between_on(scope, since, until, &mut tx)", "");
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                ".realized_between_on(scope, since, until, &mut tx)"
            ))
        );
    }

    #[test]
    fn blank_snapshot_stamping_is_refused() {
        let bad = src("trading_repository/reporting/mod.rs").replace(
            "snapshot_id: Some(snapshot_id.clone())",
            "snapshot_id: None",
        );
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                "snapshot_id: Some(snapshot_id.clone())"
            ))
        );
    }

    #[test]
    fn independent_parallel_section_queries_are_refused() {
        let bad = format!(
            "{}\ntokio::join!",
            src("trading_repository/reporting/mod.rs")
        );
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::ForbiddenContract("tokio::join!"))
        );
    }

    #[test]
    fn unnamed_snapshot_boundary_verification_is_required() {
        let bad = src("trading_repository/reporting/mod.rs").replace(
            "SnapshotConsistency::SingleSnapshot(snapshot_id.clone())",
            "other",
        );
        assert_eq!(
            verify_with(&bad),
            Err(SnapshotWiringViolation::MissingContract(
                "SnapshotConsistency::SingleSnapshot(snapshot_id.clone())"
            ))
        );
    }

    #[test]
    fn missing_section_connection_reader_is_refused() {
        let bad = src("trading_repository/reporting/orders.rs")
            .replace("pub(crate) async fn summary_on(", "fn removed(");
        assert_eq!(
            verify_summary_snapshot_wiring_source(
                &src("trading_repository/reporting/mod.rs"),
                &bad,
                &src("trading_repository/reporting/positions.rs"),
                &src("trading_repository/reporting/executions.rs"),
                &src("trading_repository/reporting/pnl.rs"),
                &src("trading_repository/reporting/snapshot_boundary.rs"),
                &main_src(),
            ),
            Err(SnapshotWiringViolation::MissingContract(
                "section *_on(&mut PgConnection) reader"
            ))
        );
    }

    #[test]
    fn startup_assert_is_required() {
        let bad = main_src().replace("verify_summary_snapshot_wiring_source(", "");
        assert_eq!(
            verify_summary_snapshot_wiring_source(
                &src("trading_repository/reporting/mod.rs"),
                &src("trading_repository/reporting/orders.rs"),
                &src("trading_repository/reporting/positions.rs"),
                &src("trading_repository/reporting/executions.rs"),
                &src("trading_repository/reporting/pnl.rs"),
                &src("trading_repository/reporting/snapshot_boundary.rs"),
                &bad,
            ),
            Err(SnapshotWiringViolation::MissingContract(
                "verify_summary_snapshot_wiring_source("
            ))
        );
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(SnapshotWiringViolation::MissingContract("x")
            .to_string()
            .contains("single-snapshot reporting contract missing"));
        assert!(SnapshotWiringViolation::ForbiddenContract("tokio::join!")
            .to_string()
            .contains("violated"));
    }
}

//! Intent-link integrity gate for fee projections
//! (`docs/KNOWN-LIMITATIONS.md` #48/#49).
//!
//! `TenantFeeProjectionStore::record` allowed a projection row with
//! `intent_id IS NULL`, bypassing the frozen intent-time fee policy check that
//! `record_for_intent` performs. Such unlinked rows can inflate per-surface fee
//! projections without any evidence of a frozen policy (and still are NOT
//! settled revenue).
//!
//! This `std`-only module provides:
//!
//! * [`ProjectionLinkPolicy`] — legacy compatibility vs strict intent-only;
//! * [`check_projection_write`] — refuses write attempts lacking an intent id;
//! * [`check_revenue_rows`] — refuses to include legacy unlinked rows in a
//!   strict revenue-scope read;
//! * [`SQL_COUNT_UNLINKED_PROJECTIONS`] and
//!   [`SQL_INSERT_PROJECTION_INTENT_GUARDED`] — matching SQL-level defence.
//!
//! A projected fee is still only a projection: nothing here establishes a
//! confirmed chain receipt, venue payout, or global ledger posting.

/// Whether a fee projection must be linked to a frozen intent policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionLinkPolicy {
    /// Legacy path: unlinked rows permitted (for old callers/fixtures).
    LegacyAllowUnlinked,
    /// Strict path: every projection must name a non-blank intent id.
    StrictIntentOnly,
}

impl ProjectionLinkPolicy {
    pub fn is_strict(self) -> bool {
        matches!(self, ProjectionLinkPolicy::StrictIntentOnly)
    }
}

/// Why an intent-link check denied a write or a revenue read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionLinkDeny {
    /// Strict policy and no intent id was supplied.
    MissingIntentId,
    /// Strict policy and the intent id was empty/whitespace.
    BlankIntentId,
    /// Strict revenue read found a legacy unlinked row in scope.
    UnlinkedRowInScope,
}

impl ProjectionLinkDeny {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectionLinkDeny::MissingIntentId => "missing_intent_id",
            ProjectionLinkDeny::BlankIntentId => "blank_intent_id",
            ProjectionLinkDeny::UnlinkedRowInScope => "unlinked_row_in_scope",
        }
    }
}

/// Validate the intent link on a projection write. Returns the canonical
/// (trimmed) optional intent id for the durable row.
pub fn check_projection_write(
    policy: ProjectionLinkPolicy,
    intent_id: Option<&str>,
) -> Result<Option<&str>, ProjectionLinkDeny> {
    match intent_id {
        None if policy.is_strict() => Err(ProjectionLinkDeny::MissingIntentId),
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                if policy.is_strict() {
                    return Err(ProjectionLinkDeny::BlankIntentId);
                }
                return Ok(None);
            }
            Ok(Some(trimmed))
        }
    }
}

/// Minimal identity of a durable projection row as seen by a revenue read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionRowLink {
    pub charge_id: String,
    pub intent_id: Option<String>,
}

/// Validate every row in a revenue scope. Returns the number of linked rows.
/// In strict mode, a single unlinked row denies the whole scope rather than
/// silently mixing unattributed projections into a revenue figure.
pub fn check_revenue_rows(
    policy: ProjectionLinkPolicy,
    rows: &[ProjectionRowLink],
) -> Result<usize, ProjectionLinkDeny> {
    let mut linked = 0usize;
    for row in rows {
        let ok = row
            .intent_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if ok {
            linked += 1;
        } else if policy.is_strict() {
            return Err(ProjectionLinkDeny::UnlinkedRowInScope);
        }
    }
    Ok(linked)
}

/// Count legacy unlinked rows in one tenant/mode/asset revenue scope.
pub const SQL_COUNT_UNLINKED_PROJECTIONS: &str = "SELECT COUNT(*)::bigint AS n \
    FROM public.platform_fee_projections \
    WHERE organization_id = $1 AND mode = $2 AND asset = $3 \
      AND (intent_id IS NULL OR btrim(intent_id) = '')";

/// The strict revenue-scope count and totals must share one snapshot so an
/// unlinked row inserted mid-read cannot slip past the count into the totals.
pub const SQL_BEGIN_REPEATABLE_READ_READ_ONLY: &str =
    "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Insert one fee projection, refusing an unlinked row at the SQL layer too.
/// Uses a `SELECT ... WHERE` source so a NULL/blank `$10` inserts zero rows;
/// callers must still map a 0-row insert to an error rather than a replay.
pub const SQL_INSERT_PROJECTION_INTENT_GUARDED: &str = "\
    INSERT INTO public.platform_fee_projections \
        (organization_id, charge_id, surface, mode, asset, fee_micros, \
         charge, tenant_entry, platform_projection, intent_id) \
    SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10 \
      FROM (SELECT 1 AS allow) gate \
     WHERE $10::text IS NOT NULL AND btrim($10::text) <> '' \
    ON CONFLICT (organization_id, charge_id) DO NOTHING \
    RETURNING charge_id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictRevenueViolation {
    /// A required source contract needle is missing.
    MissingContract(&'static str),
    /// The unlinked-row count and totals are read in separate transactions.
    SplitSnapshotRead,
}

impl std::fmt::Display for StrictRevenueViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "strict fee revenue read contract missing: {needle}")
            }
            Self::SplitSnapshotRead => f.write_str(
                "strict fee revenue count and totals must share one REPEATABLE READ snapshot",
            ),
        }
    }
}

impl std::error::Error for StrictRevenueViolation {}

/// Pin the strict revenue-scope read so the unlinked-row count and the
/// per-surface totals cannot drift apart across two transactions.
pub fn verify_strict_revenue_read_source(
    fee_src: &str,
    main_src: &str,
) -> Result<(), StrictRevenueViolation> {
    if fee_src.contains("self.totals_by_surface(") {
        return Err(StrictRevenueViolation::SplitSnapshotRead);
    }
    for needle in [
        "pub async fn totals_by_surface_strict(",
        SQL_BEGIN_REPEATABLE_READ_READ_ONLY,
        "SQL_COUNT_UNLINKED_PROJECTIONS",
        "totals_by_surface_in(&mut tx, org, mode_label, asset)",
        "RepositoryError::Conflict(\"unlinked_fee_projection\")",
        "fn totals_by_surface_in(",
    ] {
        if !fee_src.contains(needle) {
            return Err(StrictRevenueViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_strict_revenue_read_source(") {
        return Err(StrictRevenueViolation::MissingContract(
            "verify_strict_revenue_read_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(charge_id: &str, intent_id: Option<&str>) -> ProjectionRowLink {
        ProjectionRowLink {
            charge_id: charge_id.into(),
            intent_id: intent_id.map(str::to_string),
        }
    }

    #[test]
    fn strict_write_requires_a_non_blank_intent_id() {
        let strict = ProjectionLinkPolicy::StrictIntentOnly;
        assert_eq!(
            check_projection_write(strict, None),
            Err(ProjectionLinkDeny::MissingIntentId)
        );
        assert_eq!(
            check_projection_write(strict, Some("  ")),
            Err(ProjectionLinkDeny::BlankIntentId)
        );
        assert_eq!(
            check_projection_write(strict, Some(" intent-1 ")),
            Ok(Some("intent-1"))
        );
    }

    #[test]
    fn legacy_write_preserves_optional_intent_id() {
        let legacy = ProjectionLinkPolicy::LegacyAllowUnlinked;
        assert_eq!(check_projection_write(legacy, None), Ok(None));
        assert_eq!(check_projection_write(legacy, Some("  ")), Ok(None));
        assert_eq!(
            check_projection_write(legacy, Some("intent-2")),
            Ok(Some("intent-2"))
        );
    }

    #[test]
    fn strict_revenue_read_refuses_any_unlinked_row() {
        let strict = ProjectionLinkPolicy::StrictIntentOnly;
        assert_eq!(
            check_revenue_rows(strict, &[row("c1", Some("i1")), row("c2", None)]),
            Err(ProjectionLinkDeny::UnlinkedRowInScope)
        );
        assert_eq!(
            check_revenue_rows(strict, &[row("c1", Some("i1")), row("c2", Some(" "))]),
            Err(ProjectionLinkDeny::UnlinkedRowInScope)
        );
        assert_eq!(
            check_revenue_rows(strict, &[row("c1", Some("i1")), row("c2", Some("i2"))]),
            Ok(2)
        );
        assert_eq!(check_revenue_rows(strict, &[]), Ok(0));
    }

    #[test]
    fn legacy_revenue_read_counts_only_linked_rows_without_denying() {
        let legacy = ProjectionLinkPolicy::LegacyAllowUnlinked;
        assert_eq!(
            check_revenue_rows(legacy, &[row("c1", Some("i1")), row("c2", None)]),
            Ok(1)
        );
    }

    #[test]
    fn deny_labels_are_stable() {
        assert_eq!(
            ProjectionLinkDeny::MissingIntentId.as_str(),
            "missing_intent_id"
        );
        assert_eq!(
            ProjectionLinkDeny::BlankIntentId.as_str(),
            "blank_intent_id"
        );
        assert_eq!(
            ProjectionLinkDeny::UnlinkedRowInScope.as_str(),
            "unlinked_row_in_scope"
        );
    }

    #[test]
    fn sql_guards_match_the_policy() {
        assert!(SQL_COUNT_UNLINKED_PROJECTIONS.contains("intent_id IS NULL"));
        assert!(SQL_COUNT_UNLINKED_PROJECTIONS.contains("btrim(intent_id) = ''"));
        assert!(SQL_COUNT_UNLINKED_PROJECTIONS.contains("organization_id = $1"));
        assert!(SQL_BEGIN_REPEATABLE_READ_READ_ONLY.contains("REPEATABLE READ READ ONLY"));
        assert!(SQL_INSERT_PROJECTION_INTENT_GUARDED.contains("btrim($10::text) <> ''"));
        assert!(SQL_INSERT_PROJECTION_INTENT_GUARDED
            .contains("ON CONFLICT (organization_id, charge_id) DO NOTHING"));
        for n in 1..=10 {
            assert!(SQL_INSERT_PROJECTION_INTENT_GUARDED.contains(&format!("${n}")));
        }
    }

    #[test]
    fn production_strict_revenue_read_shares_one_snapshot() {
        let fee = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_repository/platform_fee.rs"
        ))
        .expect("platform_fee.rs readable");
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .expect("main.rs readable");
        assert_eq!(verify_strict_revenue_read_source(&fee, &main), Ok(()));
    }

    #[test]
    fn split_snapshot_revenue_read_is_refused() {
        let fee = format!(
            "{}\nself.totals_by_surface(scope, mode, asset).await;\n",
            std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/trading_repository/platform_fee.rs"
            ))
            .unwrap()
        );
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        assert_eq!(
            verify_strict_revenue_read_source(&fee, &main),
            Err(StrictRevenueViolation::SplitSnapshotRead)
        );
    }

    #[test]
    fn strict_read_without_repeatable_read_is_refused() {
        let fee = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_repository/platform_fee.rs"
        ))
        .unwrap()
        .replace(SQL_BEGIN_REPEATABLE_READ_READ_ONLY, "");
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        assert_eq!(
            verify_strict_revenue_read_source(&fee, &main),
            Err(StrictRevenueViolation::MissingContract(
                SQL_BEGIN_REPEATABLE_READ_READ_ONLY
            ))
        );
    }

    #[test]
    fn strict_revenue_error_messages_are_actionable() {
        assert!(StrictRevenueViolation::SplitSnapshotRead
            .to_string()
            .contains("REPEATABLE READ"));
        assert!(StrictRevenueViolation::MissingContract("x")
            .to_string()
            .contains("strict fee revenue"));
    }
}

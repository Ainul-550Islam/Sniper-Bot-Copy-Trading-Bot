//! Balance identity and single-snapshot guard for tenant portfolio reads.
//!
//! Two independent defects were claimed in KNOWN-LIMITATIONS #32:
//!
//! 1. Wallet balance snapshots were selected per `(address, asset)`, dropping
//!    the chain dimension: two chains sharing an address and asset collapsed to
//!    one arbitrary row, under-reporting cash or letting a stale chain decide
//!    onboarding funding.
//! 2. The composed portfolio response mixed rows from separate PostgreSQL
//!    statements outside a repeatable-read transaction, so equity, cash,
//!    positions and realised PnL could describe different instants.
//!
//! This module encodes the invariants as executable, fail-closed checks. Every
//! SQL statement that selects "latest wallet balance" must select one row per
//! `(chain, address, asset)` with a deterministic `ts DESC, id DESC` tie-break,
//! be tenant-scoped, and use exact numeric valuation. Every multi-query
//! composition must be bound to one `pg_current_snapshot()` inside a single
//! `REPEATABLE READ READ ONLY` transaction. A violation returns an error and
//! the caller refuses to serve a composed money number.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalanceScopeViolation {
    MissingChainKey,
    MissingDeterministicTieBreak,
    TenantScopeMissing,
    FloatValuation,
    SnapshotIsolationMissing,
    EmptySnapshotSet,
    MultipleSnapshots,
    UnscopedRead,
}

impl fmt::Display for BalanceScopeViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::MissingChainKey => "latest balance must be selected per (chain, address, asset)",
            Self::MissingDeterministicTieBreak => {
                "latest balance must break ties deterministically with ORDER BY chain, address, asset, ts DESC, id DESC"
            }
            Self::TenantScopeMissing => "balance read must be scoped by organization_id = $1",
            Self::FloatValuation => "balance read must use exact numeric valuation",
            Self::SnapshotIsolationMissing => {
                "composed read must run in a REPEATABLE READ READ ONLY transaction"
            }
            Self::EmptySnapshotSet => "composed read has no recorded snapshot",
            Self::MultipleSnapshots => "composed read mixed more than one database snapshot",
            Self::UnscopedRead => "composed read is not tenant-scoped",
        };
        f.write_str(text)
    }
}

impl std::error::Error for BalanceScopeViolation {}

pub const BALANCE_IDENTITY_KEYS: &str = "chain, address, asset";
pub const BALANCE_TIE_BREAK: &str = "ts DESC, id DESC";
pub const SNAPSHOT_ISOLATION_SQL: &str =
    "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY";
pub const SNAPSHOT_PROBE_SQL: &str = "SELECT pg_current_snapshot()::text AS snapshot";

/// One query executed inside a composed portfolio read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBinding {
    pub snapshot: String,
    pub tenant_scoped: bool,
}

/// Remove whitespace so formatting changes cannot defeat the SQL invariants.
fn compact(sql: &str) -> String {
    sql.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Fail-closed verification of a latest-balance selection statement.
pub fn verify_balance_identity_sql(sql: &str) -> Result<(), BalanceScopeViolation> {
    let s = compact(sql);
    if s.contains("DISTINCTON(") {
        // The grouping list must be exactly the three identity dimensions.
        if !s.contains("DISTINCTON(chain,address,asset)") {
            return Err(BalanceScopeViolation::MissingChainKey);
        }
    } else if s.contains("MAX(") {
        // MAX(ts)-per-address conflation is never acceptable.
        return Err(BalanceScopeViolation::MissingChainKey);
    } else {
        return Err(BalanceScopeViolation::MissingChainKey);
    }

    if !s.contains("ORDERBYchain,address,asset,tsDESC,idDESC") {
        return Err(BalanceScopeViolation::MissingDeterministicTieBreak);
    }
    if !s.contains("organization_id=$1") {
        return Err(BalanceScopeViolation::TenantScopeMissing);
    }
    if s.contains("doubleprecision") || s.contains("::float") || s.contains("0.0") {
        return Err(BalanceScopeViolation::FloatValuation);
    }
    Ok(())
}

/// Fail-closed verification that every read composing one response sees the
/// same PostgreSQL MVCC snapshot, obtained after setting the isolation level.
pub fn verify_read_bindings(bindings: &[ReadBinding]) -> Result<(), BalanceScopeViolation> {
    let Some(first) = bindings.first() else {
        return Err(BalanceScopeViolation::EmptySnapshotSet);
    };
    if first.snapshot.trim().is_empty() {
        return Err(BalanceScopeViolation::EmptySnapshotSet);
    }
    for binding in bindings {
        if !binding.tenant_scoped {
            return Err(BalanceScopeViolation::UnscopedRead);
        }
        if binding.snapshot != first.snapshot {
            return Err(BalanceScopeViolation::MultipleSnapshots);
        }
    }
    Ok(())
}

pub fn verify_isolation_statement(sql: &str) -> Result<(), BalanceScopeViolation> {
    if compact(sql) == compact("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY") {
        Ok(())
    } else {
        Err(BalanceScopeViolation::SnapshotIsolationMissing)
    }
}

pub fn http_error_label(violation: BalanceScopeViolation) -> &'static str {
    match violation {
        BalanceScopeViolation::MissingChainKey
        | BalanceScopeViolation::MissingDeterministicTieBreak
        | BalanceScopeViolation::TenantScopeMissing
        | BalanceScopeViolation::FloatValuation => "balance_scope_violation",
        BalanceScopeViolation::SnapshotIsolationMissing
        | BalanceScopeViolation::EmptySnapshotSet
        | BalanceScopeViolation::MultipleSnapshots
        | BalanceScopeViolation::UnscopedRead => "portfolio_snapshot_violation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD_CASH_SQL: &str = "SELECT COALESCE(SUM(value_cents), 0)::bigint AS cash_cents FROM (SELECT DISTINCT ON (chain, address, asset) ROUND(COALESCE(usd_value_exact, usd_value::numeric, 0::numeric) * 100)::bigint AS value_cents FROM balance_snapshots WHERE organization_id = $1 ORDER BY chain, address, asset, ts DESC, id DESC) latest_balances";

    const GOOD_ONBOARDING_SQL: &str = "SELECT EXISTS (SELECT 1 FROM tenant_bindings b WHERE b.organization_id = $1 AND b.kind = 'wallet' AND b.active = true AND EXISTS (SELECT 1 FROM (SELECT DISTINCT ON (chain, address, asset) usd_value_exact, usd_value FROM balance_snapshots WHERE organization_id = $1 AND address = b.reference ORDER BY chain, address, asset, ts DESC, id DESC) latest WHERE COALESCE(latest.usd_value_exact, latest.usd_value::numeric, 0::numeric) > 0)) AS value";

    #[test]
    fn both_production_balance_queries_pass() {
        assert_eq!(verify_balance_identity_sql(GOOD_CASH_SQL), Ok(()));
        assert_eq!(verify_balance_identity_sql(GOOD_ONBOARDING_SQL), Ok(()));
    }

    #[test]
    fn missing_chain_key_fails_closed() {
        let bad = GOOD_CASH_SQL.replace("chain, address, asset", "address, asset");
        assert_eq!(
            verify_balance_identity_sql(&bad),
            Err(BalanceScopeViolation::MissingChainKey)
        );
    }

    #[test]
    fn legacy_max_ts_per_address_fails_closed() {
        let bad = "SELECT DISTINCT ON (address, asset) usd_value_exact FROM balance_snapshots WHERE organization_id = $1 AND ts = (SELECT MAX(ts) FROM balance_snapshots) ORDER BY address, asset";
        assert_eq!(
            verify_balance_identity_sql(bad),
            Err(BalanceScopeViolation::MissingChainKey)
        );
    }

    #[test]
    fn non_deterministic_tie_break_fails_closed() {
        let bad = GOOD_CASH_SQL.replace("ts DESC, id DESC", "ts DESC");
        assert_eq!(
            verify_balance_identity_sql(&bad),
            Err(BalanceScopeViolation::MissingDeterministicTieBreak)
        );
    }

    #[test]
    fn cross_tenant_sql_fails_closed() {
        let bad = GOOD_CASH_SQL.replace("organization_id = $1", "1 = 1");
        assert_eq!(
            verify_balance_identity_sql(&bad),
            Err(BalanceScopeViolation::TenantScopeMissing)
        );
    }

    #[test]
    fn float_valuation_fails_closed() {
        let bad = GOOD_CASH_SQL.replace("0::numeric", "0.0::double precision");
        assert_eq!(
            verify_balance_identity_sql(&bad),
            Err(BalanceScopeViolation::FloatValuation)
        );
    }

    #[test]
    fn one_snapshot_for_all_reads_passes() {
        let reads = vec![
            ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: true,
            },
            ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: true,
            },
            ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: true,
            },
            ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: true,
            },
        ];
        assert_eq!(verify_read_bindings(&reads), Ok(()));
    }

    #[test]
    fn mixed_snapshots_fail_closed() {
        let reads = vec![
            ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: true,
            },
            ReadBinding {
                snapshot: "1:11:".into(),
                tenant_scoped: true,
            },
        ];
        assert_eq!(
            verify_read_bindings(&reads),
            Err(BalanceScopeViolation::MultipleSnapshots)
        );
    }

    #[test]
    fn empty_or_unscoped_or_blank_snapshot_fails_closed() {
        assert_eq!(
            verify_read_bindings(&[]),
            Err(BalanceScopeViolation::EmptySnapshotSet)
        );
        assert_eq!(
            verify_read_bindings(&[ReadBinding {
                snapshot: "  ".into(),
                tenant_scoped: true
            }]),
            Err(BalanceScopeViolation::EmptySnapshotSet)
        );
        assert_eq!(
            verify_read_bindings(&[ReadBinding {
                snapshot: "1:10:".into(),
                tenant_scoped: false
            }]),
            Err(BalanceScopeViolation::UnscopedRead)
        );
    }

    #[test]
    fn isolation_probe_contract() {
        assert_eq!(verify_isolation_statement(SNAPSHOT_ISOLATION_SQL), Ok(()));
        assert_eq!(
            verify_isolation_statement("SET TRANSACTION ISOLATION LEVEL READ COMMITTED"),
            Err(BalanceScopeViolation::SnapshotIsolationMissing)
        );
        assert!(SNAPSHOT_PROBE_SQL.contains("pg_current_snapshot()"));
    }

    #[test]
    fn error_labels_are_stable() {
        assert_eq!(
            http_error_label(BalanceScopeViolation::MissingChainKey),
            "balance_scope_violation"
        );
        assert_eq!(
            http_error_label(BalanceScopeViolation::MultipleSnapshots),
            "portfolio_snapshot_violation"
        );
    }
}

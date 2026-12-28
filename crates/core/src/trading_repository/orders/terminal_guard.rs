//! Terminal-state guard for tenant order upserts
//! (`docs/KNOWN-LIMITATIONS.md` #37).
//!
//! `TenantOrderWrite::upsert` is a full-row upsert used by mirror refresh and
//! recovery writes. Without a terminal predicate, a stale recovery refresh
//! can resurrect a `filled`/`cancelled`/`expired`/`failed`/`reconciled` order
//! back to `open`, rewrite its economics, or erase `finished_at` — an order
//! that already settled can be treated as live again.
//!
//! This `std`-only module defines the terminal vocabulary, the pre-write
//! classification policy, and the guarded SQL statement used by the tenant
//! repository. Both the in-process classifier and the SQL predicate refuse
//! any update to a terminal row, and refuse an update whose `updated_at` is
//! older than the durable row.

/// Order statuses that represent a final, settled outcome. Once an order is
/// in one of these states its economics and lifecycle must never be rewritten
/// by a recovery/refresh upsert.
pub const TERMINAL_ORDER_STATUSES: [&str; 5] =
    ["filled", "failed", "cancelled", "expired", "reconciled"];

/// Guarded tenant-scoped upsert. Identical bind order to the legacy
/// `TenantOrderWrite::upsert` ($1..$19), with two additional fail-closed
/// predicates in the conflict update target:
///
/// * `orders.status NOT IN (...)` — never rewrite a terminal order;
/// * `orders.updated_at <= EXCLUDED.updated_at` — never regress the durable
///   row with an older refresh.
///
/// `rows_affected() == 0` on conflict MUST be mapped to
/// `RepositoryError::StaleWrite("order status")`, never silently ignored.
pub const SQL_TENANT_ORDER_UPSERT_GUARDED: &str = r#"INSERT INTO orders
    (organization_id, id, idempotency_key, module, side, symbol, venue, mode,
     status, qty, price, external_id, signature, error, meta,
     created_at, updated_at, submitted_at, finished_at)
   VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
   ON CONFLICT (id) DO UPDATE SET
     status = EXCLUDED.status,
     qty = EXCLUDED.qty,
     price = EXCLUDED.price,
     external_id = COALESCE(EXCLUDED.external_id, orders.external_id),
     signature = COALESCE(EXCLUDED.signature, orders.signature),
     error = EXCLUDED.error,
     meta = EXCLUDED.meta,
     updated_at = EXCLUDED.updated_at,
     submitted_at = COALESCE(EXCLUDED.submitted_at, orders.submitted_at),
     finished_at = EXCLUDED.finished_at
   WHERE orders.organization_id = $1
     AND orders.status NOT IN ('filled','failed','cancelled','expired','reconciled')
     AND orders.updated_at <= EXCLUDED.updated_at"#;

/// True for every settled terminal status (case-sensitive, as stored).
pub fn is_terminal_status(status: &str) -> bool {
    TERMINAL_ORDER_STATUSES.contains(&status)
}

/// Minimal snapshot of the durable row needed for a pre-write decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableOrderSnapshot {
    pub status: String,
    pub updated_at_ms: i64,
}

/// The incoming refresh/upsert intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingOrderUpsert {
    pub status: String,
    pub updated_at_ms: i64,
}

/// Decision of the terminal/monotonic guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderUpsertVerdict {
    /// No durable row yet: insert may proceed.
    AllowInsert,
    /// Non-terminal durable row and fresh incoming timestamp: update allowed.
    AllowUpdate,
    /// The durable order already reached a terminal state: refuse forever.
    RefuseTerminal,
    /// The refresh is older than the durable row: refuse regression.
    RefuseStale,
    /// Status is empty or timestamps are malformed: fail closed.
    InvalidInput,
}

/// Classify an upsert against the currently durable row, if any.
pub fn classify_order_upsert(
    existing: Option<&DurableOrderSnapshot>,
    incoming: &IncomingOrderUpsert,
) -> OrderUpsertVerdict {
    if incoming.status.trim().is_empty() || incoming.updated_at_ms <= 0 {
        return OrderUpsertVerdict::InvalidInput;
    }
    let Some(durable) = existing else {
        return OrderUpsertVerdict::AllowInsert;
    };
    if is_terminal_status(&durable.status) {
        return OrderUpsertVerdict::RefuseTerminal;
    }
    if durable.updated_at_ms <= 0 {
        return OrderUpsertVerdict::InvalidInput;
    }
    if incoming.updated_at_ms < durable.updated_at_ms {
        return OrderUpsertVerdict::RefuseStale;
    }
    OrderUpsertVerdict::AllowUpdate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn durable(status: &str, updated_at_ms: i64) -> DurableOrderSnapshot {
        DurableOrderSnapshot {
            status: status.into(),
            updated_at_ms,
        }
    }

    fn incoming(status: &str, updated_at_ms: i64) -> IncomingOrderUpsert {
        IncomingOrderUpsert {
            status: status.into(),
            updated_at_ms,
        }
    }

    #[test]
    fn every_terminal_status_is_recognized() {
        for s in TERMINAL_ORDER_STATUSES {
            assert!(is_terminal_status(s), "{s} must be terminal");
        }
        assert!(!is_terminal_status("open"));
        assert!(!is_terminal_status("submitted"));
        assert!(!is_terminal_status("pending"));
        assert!(!is_terminal_status("filled "));
        assert!(!is_terminal_status("FILLED"));
    }

    #[test]
    fn absent_row_allows_insert() {
        assert_eq!(
            classify_order_upsert(None, &incoming("open", 1_000)),
            OrderUpsertVerdict::AllowInsert
        );
    }

    #[test]
    fn terminal_rows_are_never_overwritten_even_by_newer_or_same_timestamp() {
        for s in TERMINAL_ORDER_STATUSES {
            assert_eq!(
                classify_order_upsert(Some(&durable(s, 1_000)), &incoming("open", 2_000)),
                OrderUpsertVerdict::RefuseTerminal,
                "{s} must refuse resurrection"
            );
            assert_eq!(
                classify_order_upsert(Some(&durable(s, 1_000)), &incoming("filled", 1_000)),
                OrderUpsertVerdict::RefuseTerminal,
                "{s} must refuse same-timestamp overwrites"
            );
        }
    }

    #[test]
    fn non_terminal_row_accepts_equal_or_newer_refresh() {
        assert_eq!(
            classify_order_upsert(Some(&durable("open", 1_000)), &incoming("submitted", 1_000)),
            OrderUpsertVerdict::AllowUpdate
        );
        assert_eq!(
            classify_order_upsert(Some(&durable("open", 1_000)), &incoming("submitted", 1_001)),
            OrderUpsertVerdict::AllowUpdate
        );
    }

    #[test]
    fn older_refresh_is_refused() {
        assert_eq!(
            classify_order_upsert(Some(&durable("open", 1_000)), &incoming("submitted", 999)),
            OrderUpsertVerdict::RefuseStale
        );
    }

    #[test]
    fn terminal_guard_precedes_staleness_check() {
        assert_eq!(
            classify_order_upsert(Some(&durable("filled", 2_000)), &incoming("open", 500)),
            OrderUpsertVerdict::RefuseTerminal
        );
    }

    #[test]
    fn malformed_input_and_durable_rows_fail_closed() {
        assert_eq!(
            classify_order_upsert(None, &incoming(" ", 1_000)),
            OrderUpsertVerdict::InvalidInput
        );
        assert_eq!(
            classify_order_upsert(None, &incoming("open", 0)),
            OrderUpsertVerdict::InvalidInput
        );
        assert_eq!(
            classify_order_upsert(Some(&durable("open", 0)), &incoming("open", 1_000)),
            OrderUpsertVerdict::InvalidInput
        );
        assert_eq!(
            classify_order_upsert(Some(&durable("open", -5)), &incoming("open", 1_000)),
            OrderUpsertVerdict::InvalidInput
        );
    }

    #[test]
    fn sql_contains_both_guards_and_tenant_scope() {
        let sql = SQL_TENANT_ORDER_UPSERT_GUARDED;
        assert!(sql.contains("WHERE orders.organization_id = $1"));
        assert!(sql.contains(
            "orders.status NOT IN ('filled','failed','cancelled','expired','reconciled')"
        ));
        assert!(sql.contains("orders.updated_at <= EXCLUDED.updated_at"));
        assert!(!sql.contains("status = EXCLUDED.status\n   WHERE orders.organization_id = $1\""));
        // Every bind placeholder $1..$19 is present once in VALUES.
        for n in 1..=19 {
            assert!(sql.contains(&format!("${n}")), "missing ${n}");
        }
    }

    #[test]
    fn sql_terminal_list_matches_policy_constants() {
        for s in TERMINAL_ORDER_STATUSES {
            assert!(
                SQL_TENANT_ORDER_UPSERT_GUARDED.contains(&format!("'{s}'")),
                "SQL terminal list missing {s}"
            );
        }
    }
}

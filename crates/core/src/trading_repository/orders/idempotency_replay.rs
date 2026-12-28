//! Exact idempotency replay check for tenant orders
//! (`docs/KNOWN-LIMITATIONS.md` #35).
//!
//! `TenantOrderWrite::insert_if_absent` uses
//! `ON CONFLICT (organization_id, idempotency_key) DO NOTHING` and returns
//! `Ok(false)` for BOTH an identical replay and a same-tenant key reuse with a
//! DIFFERENT economic payload. That silently hides an order collision.
//!
//! This `std`-only policy distinguishes the two:
//!
//! * no existing row → insert;
//! * existing row with identical economic fields → `Ok(false)` (idempotent
//!   retry, no second order);
//! * existing row with ANY differing economic field →
//!   `Err(RepositoryError::Conflict("order idempotency payload"))` listing the
//!   differing fields, before any new order is created.
//!
//! `-0.0` and NaN are canonicalized so bit-level serialization noise cannot
//! manufacture a false conflict or mask a real one.

/// Economic identity of an order intent (excludes the auto-generated row id
/// and timestamps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderIntentPayload {
    pub module: String,
    pub side: String,
    pub symbol: String,
    pub venue: String,
    pub mode: String,
    pub status: String,
    pub qty_bits: u64,
    pub price_bits: Option<u64>,
    pub meta: String,
}

/// Canonical `f64` bits: all NaN collapse to one sentinel and `-0.0` becomes
/// `+0.0`.
pub fn canonical_f64_bits(v: f64) -> u64 {
    if v.is_nan() {
        f64::NAN.to_bits()
    } else if v == 0.0 {
        0.0f64.to_bits()
    } else {
        v.to_bits()
    }
}

/// Verdict of comparing an existing durable order with a new intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderReplayVerdict {
    /// No durable row: caller may insert.
    Insert,
    /// Exact same economics: caller may return the existing order.
    IdenticalReplay,
    /// Same tenant/key, DIFFERENT economics: refuse before any write.
    Conflict(Vec<&'static str>),
}

/// Compare a durable order's economic fields against an incoming intent.
pub fn classify_order_replay(
    existing: Option<&OrderIntentPayload>,
    incoming: &OrderIntentPayload,
) -> OrderReplayVerdict {
    let Some(old) = existing else {
        return OrderReplayVerdict::Insert;
    };
    let mut differing = Vec::new();
    if old.module != incoming.module {
        differing.push("module");
    }
    if old.side != incoming.side {
        differing.push("side");
    }
    if old.symbol != incoming.symbol {
        differing.push("symbol");
    }
    if old.venue != incoming.venue {
        differing.push("venue");
    }
    if old.mode != incoming.mode {
        differing.push("mode");
    }
    if old.status != incoming.status {
        differing.push("status");
    }
    if old.qty_bits != incoming.qty_bits {
        differing.push("qty");
    }
    if old.price_bits != incoming.price_bits {
        differing.push("price");
    }
    if old.meta != incoming.meta {
        differing.push("meta");
    }
    if differing.is_empty() {
        OrderReplayVerdict::IdenticalReplay
    } else {
        OrderReplayVerdict::Conflict(differing)
    }
}

/// Lock the existing row for this tenant/key before comparing payloads.
/// A unique violation on the subsequent INSERT is mapped to
/// `RepositoryError::Conflict("order idempotency payload")` by the caller.
pub const SQL_SELECT_ORDER_INTENT_FOR_UPDATE: &str = "\
    SELECT id, module, side, symbol, venue, mode, status, qty, price, meta \
      FROM public.orders \
     WHERE organization_id = $1 AND idempotency_key = $2 \
     FOR UPDATE";

/// Plain INSERT (no `ON CONFLICT DO NOTHING`) for the checked path. A race
/// after the lock yields a unique violation that must fail closed rather than
/// silently returning `Ok(false)`.
pub const SQL_INSERT_ORDER_CHECKED: &str = "\
    INSERT INTO public.orders \
        (organization_id, id, idempotency_key, module, side, symbol, \
         venue, mode, status, qty, price, meta, created_at, updated_at) \
     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$13)";

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> OrderIntentPayload {
        OrderIntentPayload {
            module: "sniper".into(),
            side: "buy".into(),
            symbol: "SOL".into(),
            venue: "jupiter".into(),
            mode: "live".into(),
            status: "submitted".into(),
            qty_bits: canonical_f64_bits(1.25),
            price_bits: Some(canonical_f64_bits(180.5)),
            meta: "{\"source\":\"entry\"}".into(),
        }
    }

    #[test]
    fn absent_row_allows_insert() {
        assert_eq!(
            classify_order_replay(None, &payload()),
            OrderReplayVerdict::Insert
        );
    }

    #[test]
    fn identical_economics_are_an_idempotent_replay() {
        assert_eq!(
            classify_order_replay(Some(&payload()), &payload()),
            OrderReplayVerdict::IdenticalReplay
        );
    }

    #[test]
    fn canonicalized_signed_zero_and_nan_do_not_create_false_conflicts() {
        let mut old = payload();
        old.qty_bits = canonical_f64_bits(-0.0);
        let mut new = payload();
        new.qty_bits = canonical_f64_bits(0.0);
        assert_eq!(
            classify_order_replay(Some(&old), &new),
            OrderReplayVerdict::IdenticalReplay
        );
        old.price_bits = Some(canonical_f64_bits(f64::NAN));
        new.price_bits = Some(canonical_f64_bits(-f64::NAN));
        assert_eq!(
            classify_order_replay(Some(&old), &new),
            OrderReplayVerdict::IdenticalReplay
        );
        assert_eq!(canonical_f64_bits(-0.0), canonical_f64_bits(0.0));
        assert_eq!(canonical_f64_bits(f64::NAN), canonical_f64_bits(-f64::NAN));
    }

    #[test]
    fn changed_quantity_or_price_is_a_conflict() {
        let mut incoming = payload();
        incoming.qty_bits = canonical_f64_bits(2.5);
        assert_eq!(
            classify_order_replay(Some(&payload()), &incoming),
            OrderReplayVerdict::Conflict(vec!["qty"])
        );
        let mut incoming = payload();
        incoming.price_bits = None;
        assert_eq!(
            classify_order_replay(Some(&payload()), &incoming),
            OrderReplayVerdict::Conflict(vec!["price"])
        );
    }

    #[test]
    fn changed_module_side_symbol_venue_mode_status_or_meta_is_a_conflict() {
        type MutationCase = (&'static str, fn(&mut OrderIntentPayload));
        let cases: [MutationCase; 7] = [
            ("module", |p| p.module = "copy".into()),
            ("side", |p| p.side = "sell".into()),
            ("symbol", |p| p.symbol = "BONK".into()),
            ("venue", |p| p.venue = "pumpfun".into()),
            ("mode", |p| p.mode = "paper".into()),
            ("status", |p| p.status = "filled".into()),
            ("meta", |p| p.meta = "{}".into()),
        ];
        for (field, mutate) in cases {
            let mut incoming = payload();
            mutate(&mut incoming);
            assert_eq!(
                classify_order_replay(Some(&payload()), &incoming),
                OrderReplayVerdict::Conflict(vec![field]),
                "{field} change must be refused"
            );
        }
    }

    #[test]
    fn multiple_differences_are_all_reported_in_stable_order() {
        let mut incoming = payload();
        incoming.symbol = "BONK".into();
        incoming.qty_bits = canonical_f64_bits(99.0);
        incoming.meta = "{}".into();
        assert_eq!(
            classify_order_replay(Some(&payload()), &incoming),
            OrderReplayVerdict::Conflict(vec!["symbol", "qty", "meta"])
        );
    }

    #[test]
    fn sql_contracts_lock_before_compare_and_insert_without_silencing_conflicts() {
        assert!(SQL_SELECT_ORDER_INTENT_FOR_UPDATE.contains("organization_id = $1"));
        assert!(SQL_SELECT_ORDER_INTENT_FOR_UPDATE.contains("idempotency_key = $2"));
        assert!(SQL_SELECT_ORDER_INTENT_FOR_UPDATE.contains("FOR UPDATE"));
        assert!(SQL_INSERT_ORDER_CHECKED
            .contains("VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$13)"));
        assert!(!SQL_INSERT_ORDER_CHECKED.contains("ON CONFLICT"));
    }
}

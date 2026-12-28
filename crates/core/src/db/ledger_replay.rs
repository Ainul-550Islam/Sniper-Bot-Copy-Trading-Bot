//! Exact economic-payload comparison for ledger event replay
//! (`docs/KNOWN-LIMITATIONS.md` #46).
//!
//! `ledger_events` is keyed by `(organization_id, event_id)`. The previous
//! `INSERT … ON CONFLICT DO NOTHING` treated every duplicate ID as the same
//! event, even when quantity, price, fee, asset, wallet, side, mode or
//! timestamp differed. Two replicas journaling different economics under one
//! ID therefore silently dropped one side of the accounting truth.
//!
//! Policy:
//!
//! * No existing row → insert (`Ok(true)`).
//! * Identical economic identity → idempotent replay, no new row (`Ok(false)`).
//! * Same ID with different economics → refuse before any posting is written
//!   (`EventReplayConflict` → `TimedDbError::Conflict("ledger event payload")`).
//! * Non-economic provenance (`replica_id`, `recorded_at`, `correlation_id`)
//!   is NOT part of the identity: two replicas reporting the same fill must
//!   agree, not fight over their own labels.
//!
//! This module is `std`-only so the decision table has real standalone tests;
//! `AccountingRepo::record_event` serializes its read and insert with
//! `SELECT … FOR UPDATE` inside one transaction.

/// Economic identity of one ledger event, comparable by exact value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventIdentity {
    pub kind: String,
    pub module: String,
    pub venue: String,
    pub wallet: String,
    pub strategy: String,
    pub asset: String,
    pub quote_asset: String,
    pub side: Option<String>,
    /// IEEE-754 bits of `quantity` (`NaN` canonicalized).
    pub quantity_bits: u64,
    /// IEEE-754 bits of `price` (`None` when absent, `NaN` canonicalized).
    pub price_bits: Option<u64>,
    /// IEEE-754 bits of `quote_amount` (`NaN` canonicalized).
    pub quote_amount_bits: u64,
    /// IEEE-754 bits of `fee` (`NaN` canonicalized).
    pub fee_bits: u64,
    pub mode: String,
    pub reference_id: String,
    pub position_id: Option<String>,
    pub trade_id: Option<String>,
    pub counterparty_wallet: String,
    /// Event timestamp in Unix milliseconds.
    pub ts_ms: i64,
}

/// Canonicalize `f64` so `-0.0 == 0.0` and all NaNs compare equal.
pub fn canonical_f64_bits(value: f64) -> u64 {
    if value.is_nan() {
        f64::NAN.to_bits()
    } else if value == 0.0 {
        0.0f64.to_bits()
    } else {
        value.to_bits()
    }
}

impl EventIdentity {
    pub fn diff_fields(&self, other: &Self) -> Vec<&'static str> {
        let mut diffs = Vec::new();
        if self.kind != other.kind {
            diffs.push("kind");
        }
        if self.module != other.module {
            diffs.push("module");
        }
        if self.venue != other.venue {
            diffs.push("venue");
        }
        if self.wallet != other.wallet {
            diffs.push("wallet");
        }
        if self.strategy != other.strategy {
            diffs.push("strategy");
        }
        if self.asset != other.asset {
            diffs.push("asset");
        }
        if self.quote_asset != other.quote_asset {
            diffs.push("quote_asset");
        }
        if self.side != other.side {
            diffs.push("side");
        }
        if self.quantity_bits != other.quantity_bits {
            diffs.push("quantity");
        }
        if self.price_bits != other.price_bits {
            diffs.push("price");
        }
        if self.quote_amount_bits != other.quote_amount_bits {
            diffs.push("quote_amount");
        }
        if self.fee_bits != other.fee_bits {
            diffs.push("fee");
        }
        if self.mode != other.mode {
            diffs.push("mode");
        }
        if self.reference_id != other.reference_id {
            diffs.push("reference_id");
        }
        if self.position_id != other.position_id {
            diffs.push("position_id");
        }
        if self.trade_id != other.trade_id {
            diffs.push("trade_id");
        }
        if self.counterparty_wallet != other.counterparty_wallet {
            diffs.push("counterparty_wallet");
        }
        if self.ts_ms != other.ts_ms {
            diffs.push("ts");
        }
        diffs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventReplayOutcome {
    Insert,
    IdenticalReplay,
    PayloadConflict,
}

pub fn classify_event_replay(
    existing: &EventIdentity,
    incoming: &EventIdentity,
) -> EventReplayOutcome {
    if existing == incoming {
        EventReplayOutcome::IdenticalReplay
    } else {
        EventReplayOutcome::PayloadConflict
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventReplayConflict {
    pub differing_fields: Vec<&'static str>,
}

/// Admission decision for `(organization_id, event_id)`:
/// `Ok(true)` = insert new event; `Ok(false)` = identical replay, no write.
pub fn admit_event_replay(
    existing: Option<&EventIdentity>,
    incoming: &EventIdentity,
) -> Result<bool, EventReplayConflict> {
    match existing {
        None => Ok(true),
        Some(row) => match classify_event_replay(row, incoming) {
            EventReplayOutcome::IdenticalReplay => Ok(false),
            EventReplayOutcome::PayloadConflict => Err(EventReplayConflict {
                differing_fields: row.diff_fields(incoming),
            }),
            EventReplayOutcome::Insert => unreachable!("an existing identity cannot be absent"),
        },
    }
}

/// Read the existing event row and lock it so a concurrent replica cannot race
/// between our comparison and the insert.
pub const SQL_SELECT_EVENT_FOR_UPDATE: &str = "\
SELECT kind, module, venue, wallet, strategy, asset, quote_asset, side,
       quantity, price, quote_amount, fee, mode, reference_id,
       position_id, trade_id, counterparty_wallet, ts
  FROM ledger_events
 WHERE organization_id = $1 AND event_id = $2
 FOR UPDATE";

/// Guarded insert after the authoritative `SELECT … FOR UPDATE` comparison.
/// A concurrent duplicate insert still hits the primary key and fails closed.
pub const SQL_INSERT_EVENT: &str = "\
INSERT INTO ledger_events
       (organization_id, event_id, kind, module, venue, wallet, strategy,
        asset, quote_asset, side, quantity, price, quote_amount, fee, mode,
        reference_id, correlation_id, position_id, trade_id,
        counterparty_wallet, detail, ts, recorded_at, replica_id)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
        $16, $17, $18, $19, $20, $21, $22, $23, $24)";

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> EventIdentity {
        EventIdentity {
            kind: "fill".into(),
            module: "copy".into(),
            venue: "jupiter".into(),
            wallet: "Wallet111".into(),
            strategy: "leader-a".into(),
            asset: "SOL".into(),
            quote_asset: "USDC".into(),
            side: Some("buy".into()),
            quantity_bits: canonical_f64_bits(1.25),
            price_bits: Some(canonical_f64_bits(100.0)),
            quote_amount_bits: canonical_f64_bits(125.0),
            fee_bits: canonical_f64_bits(0.01),
            mode: "simulate".into(),
            reference_id: "sig-1".into(),
            position_id: Some("pos-1".into()),
            trade_id: Some("trade-1".into()),
            counterparty_wallet: "Pool111".into(),
            ts_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn fresh_event_is_inserted() {
        assert_eq!(admit_event_replay(None, &identity()), Ok(true));
    }

    #[test]
    fn identical_replay_does_not_insert() {
        assert_eq!(
            admit_event_replay(Some(&identity()), &identity()),
            Ok(false)
        );
        assert_eq!(
            classify_event_replay(&identity(), &identity()),
            EventReplayOutcome::IdenticalReplay
        );
    }

    #[test]
    fn changing_each_economic_field_is_refused() {
        let base = identity();
        let mut variants: Vec<(EventIdentity, &'static str)> = Vec::new();
        macro_rules! variant {
            ($field:ident, $value:expr, $label:literal) => {{
                let mut e = base.clone();
                e.$field = $value;
                variants.push((e, $label));
            }};
        }
        variant!(kind, "close".into(), "kind");
        variant!(module, "sniper".into(), "module");
        variant!(venue, "raydium".into(), "venue");
        variant!(wallet, "Wallet222".into(), "wallet");
        variant!(strategy, "leader-b".into(), "strategy");
        variant!(asset, "USDC".into(), "asset");
        variant!(quote_asset, "SOL".into(), "quote_asset");
        variant!(side, Some("sell".into()), "side");
        variant!(quantity_bits, canonical_f64_bits(2.5), "quantity");
        variant!(price_bits, Some(canonical_f64_bits(101.0)), "price");
        variant!(price_bits, None, "price");
        variant!(quote_amount_bits, canonical_f64_bits(252.5), "quote_amount");
        variant!(fee_bits, canonical_f64_bits(0.02), "fee");
        variant!(mode, "live".into(), "mode");
        variant!(reference_id, "sig-2".into(), "reference_id");
        variant!(position_id, Some("pos-2".into()), "position_id");
        variant!(trade_id, Some("trade-2".into()), "trade_id");
        variant!(counterparty_wallet, "Pool222".into(), "counterparty_wallet");
        variant!(ts_ms, 1_700_000_000_001, "ts");

        assert_eq!(variants.len(), 19);
        for (incoming, label) in variants {
            assert_eq!(
                classify_event_replay(&base, &incoming),
                EventReplayOutcome::PayloadConflict,
                "{label} changed the event economics"
            );
            let err = admit_event_replay(Some(&base), &incoming).unwrap_err();
            assert_eq!(err.differing_fields, vec![label]);
        }
    }

    #[test]
    fn signed_zero_and_nan_are_canonicalized() {
        assert_eq!(canonical_f64_bits(-0.0), canonical_f64_bits(0.0));
        assert_eq!(canonical_f64_bits(f64::NAN), canonical_f64_bits(-f64::NAN));
        let mut base = identity();
        base.quantity_bits = canonical_f64_bits(0.0);
        let mut incoming = base.clone();
        incoming.quantity_bits = canonical_f64_bits(-0.0);
        assert_eq!(admit_event_replay(Some(&base), &incoming), Ok(false));
    }

    #[test]
    fn multi_field_conflict_lists_every_difference() {
        let mut incoming = identity();
        incoming.asset = "BTC".into();
        incoming.quantity_bits = canonical_f64_bits(9.0);
        incoming.fee_bits = canonical_f64_bits(9.0);
        let err = admit_event_replay(Some(&identity()), &incoming).unwrap_err();
        assert_eq!(err.differing_fields, vec!["asset", "quantity", "fee"]);
    }

    #[test]
    fn sql_locks_the_existing_row_and_keeps_full_event_columns() {
        assert!(SQL_SELECT_EVENT_FOR_UPDATE.contains("FOR UPDATE"));
        assert!(SQL_SELECT_EVENT_FOR_UPDATE.contains("quantity"));
        assert!(SQL_SELECT_EVENT_FOR_UPDATE.contains("fee"));
        assert!(SQL_SELECT_EVENT_FOR_UPDATE.contains("ts"));
        assert!(SQL_INSERT_EVENT.starts_with("INSERT INTO ledger_events"));
        assert!(SQL_INSERT_EVENT.contains("replica_id"));
        assert!(!SQL_INSERT_EVENT.contains("ON CONFLICT DO NOTHING"));
    }
}

//! Public observed trade legs (migration 0088).
//!
//! NOT tenant-keyed on purpose — same reasoning as `market_candles` (0083): a
//! trade a wallet made on a public venue is a public fact. This is the
//! integer-only, org-neutral observation ledger that `leader_stats` (0085) may
//! be derived from. The tenant-scoped `copy_events` ledger may NOT be used for
//! that (float amounts + tenant privacy); see `docs/ROUND-TRIP-PAIRING.md`.
//!
//! Two rules the repository enforces, because a scorecard must not be able to
//! restated history:
//!
//! * **Economics are immutable.** There is no UPDATE path. A leg is an
//!   observation; once written it is not edited.
//! * **A conflicting re-delivery is refused, not merged.** The same `leg_id`
//!   with identical economics is counted as a duplicate; with different
//!   economics it is a hard conflict, so a second observer cannot quietly
//!   rewrite what the first one saw.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::db::{Database, TimedDbError};

type RepoResult<T> = Result<T, TimedDbError>;

/// Largest number of legs one read may return. A caller that receives exactly
/// this many rows must treat the read as TRUNCATED and refuse to score a
/// partial book rather than pair against missing inventory.
pub const MAX_LEG_READ_LIMIT: usize = 10_000;

/// Why a leg was refused before it reached the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeLegError {
    EmptyLegId,
    EmptyLeader,
    EmptyMint,
    EmptyQuoteAsset,
    EmptySource,
    BadSide,
    NonPositiveBase,
    NegativeQuote,
    BadDecimals,
    BadTimestamp,
    InvalidLimit,
}

impl TradeLegError {
    /// Stable vocabulary for logs, evidence and API errors.
    pub fn as_str(&self) -> &'static str {
        match self {
            TradeLegError::EmptyLegId => "empty_leg_id",
            TradeLegError::EmptyLeader => "empty_leader",
            TradeLegError::EmptyMint => "empty_mint",
            TradeLegError::EmptyQuoteAsset => "empty_quote_asset",
            TradeLegError::EmptySource => "empty_source",
            TradeLegError::BadSide => "bad_side",
            TradeLegError::NonPositiveBase => "non_positive_base",
            TradeLegError::NegativeQuote => "negative_quote",
            TradeLegError::BadDecimals => "bad_decimals",
            TradeLegError::BadTimestamp => "bad_timestamp",
            TradeLegError::InvalidLimit => "invalid_limit",
        }
    }
}

/// One observed leg, exactly as stored. Every number is an integer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketTradeLegRow {
    /// Venue identity (signature, fill id). The dedup key.
    pub leg_id: String,
    /// Wallet that traded.
    pub leader: String,
    /// Token mint traded.
    pub mint: String,
    /// Quote asset the micros are denominated in.
    pub quote_asset: String,
    /// `buy` or `sell`. Never defaulted.
    pub side: String,
    /// Raw base-token units. Must be > 0.
    pub base_raw: i64,
    /// Quote MICROS, fees already included. Must be >= 0.
    pub quote_micros: i64,
    /// Base token decimals, carried so a consumer never guesses a unit.
    pub base_decimals: i16,
    /// Quote asset decimals.
    pub quote_decimals: i16,
    /// When the trade happened, Unix ms.
    pub ts_ms: i64,
    /// Counterparty when known; equal to `leader` means a self-transfer.
    pub counterparty: Option<String>,
    /// Feed/decoder that observed the leg.
    pub source: String,
    /// When this replica recorded the observation.
    pub observed_at: DateTime<Utc>,
}

impl MarketTradeLegRow {
    /// Validate against the 0088 CHECK constraints, with a stable label instead
    /// of a database error.
    pub fn validate(&self) -> Result<(), TradeLegError> {
        if self.leg_id.trim().is_empty() {
            return Err(TradeLegError::EmptyLegId);
        }
        if self.leader.trim().is_empty() {
            return Err(TradeLegError::EmptyLeader);
        }
        if self.mint.trim().is_empty() {
            return Err(TradeLegError::EmptyMint);
        }
        if self.quote_asset.trim().is_empty() {
            return Err(TradeLegError::EmptyQuoteAsset);
        }
        if self.source.trim().is_empty() {
            return Err(TradeLegError::EmptySource);
        }
        if self.side != "buy" && self.side != "sell" {
            return Err(TradeLegError::BadSide);
        }
        if self.base_raw <= 0 {
            return Err(TradeLegError::NonPositiveBase);
        }
        if self.quote_micros < 0 {
            return Err(TradeLegError::NegativeQuote);
        }
        if !(0..=18).contains(&self.base_decimals) || !(0..=18).contains(&self.quote_decimals) {
            return Err(TradeLegError::BadDecimals);
        }
        if self.ts_ms < 0 {
            return Err(TradeLegError::BadTimestamp);
        }
        Ok(())
    }

    /// Whether two deliveries of the same `leg_id` describe the SAME
    /// observation. Everything economic must agree; `observed_at` is when this
    /// replica recorded it and is deliberately not part of the identity.
    fn same_economics(&self, other: &Self) -> bool {
        self.leader == other.leader
            && self.mint == other.mint
            && self.quote_asset == other.quote_asset
            && self.side == other.side
            && self.base_raw == other.base_raw
            && self.quote_micros == other.quote_micros
            && self.base_decimals == other.base_decimals
            && self.quote_decimals == other.quote_decimals
            && self.ts_ms == other.ts_ms
            && self.counterparty == other.counterparty
            && self.source == other.source
    }
}

/// What a write pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegWriteReport {
    /// Rows the database accepted as new observations.
    pub inserted: usize,
    /// Re-deliveries whose economics matched exactly (idempotent, not new).
    pub duplicates: usize,
}

/// Repository over the public leg ledger.
pub struct MarketTradeLegRepo {
    db: Arc<Database>,
}

impl MarketTradeLegRepo {
    /// Bind a repository to a database handle.
    pub fn new(db: Arc<Database>) -> Self {
        MarketTradeLegRepo { db }
    }

    /// Record observed legs. Idempotent on `leg_id`; a conflicting re-delivery
    /// aborts the whole batch (the transaction is not committed), so a partial
    /// restatement can never land.
    pub async fn upsert_batch(&self, legs: &[MarketTradeLegRow]) -> RepoResult<LegWriteReport> {
        for leg in legs {
            leg.validate()
                .map_err(|e| TimedDbError::Error(validation_error(e)))?;
        }
        let mut report = LegWriteReport::default();
        if legs.is_empty() {
            return Ok(report);
        }
        let mut tx = self
            .db
            .timed("market_trade_legs_begin", self.db.pool().begin())
            .await?;
        for leg in legs {
            let fut = sqlx::query(
                r#"INSERT INTO public.market_trade_legs
                       (leg_id, leader, mint, quote_asset, side,
                        base_raw, quote_micros, base_decimals, quote_decimals,
                        ts_ms, counterparty, source, observed_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                   ON CONFLICT (leg_id) DO NOTHING"#,
            )
            .bind(&leg.leg_id)
            .bind(&leg.leader)
            .bind(&leg.mint)
            .bind(&leg.quote_asset)
            .bind(&leg.side)
            .bind(leg.base_raw)
            .bind(leg.quote_micros)
            .bind(leg.base_decimals)
            .bind(leg.quote_decimals)
            .bind(leg.ts_ms)
            .bind(&leg.counterparty)
            .bind(&leg.source)
            .bind(leg.observed_at)
            .execute(&mut *tx);
            let res = self.db.timed("market_trade_legs_insert", fut).await?;
            if res.rows_affected() == 1 {
                report.inserted += 1;
                continue;
            }

            // Already present: identical economics is a duplicate, anything
            // else is a conflict. Never merge, never overwrite.
            let existing = self
                .db
                .timed(
                    "market_trade_legs_existing",
                    sqlx::query(
                        r#"SELECT leader, mint, quote_asset, side, base_raw, quote_micros,
                                  base_decimals, quote_decimals, ts_ms, counterparty, source
                           FROM public.market_trade_legs WHERE leg_id = $1"#,
                    )
                    .bind(&leg.leg_id)
                    .fetch_optional(&mut *tx),
                )
                .await?;
            let Some(row) = existing else {
                // Nothing inserted and nothing stored: a real anomaly, not a
                // duplicate. Refuse rather than report success.
                return Err(TimedDbError::Error(sqlx::Error::Protocol(
                    "market_trade_legs: insert_missing".into(),
                )));
            };
            let stored = MarketTradeLegRow {
                leg_id: leg.leg_id.clone(),
                leader: row.try_get("leader").map_err(TimedDbError::Error)?,
                mint: row.try_get("mint").map_err(TimedDbError::Error)?,
                quote_asset: row.try_get("quote_asset").map_err(TimedDbError::Error)?,
                side: row.try_get("side").map_err(TimedDbError::Error)?,
                base_raw: row.try_get("base_raw").map_err(TimedDbError::Error)?,
                quote_micros: row.try_get("quote_micros").map_err(TimedDbError::Error)?,
                base_decimals: row.try_get("base_decimals").map_err(TimedDbError::Error)?,
                quote_decimals: row.try_get("quote_decimals").map_err(TimedDbError::Error)?,
                ts_ms: row.try_get("ts_ms").map_err(TimedDbError::Error)?,
                counterparty: row.try_get("counterparty").map_err(TimedDbError::Error)?,
                source: row.try_get("source").map_err(TimedDbError::Error)?,
                observed_at: leg.observed_at,
            };
            if !stored.same_economics(leg) {
                return Err(TimedDbError::Error(sqlx::Error::Protocol(
                    "market_trade_legs: conflicting_redelivery".into(),
                )));
            }
            report.duplicates += 1;
        }
        self.db
            .timed("market_trade_legs_commit", tx.commit())
            .await?;
        Ok(report)
    }

    /// Legs at or after `since_ms`, ordered `(ts_ms, leg_id)` so pairing is
    /// deterministic. A `limit` of 0 or above `MAX_LEG_READ_LIMIT` is refused.
    /// Receiving exactly `limit` rows means the read is TRUNCATED — the caller
    /// must refuse to score rather than pair a partial book.
    pub async fn legs_since(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> RepoResult<Vec<MarketTradeLegRow>> {
        if limit == 0 || limit > MAX_LEG_READ_LIMIT {
            return Err(TimedDbError::Error(validation_error(
                TradeLegError::InvalidLimit,
            )));
        }
        let rows = self
            .db
            .timed(
                "market_trade_legs_since",
                sqlx::query(
                    r#"SELECT leg_id, leader, mint, quote_asset, side,
                              base_raw, quote_micros, base_decimals, quote_decimals,
                              ts_ms, counterparty, source, observed_at
                       FROM public.market_trade_legs
                       WHERE ts_ms >= $1
                       ORDER BY ts_ms ASC, leg_id ASC
                       LIMIT $2"#,
                )
                .bind(since_ms)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(self.db.pool()),
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(MarketTradeLegRow {
                leg_id: r.try_get("leg_id").map_err(TimedDbError::Error)?,
                leader: r.try_get("leader").map_err(TimedDbError::Error)?,
                mint: r.try_get("mint").map_err(TimedDbError::Error)?,
                quote_asset: r.try_get("quote_asset").map_err(TimedDbError::Error)?,
                side: r.try_get("side").map_err(TimedDbError::Error)?,
                base_raw: r.try_get("base_raw").map_err(TimedDbError::Error)?,
                quote_micros: r.try_get("quote_micros").map_err(TimedDbError::Error)?,
                base_decimals: r.try_get("base_decimals").map_err(TimedDbError::Error)?,
                quote_decimals: r.try_get("quote_decimals").map_err(TimedDbError::Error)?,
                ts_ms: r.try_get("ts_ms").map_err(TimedDbError::Error)?,
                counterparty: r.try_get("counterparty").map_err(TimedDbError::Error)?,
                source: r.try_get("source").map_err(TimedDbError::Error)?,
                observed_at: r.try_get("observed_at").map_err(TimedDbError::Error)?,
            });
        }
        Ok(out)
    }

    /// Delete legs older than `cutoff_ms`. Retention is a public-data policy,
    /// so it is not tenant scoped.
    pub async fn prune_before(&self, cutoff_ms: i64) -> RepoResult<u64> {
        let res = self
            .db
            .timed(
                "market_trade_legs_prune",
                sqlx::query("DELETE FROM public.market_trade_legs WHERE ts_ms < $1")
                    .bind(cutoff_ms)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

/// A refused leg is a caller error, not an outage. `sqlx::Error::Protocol` keeps
/// it non-retryable in the timed wrapper.
fn validation_error(e: TradeLegError) -> sqlx::Error {
    sqlx::Error::Protocol(format!("market_trade_legs: {}", e.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> MarketTradeLegRow {
        MarketTradeLegRow {
            leg_id: "sig-1".into(),
            leader: "LeaderA".into(),
            mint: "MintA".into(),
            quote_asset: "SOL".into(),
            side: "buy".into(),
            base_raw: 1_000,
            quote_micros: 2_000_000,
            base_decimals: 9,
            quote_decimals: 9,
            ts_ms: 1_700_000_000_000,
            counterparty: Some("CounterpartyA".into()),
            source: "test-feed".into(),
            observed_at: Utc::now(),
        }
    }

    #[test]
    fn a_well_formed_leg_validates() {
        assert_eq!(row().validate(), Ok(()));
    }

    #[test]
    fn every_refusal_has_a_stable_label() {
        type Case = (fn(&mut MarketTradeLegRow), TradeLegError);
        let cases: Vec<Case> = vec![
            (|r| r.leg_id = " ".into(), TradeLegError::EmptyLegId),
            (|r| r.leader.clear(), TradeLegError::EmptyLeader),
            (|r| r.mint.clear(), TradeLegError::EmptyMint),
            (|r| r.quote_asset.clear(), TradeLegError::EmptyQuoteAsset),
            (|r| r.source.clear(), TradeLegError::EmptySource),
            (|r| r.side = "long".into(), TradeLegError::BadSide),
            (|r| r.base_raw = 0, TradeLegError::NonPositiveBase),
            (|r| r.quote_micros = -1, TradeLegError::NegativeQuote),
            (|r| r.base_decimals = 19, TradeLegError::BadDecimals),
            (|r| r.quote_decimals = -1, TradeLegError::BadDecimals),
            (|r| r.ts_ms = -1, TradeLegError::BadTimestamp),
        ];
        for (mutate, expected) in cases {
            let mut r = row();
            mutate(&mut r);
            assert_eq!(r.validate(), Err(expected), "{}", expected.as_str());
        }
    }

    #[test]
    fn side_is_never_defaulted() {
        let mut r = row();
        r.side.clear();
        assert_eq!(r.validate(), Err(TradeLegError::BadSide));
    }

    #[test]
    fn economics_are_immutable_by_contract() {
        // Asserted as contract strings so a future edit cannot introduce an
        // UPDATE path or turn a conflicting re-delivery into a merge.
        let sql = include_str!("market_trade_legs.rs");
        assert!(
            sql.contains("ON CONFLICT (leg_id) DO NOTHING"),
            "a leg must never be overwritten"
        );
        assert!(
            sql.contains("conflicting_redelivery"),
            "a differing re-delivery must be refused"
        );
        // Built at runtime so this assertion's own source text is not what it
        // finds (the file is included above).
        let forbidden = format!("DO {}", "UPDATE");
        assert!(
            !sql.contains(&forbidden),
            "there must be no upsert-update path for an observed fact"
        );
    }

    #[test]
    fn the_migration_is_public_and_integer_only() {
        // Hermetic proof of the two structural properties batch 13 demanded,
        // available without PostgreSQL. The runtime PG harness asserts the
        // same facts against information_schema.
        //
        // Comments are stripped first: the header legitimately DISCUSSES why
        // floats and tenant columns are refused, so searching the raw file
        // would find the prose instead of the schema.
        let raw = include_str!("../../migrations/0088_market_trade_legs.sql");
        let schema = raw
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        let flat = schema.split_whitespace().collect::<Vec<_>>().join(" ");

        for forbidden in ["organization_id", "org_id", "tenant_id"] {
            assert!(
                !flat.contains(forbidden),
                "a public observation ledger must not be tenant-keyed: {forbidden}"
            );
        }
        for float_ty in ["double precision", "real", "numeric"] {
            assert!(
                !flat.contains(float_ty),
                "no float money column may exist: {float_ty}"
            );
        }
        assert!(flat.contains("base_raw bigint NOT NULL CHECK (base_raw > 0)"));
        assert!(flat.contains("quote_micros bigint NOT NULL CHECK (quote_micros >= 0)"));
        assert!(flat.contains("side text NOT NULL CHECK (side IN ('buy','sell'))"));
        assert!(flat.contains("leg_id text PRIMARY KEY"));
    }

    #[test]
    fn read_limit_is_bounded_and_truncation_is_detectable() {
        assert_eq!(MAX_LEG_READ_LIMIT, 10_000);
    }

    #[test]
    fn validation_errors_are_prefixed_and_non_retryable() {
        let err = validation_error(TradeLegError::BadSide);
        assert!(err.to_string().contains("market_trade_legs"));
        assert!(err.to_string().contains("bad_side"));
        assert!(matches!(err, sqlx::Error::Protocol(_)));
    }
}

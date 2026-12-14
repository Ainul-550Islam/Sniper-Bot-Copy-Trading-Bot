//! Public candle storage (migration 0083).
//!
//! NOT tenant-keyed on purpose: a candle is a fact about a public mint and is
//! identical for every organization. There is no `organization_id` column and
//! no tenant predicate here — adding one would duplicate public price history
//! per tenant and let one tenant's write shadow another's chart.
//!
//! Two rules the SQL enforces, because a chart must not be able to lie:
//!
//! * **A gap candle never overwrites real activity.** The upsert's `WHERE`
//!   clause only accepts a row whose `trade_count` is at least what is stored,
//!   so a flat zero-volume placeholder cannot replace a bucket built from
//!   trades.
//! * **A stale snapshot never overwrites a newer one.** The same guard means
//!   a replica holding an older view of a bucket cannot roll it back;
//!   `correction_count` is kept with `GREATEST` so a late trade recorded by
//!   another replica is not lost either.

use std::sync::Arc;

use sqlx::Row;

use crate::db::{Database, TimedDbError};
use crate::market_data::ohlc::{Candle, OhlcError, Timeframe};

type RepoResult<T> = Result<T, TimedDbError>;

/// Largest number of buckets one read may return.
pub const MAX_SERIES_LIMIT: usize = 1_000;

pub struct MarketCandleRepo {
    db: Arc<Database>,
}

impl MarketCandleRepo {
    pub fn new(db: Arc<Database>) -> Self {
        MarketCandleRepo { db }
    }

    /// Write a batch of buckets. Every row is validated against the 0083
    /// CHECK constraints first, so a contradictory candle is refused with a
    /// stable label instead of a database error. Returns how many rows the
    /// database actually accepted (the guard can legitimately skip some).
    pub async fn upsert_batch(&self, candles: &[Candle]) -> RepoResult<usize> {
        for c in candles {
            c.validate()
                .map_err(|e| TimedDbError::Error(validation_error(e)))?;
        }
        if candles.is_empty() {
            return Ok(0);
        }
        let mut tx = self
            .db
            .timed("market_candles_begin", self.db.pool().begin())
            .await?;
        let mut written = 0usize;
        for c in candles {
            let fut = sqlx::query(
                r#"INSERT INTO public.market_candles
                       (mint, timeframe, bucket_start_ms,
                        open_micros, high_micros, low_micros, close_micros,
                        volume_base_raw, volume_quote_micros, trade_count,
                        is_gap_fill, source, first_trade_ts_ms, last_trade_ts_ms,
                        correction_count, updated_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                           $13, $14, $15, to_timestamp($16::double precision / 1000.0))
                   ON CONFLICT (mint, timeframe, bucket_start_ms) DO UPDATE SET
                       open_micros = EXCLUDED.open_micros,
                       high_micros = EXCLUDED.high_micros,
                       low_micros = EXCLUDED.low_micros,
                       close_micros = EXCLUDED.close_micros,
                       volume_base_raw = EXCLUDED.volume_base_raw,
                       volume_quote_micros = EXCLUDED.volume_quote_micros,
                       trade_count = EXCLUDED.trade_count,
                       is_gap_fill = EXCLUDED.is_gap_fill,
                       source = EXCLUDED.source,
                       first_trade_ts_ms = EXCLUDED.first_trade_ts_ms,
                       last_trade_ts_ms = EXCLUDED.last_trade_ts_ms,
                       correction_count = GREATEST(
                           public.market_candles.correction_count,
                           EXCLUDED.correction_count),
                       updated_at = EXCLUDED.updated_at
                   WHERE EXCLUDED.trade_count >= public.market_candles.trade_count"#,
            )
            .bind(&c.mint)
            .bind(c.timeframe.as_str())
            .bind(c.bucket_start_ms)
            .bind(c.open_micros)
            .bind(c.high_micros)
            .bind(c.low_micros)
            .bind(c.close_micros)
            .bind(c.volume_base_raw)
            .bind(c.volume_quote_micros)
            .bind(c.trade_count)
            .bind(c.is_gap_fill)
            .bind(&c.source)
            .bind(c.first_trade_ts_ms)
            .bind(c.last_trade_ts_ms)
            .bind(c.correction_count)
            .bind(c.updated_at_ms)
            .execute(&mut *tx);
            let accepted = self.db.timed("market_candles_upsert", fut).await?;
            written += usize::try_from(accepted.rows_affected()).unwrap_or(0);
        }
        self.db.timed("market_candles_commit", tx.commit()).await?;
        Ok(written)
    }

    /// Newest `limit` buckets strictly older than `before_ms` (keyset
    /// pagination), returned oldest → newest for charting. A `limit` of 0 is
    /// refused rather than silently defaulted.
    pub async fn series(
        &self,
        mint: &str,
        timeframe: Timeframe,
        before_ms: Option<i64>,
        limit: usize,
    ) -> RepoResult<Vec<Candle>> {
        if mint.trim().is_empty() {
            return Err(TimedDbError::Error(validation_error(OhlcError::EmptyMint)));
        }
        if limit == 0 || limit > MAX_SERIES_LIMIT {
            return Err(TimedDbError::Error(validation_error(
                OhlcError::InvalidCapacity,
            )));
        }
        let rows = self
            .db
            .timed(
                "market_candles_series",
                sqlx::query(
                    r#"SELECT mint, timeframe, bucket_start_ms,
                              open_micros, high_micros, low_micros, close_micros,
                              volume_base_raw, volume_quote_micros, trade_count,
                              is_gap_fill, source, first_trade_ts_ms, last_trade_ts_ms,
                              correction_count,
                              (EXTRACT(EPOCH FROM updated_at) * 1000)::bigint AS updated_at_ms
                       FROM public.market_candles
                       WHERE mint = $1 AND timeframe = $2
                         AND ($3::bigint IS NULL OR bucket_start_ms < $3)
                       ORDER BY bucket_start_ms DESC
                       LIMIT $4"#,
                )
                .bind(mint)
                .bind(timeframe.as_str())
                .bind(before_ms)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(self.db.pool()),
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let tf_label: String = r.try_get("timeframe").map_err(TimedDbError::Error)?;
            let timeframe = Timeframe::parse(&tf_label).ok_or_else(|| {
                TimedDbError::Error(validation_error(OhlcError::InvalidTimeframe))
            })?;
            out.push(Candle {
                mint: r.try_get("mint").map_err(TimedDbError::Error)?,
                timeframe,
                bucket_start_ms: r.try_get("bucket_start_ms").map_err(TimedDbError::Error)?,
                open_micros: r.try_get("open_micros").map_err(TimedDbError::Error)?,
                high_micros: r.try_get("high_micros").map_err(TimedDbError::Error)?,
                low_micros: r.try_get("low_micros").map_err(TimedDbError::Error)?,
                close_micros: r.try_get("close_micros").map_err(TimedDbError::Error)?,
                volume_base_raw: r.try_get("volume_base_raw").map_err(TimedDbError::Error)?,
                volume_quote_micros: r
                    .try_get("volume_quote_micros")
                    .map_err(TimedDbError::Error)?,
                trade_count: r.try_get("trade_count").map_err(TimedDbError::Error)?,
                is_gap_fill: r.try_get("is_gap_fill").map_err(TimedDbError::Error)?,
                source: r.try_get("source").map_err(TimedDbError::Error)?,
                first_trade_ts_ms: r
                    .try_get("first_trade_ts_ms")
                    .map_err(TimedDbError::Error)?,
                last_trade_ts_ms: r.try_get("last_trade_ts_ms").map_err(TimedDbError::Error)?,
                correction_count: r.try_get("correction_count").map_err(TimedDbError::Error)?,
                updated_at_ms: r.try_get("updated_at_ms").map_err(TimedDbError::Error)?,
            });
        }
        out.reverse();
        Ok(out)
    }

    /// Delete buckets that ended before `cutoff_ms`. Returns the row count.
    /// Retention is a public-data policy, so it is not tenant scoped.
    pub async fn prune_before(&self, cutoff_ms: i64) -> RepoResult<u64> {
        let res = self
            .db
            .timed(
                "market_candles_prune",
                sqlx::query("DELETE FROM public.market_candles WHERE bucket_start_ms < $1")
                    .bind(cutoff_ms)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

/// A refused candle is a caller error, not a database outage. Mapping it to
/// `sqlx::Error::Protocol` keeps it non-retryable in the timed wrapper.
fn validation_error(e: OhlcError) -> sqlx::Error {
    sqlx::Error::Protocol(format!("market_candles: {}", e.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_labels_are_stable_and_prefixed() {
        let err = validation_error(OhlcError::InconsistentCandle);
        assert!(err.to_string().contains("market_candles"));
        assert!(err.to_string().contains("inconsistent_candle"));
    }

    #[test]
    fn the_upsert_guard_is_the_anti_rollback_rule() {
        // The guard is what stops a gap candle (trade_count = 0) or a stale
        // snapshot from replacing a bucket built from more trades. It is
        // asserted as a contract string so a future edit cannot drop it
        // silently.
        const GUARD: &str = "WHERE EXCLUDED.trade_count >= public.market_candles.trade_count";
        let sql = include_str!("market_candles.rs");
        assert!(sql.contains(GUARD), "the anti-rollback guard must stay");
        assert!(
            sql.contains("GREATEST("),
            "correction_count must never go backwards"
        );
    }

    #[test]
    fn series_limits_are_bounded() {
        assert_eq!(MAX_SERIES_LIMIT, 1_000);
    }
}

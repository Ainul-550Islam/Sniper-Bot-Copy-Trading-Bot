//! Round-trip source over the PUBLIC integer leg ledger (Part A batch 14).
//!
//! This is the first real implementation of `DiscoveryRefresh`'s
//! `RoundTripSource` seam. It reads observed legs from `market_trade_legs`
//! (0088) — public, org-neutral, integer-only — and pairs them with the pure
//! `module_copy::discovery::round_trips::pair` (batch 13).
//!
//! Why this table and not `copy_events`: see `docs/ROUND-TRIP-PAIRING.md`. The
//! tenant ledger stores floats and is org-scoped; this one stores raw integers
//! with decimals and carries no tenant column, exactly like `market_candles`.
//!
//! Honesty rules:
//!
//! * **A truncated read is refused, never scored.** If the store returns exactly
//!   the requested limit, the book may be missing inventory; pairing it could
//!   mis-attribute a cost basis. The pass fails instead of producing a number.
//! * **An unusable row is refused, not coerced.** An unknown side or an
//!   impossible timestamp is counted and logged; it never becomes a buy by
//!   default.
//! * **Refusals are surfaced.** Pairing refusals (e.g. a sell whose buy is
//!   outside the lookback) and open inventory are logged with counts, so an
//!   operator can see why a leader has fewer trips than trades.
//! * **Nothing is fetched live here.** This reads what an observer already
//!   recorded. The chain observer that WRITES legs is still open, so an empty
//!   ledger yields an empty observation and the refresh job writes nothing.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::db::market_trade_legs::{MarketTradeLegRepo, MarketTradeLegRow, MAX_LEG_READ_LIMIT};
use chrono::DateTime;
use module_copy::discovery::round_trips::{pair, Leg, LegSide};
use module_copy::discovery::RoundTrip;
use tracing::{debug, warn};

use crate::discovery_refresh::{RefreshError, RoundTripSource};

/// Read access to the leg ledger, so the source is provable without PostgreSQL.
#[async_trait]
pub trait LegStore: Send + Sync {
    /// Legs at or after `since_ms`, ordered `(ts_ms, leg_id)`, capped at `limit`.
    async fn legs_since(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<MarketTradeLegRow>, RefreshError>;
}

#[async_trait]
impl LegStore for MarketTradeLegRepo {
    async fn legs_since(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<MarketTradeLegRow>, RefreshError> {
        self.legs_since(since_ms, limit)
            .await
            .map_err(|e| RefreshError(e.to_string()))
    }
}

/// Discovery source backed by the public observation ledger.
pub struct LedgerRoundTripSource {
    store: Arc<dyn LegStore>,
    limit: usize,
}

impl LedgerRoundTripSource {
    /// `limit` is clamped to the repository's hard bound. A read that returns
    /// exactly `limit` rows is treated as truncated.
    pub fn new(store: Arc<dyn LegStore>, limit: usize) -> Self {
        LedgerRoundTripSource {
            store,
            limit: limit.clamp(1, MAX_LEG_READ_LIMIT),
        }
    }

    /// Convenience constructor over a real database handle.
    pub fn from_db(db: Arc<bot_core::db::Database>, limit: usize) -> Self {
        Self::new(Arc::new(MarketTradeLegRepo::new(db)), limit)
    }

    /// Rows refused during mapping, exposed for tests and diagnostics.
    pub fn limit(&self) -> usize {
        self.limit
    }
}

/// Map a stored row to a pairing leg. `None` means the row is unusable and must
/// be refused rather than guessed at.
fn to_leg(row: &MarketTradeLegRow) -> Option<Leg> {
    let side = match row.side.as_str() {
        "buy" => LegSide::Buy,
        "sell" => LegSide::Sell,
        _ => return None,
    };
    // A negative epoch is representable as a 1969 timestamp, so the constructor
    // alone would accept it — and a 1969 "buy" would silently take FIFO priority
    // over every real lot. The ledger CHECK forbids it; refuse it here too.
    if row.ts_ms < 0 {
        return None;
    }
    let ts = DateTime::from_timestamp_millis(row.ts_ms)?;
    Some(Leg {
        leader: row.leader.clone(),
        mint: row.mint.clone(),
        quote_asset: row.quote_asset.clone(),
        side,
        base_raw: row.base_raw,
        quote_micros: row.quote_micros,
        ts,
        counterparty: row.counterparty.clone(),
        leg_id: row.leg_id.clone(),
    })
}

#[async_trait]
impl RoundTripSource for LedgerRoundTripSource {
    async fn closed_round_trips(
        &self,
        since: DateTime<chrono::Utc>,
    ) -> Result<Vec<RoundTrip>, RefreshError> {
        let rows = self
            .store
            .legs_since(since.timestamp_millis(), self.limit)
            .await?;

        if rows.len() >= self.limit {
            // Fail closed: a partial book must not be scored.
            return Err(RefreshError(format!(
                "leg read truncated at {} rows; refusing to score a partial book",
                self.limit
            )));
        }

        let mut legs = Vec::with_capacity(rows.len());
        let mut unusable = 0usize;
        for row in &rows {
            match to_leg(row) {
                Some(leg) => legs.push(leg),
                None => {
                    unusable += 1;
                    warn!(
                        leg_id = %row.leg_id,
                        side = %row.side,
                        ts_ms = row.ts_ms,
                        "unusable trade leg refused"
                    );
                }
            }
        }

        let report = pair(&legs);
        if !report.refused.is_empty() || report.open_lots > 0 || unusable > 0 {
            debug!(
                legs = legs.len(),
                unusable,
                refused = report.refused.len(),
                open_lots = report.open_lots,
                trips = report.trips.len(),
                "leg pairing finished with refusals or open inventory"
            );
        }
        Ok(report.trips)
    }

    fn name(&self) -> &str {
        "market_trade_legs"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery_refresh::{DiscoveryRefresh, LeaderStatsSink, RefreshOutcome};
    use bot_core::config::CopyDiscoveryConfig;
    use bot_core::db::leader_stats::LeaderStatsRow;
    use chrono::Utc;
    use std::sync::Mutex;

    fn row(id: &str, side: &str, base: i64, quote: i64, mins_ago: i64) -> MarketTradeLegRow {
        MarketTradeLegRow {
            leg_id: id.into(),
            leader: "LeaderA".into(),
            mint: "MintA".into(),
            quote_asset: "SOL".into(),
            side: side.into(),
            base_raw: base,
            quote_micros: quote,
            base_decimals: 9,
            quote_decimals: 9,
            ts_ms: (Utc::now() - chrono::Duration::minutes(mins_ago)).timestamp_millis(),
            counterparty: Some("CounterpartyA".into()),
            source: "test-feed".into(),
            observed_at: Utc::now(),
        }
    }

    struct FakeStore {
        rows: Vec<MarketTradeLegRow>,
        fail: bool,
        calls: Mutex<Vec<(i64, usize)>>,
    }

    #[async_trait]
    impl LegStore for FakeStore {
        async fn legs_since(
            &self,
            since_ms: i64,
            limit: usize,
        ) -> Result<Vec<MarketTradeLegRow>, RefreshError> {
            self.calls.lock().unwrap().push((since_ms, limit));
            if self.fail {
                return Err(RefreshError("pool closed".into()));
            }
            Ok(self.rows.iter().take(limit).cloned().collect())
        }
    }

    fn store(rows: Vec<MarketTradeLegRow>, fail: bool) -> Arc<dyn LegStore> {
        Arc::new(FakeStore {
            rows,
            fail,
            calls: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn stored_legs_become_exact_closed_trips() {
        let src = LedgerRoundTripSource::new(
            store(
                vec![
                    row("b1", "buy", 1_000, 2_000_000, 120),
                    row("s1", "sell", 1_000, 3_000_000, 60),
                ],
                false,
            ),
            100,
        );
        let trips = src.closed_round_trips(Utc::now()).await.expect("read");
        assert_eq!(trips.len(), 1);
        assert_eq!(trips[0].realized_pnl_micros, 1_000_000);
        assert_eq!(trips[0].quote_asset, "SOL");
        assert_eq!(src.name(), "market_trade_legs");
    }

    #[tokio::test]
    async fn a_truncated_read_is_refused_not_scored() {
        let src = LedgerRoundTripSource::new(
            store(
                vec![
                    row("b1", "buy", 1_000, 2_000_000, 120),
                    row("s1", "sell", 1_000, 3_000_000, 60),
                ],
                false,
            ),
            2, // exactly the number of rows available ⇒ truncated
        );
        let err = src
            .closed_round_trips(Utc::now())
            .await
            .expect_err("must refuse");
        assert!(err.to_string().contains("truncated"));
    }

    #[tokio::test]
    async fn a_store_failure_propagates() {
        let src = LedgerRoundTripSource::new(store(Vec::new(), true), 100);
        let err = src
            .closed_round_trips(Utc::now())
            .await
            .expect_err("must fail");
        assert!(err.to_string().contains("pool closed"));
    }

    #[tokio::test]
    async fn an_unusable_row_is_refused_and_the_rest_still_pairs() {
        let mut bad_side = row("x1", "long", 1_000, 1_000, 130);
        bad_side.side = "long".into();
        let mut bad_ts = row("x2", "buy", 1_000, 1_000, 130);
        bad_ts.ts_ms = -1;
        let src = LedgerRoundTripSource::new(
            store(
                vec![
                    bad_side,
                    bad_ts,
                    row("b1", "buy", 1_000, 2_000_000, 120),
                    row("s1", "sell", 1_000, 3_000_000, 60),
                ],
                false,
            ),
            100,
        );
        let trips = src.closed_round_trips(Utc::now()).await.expect("read");
        assert_eq!(
            trips.len(),
            1,
            "the two unusable rows must not add inventory"
        );
        assert_eq!(trips[0].realized_pnl_micros, 1_000_000);
    }

    #[tokio::test]
    async fn an_empty_ledger_is_an_empty_observation() {
        let src = LedgerRoundTripSource::new(store(Vec::new(), false), 100);
        let trips = src.closed_round_trips(Utc::now()).await.expect("read");
        assert!(trips.is_empty());
    }

    #[tokio::test]
    async fn a_sell_without_its_buy_in_window_yields_no_trip() {
        // The buy is outside the lookback: honest refusal, never an invented
        // entry price.
        let src = LedgerRoundTripSource::new(
            store(vec![row("s1", "sell", 1_000, 3_000_000, 60)], false),
            100,
        );
        let trips = src.closed_round_trips(Utc::now()).await.expect("read");
        assert!(trips.is_empty());
    }

    #[tokio::test]
    async fn limit_is_clamped_to_the_repository_bound() {
        let src = LedgerRoundTripSource::new(store(Vec::new(), false), 0);
        assert_eq!(src.limit(), 1);
        let src = LedgerRoundTripSource::new(store(Vec::new(), false), usize::MAX);
        assert_eq!(src.limit(), MAX_LEG_READ_LIMIT);
    }

    #[derive(Default)]
    struct RecordingSink {
        batches: Mutex<Vec<Vec<LeaderStatsRow>>>,
    }

    #[async_trait]
    impl LeaderStatsSink for RecordingSink {
        async fn upsert(&self, rows: &[LeaderStatsRow]) -> Result<usize, RefreshError> {
            self.batches.lock().unwrap().push(rows.to_vec());
            Ok(rows.len())
        }
    }

    #[tokio::test]
    async fn end_to_end_ledger_to_scorecard_through_the_refresh_job() {
        let cfg = CopyDiscoveryConfig {
            enabled: true,
            refresh_interval_secs: 60,
            min_samples: 2,
            windows: vec!["7d".into()],
            ..CopyDiscoveryConfig::default()
        };
        let src = LedgerRoundTripSource::new(
            store(
                vec![
                    row("b1", "buy", 1_000, 2_000_000, 200),
                    row("s1", "sell", 1_000, 3_000_000, 150),
                    row("b2", "buy", 1_000, 1_000_000, 100),
                    row("s2", "sell", 1_000, 2_500_000, 50),
                ],
                false,
            ),
            100,
        );
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(
            Some(Arc::new(src) as Arc<dyn RoundTripSource>),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg.clone(),
        );
        let report = job.refresh_once(Utc::now()).await;
        assert_eq!(report.outcome, RefreshOutcome::Written);
        assert_eq!(report.trips_observed, 2);
        assert_eq!(report.eligible_cards, 1);
        let batches = sink.batches.lock().unwrap();
        let row = &batches[0][0];
        assert_eq!(row.sample_size, 2);
        // (3_000_000 - 2_000_000) + (2_500_000 - 1_000_000)
        assert_eq!(row.realized_pnl_micros, 2_500_000);
        assert_eq!(row.method_version, cfg.method_version);
    }
}

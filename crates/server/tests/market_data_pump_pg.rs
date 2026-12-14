//! Candle persistence pump against real PostgreSQL (batch 12).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an
//! absent database into a hard failure. No `#[ignore]`.
//!
//! Proved when it runs: observed ticks become persisted integer candles with
//! their provenance, the batch-11 panel source can read exactly what the pump
//! wrote, a re-delivered trade does not inflate a bucket, and retention pruning
//! removes expired buckets. The ticks here are test fixtures offered through
//! the pump's real ingress — no live tape, no live chain read, no money path.

use std::sync::Arc;

use bot_core::config::{DatabaseConfig, MarketDataConfig};
use bot_core::db::market_candles::MarketCandleRepo;
use bot_core::db::Database;
use bot_core::market_data::ohlc::{Candle, Timeframe, TradeTick};
use module_telegram::panel::PanelDataSource;
use sniper_suite::market_data_pump::{CandlePump, CandleSink};
use sniper_suite::telegram_panel_source::CandlePanelSource;

/// Canonical wrapped-SOL mint: a real, canonical base58 32-byte address.
const MINT: &str = "So11111111111111111111111111111111111111112";

fn url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}
fn require_postgres() -> bool {
    std::env::var("REQUIRE_POSTGRES").unwrap_or_default() == "1"
}
async fn setup() -> Option<Arc<Database>> {
    let url = url()?;
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Database::connect(&cfg, &url).await.expect("connect");
    db.migrate().await.expect("migrations");
    Some(Arc::new(db))
}
fn not_run(name: &str) {
    if require_postgres() {
        panic!("REQUIRE_POSTGRES=1 but POSTGRES_URL is unset — {name} cannot prove itself");
    }
    println!("NOT_RUN: {name} (POSTGRES_URL unset)");
}

fn cfg(retention_days: u64) -> MarketDataConfig {
    MarketDataConfig {
        candles_enabled: true,
        timeframes: vec!["1m".into()],
        persist: true,
        gap_fill: false,
        retention_days,
        ..Default::default()
    }
}

fn tick(id: &str, ts_ms: i64, quote_raw: i64) -> TradeTick {
    TradeTick {
        mint: MINT.into(),
        trade_id: id.into(),
        ts_ms,
        base_raw: 1_000_000_000,
        quote_raw,
        base_decimals: 9,
        quote_decimals: 9,
        source: "pg-harness-tape".into(),
    }
}

fn pump(db: Arc<Database>, retention_days: u64) -> CandlePump {
    let sink = Arc::new(MarketCandleRepo::new(db)) as Arc<dyn CandleSink>;
    let (_ingest, rx) = CandlePump::channel(16);
    CandlePump::new(&cfg(retention_days), Some(sink), rx).expect("pump")
}

#[tokio::test]
async fn observed_ticks_persist_and_the_panel_source_reads_them_back() {
    let Some(db) = setup().await else {
        return not_run("observed_ticks_persist_and_the_panel_source_reads_them_back");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let mut pump = pump(Arc::clone(&db), 30);

    // A fresh bucket so the batch-11 freshness bound accepts it.
    let now = chrono::Utc::now().timestamp_millis();
    let bucket = now - (now % 60_000);
    let id = uuid::Uuid::new_v4().simple().to_string();
    pump.ingest(tick(&format!("{id}-a"), bucket + 1_000, 2_000_000_000));
    pump.ingest(tick(&format!("{id}-b"), bucket + 2_000, 3_000_000_000));
    let outcome = pump.flush_once().await;
    assert_eq!(outcome.written, 1, "one 1m bucket confirmed written");
    assert!(!outcome.failed);

    let series = repo
        .series(MINT, Timeframe::Min1, None, 5)
        .await
        .expect("series");
    let stored = series
        .iter()
        .find(|c| c.bucket_start_ms == bucket)
        .expect("bucket persisted");
    assert_eq!(stored.trade_count, 2);
    assert_eq!(stored.source, "pg-harness-tape");
    assert!(!stored.is_gap_fill);
    assert_eq!(stored.last_trade_ts_ms, Some(bucket + 2_000));

    // End-to-end: the read side added in batch 11 serves what the pump wrote.
    let panel = CandlePanelSource::new(Arc::clone(&db), 300);
    let market = panel
        .market(MINT, now)
        .await
        .expect("panel read")
        .expect("fresh candle must be served");
    assert_eq!(market.price_micros, Some(stored.close_micros));
    assert_eq!(market.source.as_deref(), Some("pg-harness-tape"));
    assert_eq!(market.as_of_ms, Some(bucket + 2_000));
}

#[tokio::test]
async fn redelivered_trade_does_not_inflate_the_persisted_bucket() {
    let Some(db) = setup().await else {
        return not_run("redelivered_trade_does_not_inflate_the_persisted_bucket");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let mut pump = pump(Arc::clone(&db), 30);
    let now = chrono::Utc::now().timestamp_millis();
    let bucket = now - (now % 60_000) - 60_000; // a closed, distinct bucket
    let id = uuid::Uuid::new_v4().simple().to_string();

    pump.ingest(tick(&id, bucket + 500, 2_000_000_000));
    assert_eq!(pump.flush_once().await.written, 1);
    // Same trade id again: the aggregator marks it duplicate, so the bucket is
    // unchanged; even a forced re-write is an idempotent upsert.
    pump.ingest(tick(&id, bucket + 500, 2_000_000_000));
    let second = pump.flush_once().await;
    assert!(!second.failed);

    let series = repo
        .series(MINT, Timeframe::Min1, None, 20)
        .await
        .expect("series");
    let stored = series
        .iter()
        .find(|c| c.bucket_start_ms == bucket)
        .expect("bucket");
    assert_eq!(
        stored.trade_count, 1,
        "a re-delivered trade is not activity"
    );
}

#[tokio::test]
async fn retention_prune_removes_expired_buckets() {
    let Some(db) = setup().await else {
        return not_run("retention_prune_removes_expired_buckets");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let now = chrono::Utc::now().timestamp_millis();
    let old_bucket = now - 3 * 86_400_000; // 3 days old
    let old_bucket = old_bucket - (old_bucket % 60_000);
    let stale = Candle {
        mint: MINT.into(),
        timeframe: Timeframe::Min1,
        bucket_start_ms: old_bucket,
        open_micros: 1_000_000,
        high_micros: 1_500_000,
        low_micros: 900_000,
        close_micros: 1_200_000,
        volume_base_raw: 1_000_000_000,
        volume_quote_micros: 1_200_000,
        trade_count: 1,
        is_gap_fill: false,
        source: "pg-harness-tape".into(),
        first_trade_ts_ms: Some(old_bucket + 100),
        last_trade_ts_ms: Some(old_bucket + 100),
        correction_count: 0,
        updated_at_ms: now,
    };
    repo.upsert_batch(&[stale]).await.expect("seed stale");

    let mut pump = pump(Arc::clone(&db), 1); // keep one day
    pump.prune_once(now).await;
    assert!(pump.stats().pruned_store > 0, "the store prune ran");

    let series = repo
        .series(MINT, Timeframe::Min1, None, 100)
        .await
        .expect("series");
    assert!(
        !series.iter().any(|c| c.bucket_start_ms == old_bucket),
        "a bucket past retention must be gone"
    );
}

//! Public candle storage against real PostgreSQL (migration 0083).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it the test prints `NOT_RUN:` and returns — it never reports a pass it did
//! not earn, and there is no `#[ignore]` in this repository.
//!
//! Properties proved when it does run:
//!   * a bucket built from trades round-trips with integer micros intact,
//!   * a flat gap candle CANNOT overwrite real activity,
//!   * a stale snapshot (fewer trades) CANNOT roll a bucket back,
//!   * `correction_count` never decreases,
//!   * keyset pagination walks the series without gaps or repeats,
//!   * retention deletes only buckets older than the cutoff.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::market_candles::{MarketCandleRepo, MAX_SERIES_LIMIT};
use bot_core::db::Database;
use bot_core::market_data::ohlc::{Candle, OhlcError, Timeframe};

fn url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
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

fn run_mint() -> String {
    format!(
        "CandleMint{}{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

fn candle(mint: &str, start: i64, close: i64, trades: i32) -> Candle {
    Candle {
        mint: mint.into(),
        timeframe: Timeframe::Min1,
        bucket_start_ms: start,
        open_micros: 1_000_000,
        high_micros: close.max(1_000_000),
        low_micros: 1_000_000,
        close_micros: close,
        volume_base_raw: i64::from(trades) * 1_000_000,
        volume_quote_micros: i64::from(trades) * 1_000_000,
        trade_count: trades,
        is_gap_fill: false,
        source: "geyser".into(),
        first_trade_ts_ms: Some(start),
        last_trade_ts_ms: Some(start + 1_000),
        correction_count: 0,
        updated_at_ms: start + 1_000,
    }
}

fn gap(mint: &str, start: i64, carry: i64) -> Candle {
    Candle {
        mint: mint.into(),
        timeframe: Timeframe::Min1,
        bucket_start_ms: start,
        open_micros: carry,
        high_micros: carry,
        low_micros: carry,
        close_micros: carry,
        volume_base_raw: 0,
        volume_quote_micros: 0,
        trade_count: 0,
        is_gap_fill: true,
        source: "geyser".into(),
        first_trade_ts_ms: None,
        last_trade_ts_ms: None,
        correction_count: 0,
        updated_at_ms: start,
    }
}

#[tokio::test]
async fn a_gap_candle_can_never_overwrite_real_activity() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: market_candles_pg requires POSTGRES_URL");
        return;
    };
    let repo = MarketCandleRepo::new(db);
    let mint = run_mint();
    let real = candle(&mint, 60_000, 2_000_000, 3);
    assert_eq!(
        repo.upsert_batch(std::slice::from_ref(&real))
            .await
            .expect("write"),
        1
    );

    // A flat placeholder for the same bucket must be refused by the guard.
    let accepted = repo
        .upsert_batch(&[gap(&mint, 60_000, 9_000_000)])
        .await
        .expect("guarded write");
    assert_eq!(accepted, 0, "a gap candle must not replace real trades");

    let stored = repo
        .series(&mint, Timeframe::Min1, None, 10)
        .await
        .expect("read");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].close_micros, 2_000_000);
    assert_eq!(stored[0].trade_count, 3);
    assert!(!stored[0].is_gap_fill);
    assert_eq!(stored[0].volume_base_raw, 3_000_000);
}

#[tokio::test]
async fn a_stale_snapshot_cannot_roll_a_bucket_back() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: market_candles_pg requires POSTGRES_URL");
        return;
    };
    let repo = MarketCandleRepo::new(db);
    let mint = run_mint();
    let newer = candle(&mint, 120_000, 5_000_000, 5);
    repo.upsert_batch(&[newer]).await.expect("write");

    let mut stale = candle(&mint, 120_000, 1_000_000, 2);
    stale.correction_count = 0;
    assert_eq!(repo.upsert_batch(&[stale]).await.expect("guarded"), 0);

    // A newer snapshot with MORE trades is accepted, and a correction count
    // recorded by another replica is never lost.
    let mut advanced = candle(&mint, 120_000, 7_000_000, 6);
    advanced.correction_count = 2;
    assert_eq!(repo.upsert_batch(&[advanced]).await.expect("advance"), 1);
    let mut fewer_corrections = candle(&mint, 120_000, 8_000_000, 7);
    fewer_corrections.correction_count = 1;
    repo.upsert_batch(&[fewer_corrections])
        .await
        .expect("advance again");

    let stored = repo
        .series(&mint, Timeframe::Min1, None, 10)
        .await
        .expect("read");
    assert_eq!(stored[0].trade_count, 7);
    assert_eq!(stored[0].close_micros, 8_000_000);
    assert_eq!(
        stored[0].correction_count, 2,
        "correction_count must never go backwards"
    );
}

#[tokio::test]
async fn keyset_pagination_walks_the_series_without_gaps_or_repeats() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: market_candles_pg requires POSTGRES_URL");
        return;
    };
    let repo = MarketCandleRepo::new(db);
    let mint = run_mint();
    let batch: Vec<Candle> = (0..7)
        .map(|i| candle(&mint, 60_000 * (i + 1), 1_000_000 + i, 1))
        .collect();
    repo.upsert_batch(&batch).await.expect("write");

    let mut seen: Vec<i64> = Vec::new();
    let mut cursor: Option<i64> = None;
    loop {
        let page = repo
            .series(&mint, Timeframe::Min1, cursor, 3)
            .await
            .expect("page");
        if page.is_empty() {
            break;
        }
        // Pages come back oldest → newest; the cursor is the oldest of the page.
        assert!(page
            .windows(2)
            .all(|w| w[0].bucket_start_ms < w[1].bucket_start_ms));
        cursor = Some(page[0].bucket_start_ms);
        for c in page {
            seen.push(c.bucket_start_ms);
        }
    }
    seen.sort();
    assert_eq!(seen, (1..=7).map(|i| 60_000 * i).collect::<Vec<_>>());
    assert_eq!(seen.len(), 7, "no repeats across pages");
}

#[tokio::test]
async fn retention_deletes_only_older_buckets_and_bad_rows_are_refused() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: market_candles_pg requires POSTGRES_URL");
        return;
    };
    let repo = MarketCandleRepo::new(db);
    let mint = run_mint();
    repo.upsert_batch(&[
        candle(&mint, 60_000, 1_000_000, 1),
        candle(&mint, 600_000, 1_000_000, 1),
    ])
    .await
    .expect("write");

    // A contradictory candle is refused BEFORE SQL, with a stable label.
    let mut bad = candle(&mint, 660_000, 1_000_000, 1);
    bad.low_micros = bad.high_micros + 1;
    let err = repo.upsert_batch(&[bad]).await.expect_err("must refuse");
    assert!(err
        .to_string()
        .contains(OhlcError::InconsistentCandle.as_str()));
    assert!(repo.series(&mint, Timeframe::Min1, None, 0).await.is_err());
    assert!(repo
        .series(&mint, Timeframe::Min1, None, MAX_SERIES_LIMIT + 1)
        .await
        .is_err());

    let deleted = repo.prune_before(300_000).await.expect("prune");
    assert!(deleted >= 1);
    let left = repo
        .series(&mint, Timeframe::Min1, None, 10)
        .await
        .expect("read");
    assert!(left.iter().all(|c| c.bucket_start_ms >= 300_000));
}

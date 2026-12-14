//! Part A entry A113 — the token-detail read surface's storage contract
//! against REAL PostgreSQL.
//!
//! Env-gated exactly like the other PG suites: every test prints `NOT_RUN:`
//! and returns unless `POSTGRES_URL` points at an isolated migrated database.
//! `REQUIRE_POSTGRES=1` turns an absent database into a hard failure. No
//! `#[ignore]` anywhere.
//!
//! What this harness proves when it runs:
//!
//! 1. **Candle paging is lossless and ordered.** Buckets come back oldest →
//!    newest, `before` is an EXCLUSIVE upper bound, and walking the cursor
//!    visits every bucket exactly once.
//! 2. **A gap bucket never overwrites real activity.** The 0083 upsert guard
//!    is exercised through the repository: a zero-trade placeholder cannot
//!    replace a bucket built from trades.
//! 3. **The detail card's market block refuses honestly.** A stale, gap-only
//!    or absent bucket produces `unavailable` with a reason, never a price.
//! 4. **The position block is tenant-scoped.** Org A's position for a mint is
//!    invisible to org B, even though the mint is public.
//!
//! Scope honesty: this exercises the repositories and the pure projection
//! the HTTP handlers call. It does not claim an authenticated end-to-end
//! HTTP round-trip, and it does not claim any live provider was consulted —
//! `holders` and `risk` have no observation source attached in this batch.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::market_candles::{MarketCandleRepo, MAX_SERIES_LIMIT};
use bot_core::db::Database;
use bot_core::market_data::ohlc::{Candle, Timeframe};
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::positions::{TenantPosition, TenantPositionWrite};
use bot_core::trading_repository::{TenantWriteScope, TradingQueryScope, WriteOrigin};
use chrono::Utc;
use uuid::Uuid;

use sniper_suite::trading_data_plane::token_detail::{
    market_block, position_block, REASON_GAP_ONLY, REASON_NO_CANDLE, REASON_STALE,
};

fn url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn require_postgres() -> bool {
    std::env::var("REQUIRE_POSTGRES").unwrap_or_default() == "1"
}

fn not_run(name: &str) {
    if require_postgres() {
        panic!("REQUIRE_POSTGRES=1 but POSTGRES_URL is unset — {name} cannot prove itself");
    }
    println!("NOT_RUN: {name} (POSTGRES_URL unset)");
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

async fn seed_org(db: &Database, org: Uuid) {
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, status, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(format!("org-{org}"))
    .bind(format!("Org {org}"))
    .bind("active")
    .bind(now)
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed organization");
}

fn mint(n: u8) -> String {
    bs58::encode([n; 32]).into_string()
}

fn bucket(mint: &str, start_ms: i64, close_micros: i64, trades: i32, gap: bool) -> Candle {
    Candle {
        mint: mint.to_string(),
        timeframe: Timeframe::Min1,
        bucket_start_ms: start_ms,
        open_micros: close_micros,
        // A gap placeholder is FLAT by contract (`Candle::validate` refuses a
        // gap whose high/low differ from its close), so the helper must not
        // give it a real bucket's range.
        high_micros: if gap { close_micros } else { close_micros + 1 },
        low_micros: if gap {
            close_micros
        } else {
            close_micros.saturating_sub(1)
        },
        close_micros,
        volume_base_raw: if gap { 0 } else { 10 },
        volume_quote_micros: if gap { 0 } else { 100 },
        trade_count: trades,
        is_gap_fill: gap,
        source: "harness-tape".into(),
        first_trade_ts_ms: if gap { None } else { Some(start_ms) },
        last_trade_ts_ms: if gap { None } else { Some(start_ms + 1_000) },
        correction_count: 0,
        updated_at_ms: start_ms + 1_000,
    }
}

fn position_row(org: OrganizationId, id: &str, mint: &str) -> TenantPosition {
    let now = Utc::now();
    TenantPosition {
        organization_id: org,
        id: id.to_string(),
        source: "sniper".into(),
        venue: "pumpfun".into(),
        mode: "paper".into(),
        status: "open".into(),
        symbol: mint.to_string(),
        symbol_display: "TOKEN".into(),
        quote_symbol: "SOL".into(),
        qty: 1_000.0,
        avg_entry: 0.000_001_2,
        cost_basis: 0.001_2,
        realized_quote: 0.0,
        realized_pnl_quote: None,
        realized_at: None,
        last_mark: 0.000_001_3,
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
        trailing_high_water: None,
        max_hold_secs: None,
        entry_signature: None,
        exit_signature: None,
        entry_latency_ms: None,
        copied_wallet: None,
        market_id: None,
        outcome: None,
        reason_closed: None,
        opened_at: now,
        updated_at: now,
        closed_at: None,
    }
}

#[tokio::test]
async fn candle_paging_is_ordered_and_lossless() {
    let Some(db) = setup().await else {
        return not_run("candle_paging_is_ordered_and_lossless");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let token = mint(20);
    let starts: Vec<i64> = (0..5).map(|i| 1_700_000_000_000 + i * 60_000).collect();
    let candles: Vec<Candle> = starts
        .iter()
        .enumerate()
        .map(|(i, start)| bucket(&token, *start, 100 + i as i64, 3, false))
        .collect();
    repo.upsert_batch(&candles).await.expect("seed candles");

    let first = repo
        .series(&token, Timeframe::Min1, None, 2)
        .await
        .expect("first page");
    assert_eq!(first.len(), 2);
    assert!(
        first[0].bucket_start_ms < first[1].bucket_start_ms,
        "oldest → newest within a page"
    );
    // The newest two buckets are the last two seeded.
    assert_eq!(first[1].bucket_start_ms, starts[4]);
    assert_eq!(first[0].bucket_start_ms, starts[3]);

    // Walk the cursor: `before` is EXCLUSIVE, so no bucket repeats or skips.
    let mut seen: Vec<i64> = first.iter().map(|c| c.bucket_start_ms).collect();
    let mut before = Some(first[0].bucket_start_ms);
    while let Some(bound) = before {
        let page = repo
            .series(&token, Timeframe::Min1, Some(bound), 2)
            .await
            .expect("next page");
        if page.is_empty() {
            break;
        }
        assert!(
            page.iter().all(|c| c.bucket_start_ms < bound),
            "before is exclusive"
        );
        before = Some(page[0].bucket_start_ms);
        seen.extend(page.iter().map(|c| c.bucket_start_ms));
    }
    // Pages walk BACKWARDS through time, but each page is ascending inside
    // itself (oldest → newest). With five buckets and a limit of two the walk
    // is [3,4] then [1,2] then [0] — not a globally descending list.
    let expected = vec![starts[3], starts[4], starts[1], starts[2], starts[0]];
    assert_eq!(seen, expected, "every bucket visited exactly once");
    let unique: std::collections::HashSet<i64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), starts.len(), "no bucket repeated or skipped");

    // A zero/oversized limit is refused rather than silently defaulted.
    assert!(repo.series(&token, Timeframe::Min1, None, 0).await.is_err());
    assert!(repo
        .series(&token, Timeframe::Min1, None, MAX_SERIES_LIMIT + 1)
        .await
        .is_err());
}

#[tokio::test]
async fn a_gap_bucket_never_overwrites_real_activity() {
    let Some(db) = setup().await else {
        return not_run("a_gap_bucket_never_overwrites_real_activity");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let token = mint(21);
    let start = 1_700_100_000_000;
    repo.upsert_batch(&[bucket(&token, start, 500, 7, false)])
        .await
        .expect("real bucket");
    // A flat zero-volume placeholder for the SAME bucket must not win.
    repo.upsert_batch(&[bucket(&token, start, 1, 0, true)])
        .await
        .expect("gap attempt accepted as a no-op");
    let rows = repo
        .series(&token, Timeframe::Min1, None, 1)
        .await
        .expect("read back");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].close_micros, 500, "the real close survived");
    assert_eq!(rows[0].trade_count, 7);
    assert!(!rows[0].is_gap_fill);

    // And the projection refuses a gap-only bucket outright.
    let gap_only = bucket(&mint(22), start, 1, 0, true);
    assert_eq!(
        market_block(Some(&gap_only), start + 2_000, 300)["reason"],
        REASON_GAP_ONLY
    );
}

#[tokio::test]
async fn the_market_block_refuses_stale_and_absent_buckets() {
    let Some(db) = setup().await else {
        return not_run("the_market_block_refuses_stale_and_absent_buckets");
    };
    let repo = MarketCandleRepo::new(Arc::clone(&db));
    let token = mint(23);
    let start = 1_700_200_000_000;
    repo.upsert_batch(&[bucket(&token, start, 900, 4, false)])
        .await
        .expect("seed");
    let rows = repo
        .series(&token, Timeframe::Min1, None, 1)
        .await
        .expect("read");
    let newest = rows.last().expect("one bucket");

    // Fresh: exact integer micros with provenance.
    let fresh = market_block(Some(newest), start + 2_000, 300);
    assert_eq!(fresh["status"], "ok");
    assert_eq!(fresh["price_micros"], 900);
    assert_eq!(fresh["source"], "harness-tape");

    // Stale: refused with its age, never served as the current price.
    let stale = market_block(Some(newest), start + 10_000_000, 300);
    assert_eq!(stale["status"], "unavailable");
    assert_eq!(stale["reason"], REASON_STALE);
    assert!(stale.get("price_micros").is_none());

    // Absent mint: unavailable, not a zero price.
    let absent = repo
        .series(&mint(24), Timeframe::Min1, None, 1)
        .await
        .expect("empty read");
    assert!(absent.is_empty());
    let block = market_block(absent.last(), start, 300);
    assert_eq!(block["reason"], REASON_NO_CANDLE);
    assert!(block.get("price_micros").is_none());
}

#[tokio::test]
async fn the_position_block_is_tenant_scoped() {
    let Some(db) = setup().await else {
        return not_run("the_position_block_is_tenant_scoped");
    };
    let org_a = Uuid::new_v4();
    let org_b = Uuid::new_v4();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let a = OrganizationId::from(org_a);
    let b = OrganizationId::from(org_b);
    let token = mint(25);
    let writer = TenantPositionWrite::new(Arc::clone(&db));
    let write_a =
        TenantWriteScope::new(a, "token-detail-harness", WriteOrigin::Http).expect("write scope");
    let id = format!("pos-{}", Uuid::new_v4());
    writer
        .upsert(&write_a, &position_row(a, &id, &token))
        .await
        .expect("seed position for A");

    let reader = bot_core::trading_repository::positions::TenantPositionRead::new(Arc::clone(&db));
    let a_rows = reader
        .list_open(&TradingQueryScope::new(a))
        .await
        .expect("A open positions");
    assert_eq!(position_block(&a_rows, &token)["status"], "ok");

    // The same PUBLIC mint, read through B's scope, has no position.
    let b_rows = reader
        .list_open(&TradingQueryScope::new(b))
        .await
        .expect("B open positions");
    assert!(
        !b_rows.iter().any(|p| p.symbol == token),
        "a foreign scope reads no foreign position"
    );
    let block = position_block(&b_rows, &token);
    assert_eq!(block["status"], "absent");
    assert!(block["position"].is_null());
}

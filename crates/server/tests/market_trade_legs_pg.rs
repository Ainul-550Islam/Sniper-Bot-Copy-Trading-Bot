//! Public integer leg ledger + ledger-backed discovery source against real
//! PostgreSQL (batch 14).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without it
//! each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an absent
//! database into a hard failure. No `#[ignore]`.
//!
//! Proved when it runs: an observed leg is stored once and a re-delivery is
//! idempotent, a CONFLICTING re-delivery is refused without committing the
//! batch, the table carries no tenant column, legs pair into scorecards through
//! the real refresh job, and retention pruning removes old legs. The legs here
//! are test fixtures written through the real repository — the chain observer
//! that would write them in production is still open and is NOT exercised.

use std::sync::Arc;

use bot_core::config::{CopyDiscoveryConfig, DatabaseConfig};
use bot_core::db::leader_stats::LeaderStatsRepo;
use bot_core::db::market_trade_legs::{MarketTradeLegRepo, MarketTradeLegRow};
use bot_core::db::Database;
use chrono::Utc;
use sniper_suite::discovery_refresh::{DiscoveryRefresh, LeaderStatsSink, RefreshOutcome};
use sniper_suite::ledger_round_trip_source::LedgerRoundTripSource;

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

fn leg(id: &str, leader: &str, side: &str, base: i64, quote: i64, ts_ms: i64) -> MarketTradeLegRow {
    MarketTradeLegRow {
        leg_id: id.into(),
        leader: leader.into(),
        mint: "So11111111111111111111111111111111111111112".into(),
        quote_asset: "SOL".into(),
        side: side.into(),
        base_raw: base,
        quote_micros: quote,
        base_decimals: 9,
        quote_decimals: 9,
        ts_ms,
        counterparty: Some("Counterparty1111111111111111111111111111111".into()),
        source: "pg-harness-feed".into(),
        observed_at: Utc::now(),
    }
}

#[tokio::test]
async fn redelivery_is_idempotent_and_conflict_is_refused() {
    let Some(db) = setup().await else {
        return not_run("redelivery_is_idempotent_and_conflict_is_refused");
    };
    let repo = MarketTradeLegRepo::new(Arc::clone(&db));
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let id = format!("{suffix}-b1");
    let leader = format!("lead-{suffix}");
    let now = Utc::now().timestamp_millis();
    let original = leg(&id, &leader, "buy", 1_000, 2_000_000, now - 120_000);

    let first = repo
        .upsert_batch(std::slice::from_ref(&original))
        .await
        .expect("insert");
    assert_eq!(first.inserted, 1);
    assert_eq!(first.duplicates, 0);

    // Same economics again: a duplicate, not a second observation.
    let again = repo
        .upsert_batch(std::slice::from_ref(&original))
        .await
        .expect("redelivery");
    assert_eq!(again.inserted, 0);
    assert_eq!(again.duplicates, 1);

    // Same leg_id, DIFFERENT economics: refused, and the batch must not commit
    // even though it also contains a valid new leg.
    let mut restated = original.clone();
    restated.quote_micros = 9_999_999;
    let fresh_id = format!("{suffix}-b2");
    let fresh = leg(&fresh_id, &leader, "buy", 1_000, 1_000_000, now - 110_000);
    let err = repo
        .upsert_batch(&[fresh, restated])
        .await
        .expect_err("a conflicting re-delivery must be refused");
    assert!(
        err.to_string().contains("conflicting_redelivery"),
        "unexpected error: {err}"
    );

    let rows = repo.legs_since(now - 300_000, 100).await.expect("read");
    assert!(
        !rows.iter().any(|r| r.leg_id == fresh_id),
        "the aborted batch must not have committed its valid row either"
    );
    let stored = rows.iter().find(|r| r.leg_id == id).expect("original kept");
    assert_eq!(stored.quote_micros, 2_000_000, "economics are immutable");
}

#[tokio::test]
async fn the_ledger_is_public_and_carries_no_tenant_column() {
    let Some(db) = setup().await else {
        return not_run("the_ledger_is_public_and_carries_no_tenant_column");
    };
    let rows = sqlx::query_scalar::<_, String>(
        r#"SELECT column_name FROM information_schema.columns
           WHERE table_schema = 'public' AND table_name = 'market_trade_legs'"#,
    )
    .fetch_all(db.pool())
    .await
    .expect("columns");
    assert!(!rows.is_empty(), "table must exist");
    for forbidden in ["organization_id", "org_id", "tenant_id"] {
        assert!(
            !rows.iter().any(|c| c == forbidden),
            "a public observation ledger must not be tenant-keyed"
        );
    }
    // No float column may exist: every amount is an integer.
    let floats = sqlx::query_scalar::<_, String>(
        r#"SELECT column_name FROM information_schema.columns
           WHERE table_schema = 'public' AND table_name = 'market_trade_legs'
             AND data_type IN ('real','double precision','numeric')"#,
    )
    .fetch_all(db.pool())
    .await
    .expect("types");
    assert!(
        floats.is_empty(),
        "no float/numeric money column: {floats:?}"
    );
}

#[tokio::test]
async fn stored_legs_refresh_into_public_scorecards() {
    let Some(db) = setup().await else {
        return not_run("stored_legs_refresh_into_public_scorecards");
    };
    let legs = MarketTradeLegRepo::new(Arc::clone(&db));
    let stats = LeaderStatsRepo::new(Arc::clone(&db));
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let leader = format!("scored-{suffix}");
    let now = Utc::now().timestamp_millis();

    legs.upsert_batch(&[
        leg(
            &format!("{suffix}-b1"),
            &leader,
            "buy",
            1_000,
            2_000_000,
            now - 400_000,
        ),
        leg(
            &format!("{suffix}-s1"),
            &leader,
            "sell",
            1_000,
            3_000_000,
            now - 300_000,
        ),
        leg(
            &format!("{suffix}-b2"),
            &leader,
            "buy",
            1_000,
            1_000_000,
            now - 200_000,
        ),
        leg(
            &format!("{suffix}-s2"),
            &leader,
            "sell",
            1_000,
            2_500_000,
            now - 100_000,
        ),
    ])
    .await
    .expect("seed legs");

    let cfg = CopyDiscoveryConfig {
        enabled: true,
        refresh_interval_secs: 60,
        min_samples: 2,
        windows: vec!["7d".into()],
        max_candidates: 100,
        ..CopyDiscoveryConfig::default()
    };
    let source = Arc::new(LedgerRoundTripSource::from_db(Arc::clone(&db), 10_000));
    let job = DiscoveryRefresh::new(
        Some(source),
        Arc::new(LeaderStatsRepo::new(Arc::clone(&db))) as Arc<dyn LeaderStatsSink>,
        cfg.clone(),
    );
    let report = job.refresh_once(Utc::now()).await;
    assert_eq!(report.outcome, RefreshOutcome::Written);
    assert!(report.trips_observed >= 2);

    let stored = stats
        .get(&leader, "7d", &cfg.method_version)
        .await
        .expect("get")
        .expect("scorecard derived from the ledger");
    assert_eq!(stored.sample_size, 2);
    assert_eq!(stored.realized_pnl_micros, 2_500_000);
    assert!(stored.eligible);
}

#[tokio::test]
async fn retention_prune_removes_old_legs() {
    let Some(db) = setup().await else {
        return not_run("retention_prune_removes_old_legs");
    };
    let repo = MarketTradeLegRepo::new(Arc::clone(&db));
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let id = format!("{suffix}-old");
    let now = Utc::now().timestamp_millis();
    let old_ts = now - 40 * 86_400_000;
    repo.upsert_batch(&[leg(
        &id,
        &format!("old-{suffix}"),
        "buy",
        1_000,
        1_000,
        old_ts,
    )])
    .await
    .expect("seed");
    let removed = repo
        .prune_before(now - 30 * 86_400_000)
        .await
        .expect("prune");
    assert!(removed > 0);
    let rows = repo.legs_since(old_ts - 1, 1_000).await.expect("read");
    assert!(!rows.iter().any(|r| r.leg_id == id));
}

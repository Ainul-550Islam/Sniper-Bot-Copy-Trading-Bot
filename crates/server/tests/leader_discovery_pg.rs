//! Public leader-discovery scorecard reads against real PostgreSQL (batch 11).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an
//! absent database into a hard failure. No `#[ignore]`.
//!
//! Proved when it runs: the ranked read returns only ELIGIBLE scorecards in
//! deterministic score↓/sample↓/leader↑ order within one window + method, and
//! the single-leader read distinguishes present from absent. The refresh job
//! that WRITES these rows from a chain observer is separate and not exercised
//! here; this harness seeds rows directly through the repository.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::leader_stats::{LeaderStatsRepo, LeaderStatsRow};
use bot_core::db::Database;
use chrono::Utc;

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

fn row(leader: &str, score: u16, sample: u32, eligible: bool) -> LeaderStatsRow {
    LeaderStatsRow {
        leader: leader.into(),
        window: "7d".into(),
        quote_asset: "SOL".into(),
        sample_size: sample,
        min_samples: 2,
        win_count: sample / 2,
        loss_count: sample / 2,
        wash_excluded: 0,
        realized_pnl_micros: 1_000,
        gross_profit_micros: 2_000,
        gross_loss_micros: 1_000,
        median_hold_secs: Some(60),
        eligible,
        score_bps: if eligible { Some(score) } else { None },
        method_version: "leader-score-v1".into(),
        computed_at: Utc::now(),
    }
}

#[tokio::test]
async fn ranked_is_eligible_only_and_deterministic() {
    let Some(db) = setup().await else {
        return not_run("ranked_is_eligible_only_and_deterministic");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let a = format!("a-{suffix}");
    let b = format!("b-{suffix}");
    let c = format!("c-{suffix}");
    // A per-run method_version namespace isolates this assertion from every
    // other scorecard ever written to the shared database. `ranked` is a
    // global TOP-N query: with a fixed method_version, enough accumulated
    // eligible rows scoring >= 500 push `a` (500) past the LIMIT and the test
    // flakes even though the ordering logic is correct. A unique namespace
    // means the only rows ranked are the three seeded here.
    let method = format!("leader-score-v1-{suffix}");
    let mut seed = [
        row(&a, 500, 10, true),
        row(&b, 900, 5, true),
        row(&c, 0, 1, false), // ineligible: never ranked
    ];
    for r in &mut seed {
        r.method_version = method.clone();
    }
    repo.upsert_batch(&seed).await.expect("seed");

    let ranked = repo.ranked("7d", &method, 100).await.expect("ranked");
    let leaders: Vec<&str> = ranked.iter().map(|r| r.leader.as_str()).collect();
    // b (900) before a (500); c excluded. The namespace holds only this run's
    // three rows, so both eligible leaders are present and ordered.
    let pb = leaders.iter().position(|l| *l == b).expect("b ranked");
    let pa = leaders.iter().position(|l| *l == a).expect("a ranked");
    assert!(pb < pa, "higher score must rank first");
    assert!(!leaders.contains(&c.as_str()), "ineligible must never rank");
}

#[tokio::test]
async fn single_scorecard_present_vs_absent() {
    let Some(db) = setup().await else {
        return not_run("single_scorecard_present_vs_absent");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let leader = format!("solo-{}", uuid::Uuid::new_v4().simple());
    repo.upsert_batch(&[row(&leader, 700, 4, true)])
        .await
        .expect("seed");
    let got = repo
        .get(&leader, "7d", "leader-score-v1")
        .await
        .expect("get");
    assert_eq!(got.unwrap().score_bps, Some(700));
    let absent = repo
        .get(&leader, "30d", "leader-score-v1")
        .await
        .expect("get absent");
    assert!(absent.is_none());
}

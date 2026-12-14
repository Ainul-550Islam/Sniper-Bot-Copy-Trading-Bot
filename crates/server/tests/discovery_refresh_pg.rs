//! Leader-discovery refresh job against real PostgreSQL (batch 12).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an
//! absent database into a hard failure. No `#[ignore]`.
//!
//! Proved when it runs: observed closed round trips become versioned public
//! scorecards through the real repository, an ineligible leader is stored with
//! its honesty columns but never ranked, and an EMPTY observation leaves
//! existing history byte-for-byte alone. The round-trip source here is a test
//! fixture implementing the real seam — the chain observer itself is still
//! open and is NOT exercised. No live chain read, no follow, no money path.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::config::{CopyDiscoveryConfig, DatabaseConfig};
use bot_core::db::leader_stats::LeaderStatsRepo;
use bot_core::db::Database;
use chrono::{DateTime, Utc};
use module_copy::discovery::RoundTrip;
use sniper_suite::discovery_refresh::{
    DiscoveryRefresh, LeaderStatsSink, RefreshError, RefreshOutcome, RoundTripSource,
};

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

fn cfg() -> CopyDiscoveryConfig {
    CopyDiscoveryConfig {
        enabled: true,
        refresh_interval_secs: 60,
        min_samples: 2,
        windows: vec!["7d".into()],
        max_candidates: 100,
        ..Default::default()
    }
}

/// Test fixture standing in for the (still open) chain observer.
struct FixtureObserver {
    trips: Vec<RoundTrip>,
}

#[async_trait]
impl RoundTripSource for FixtureObserver {
    async fn closed_round_trips(
        &self,
        _since: DateTime<Utc>,
    ) -> Result<Vec<RoundTrip>, RefreshError> {
        Ok(self.trips.clone())
    }
    fn name(&self) -> &str {
        "pg-harness-fixture"
    }
}

fn trip(leader: &str, pnl: i64, now: DateTime<Utc>) -> RoundTrip {
    RoundTrip {
        leader: leader.into(),
        quote_asset: "SOL".into(),
        realized_pnl_micros: pnl,
        hold_secs: 3_600,
        closed_at: now - chrono::Duration::hours(2),
        counterparty: Some("Counterparty1111111111111111111111111111111".into()),
    }
}

fn job(db: Arc<Database>, trips: Vec<RoundTrip>) -> DiscoveryRefresh {
    let sink = Arc::new(LeaderStatsRepo::new(db)) as Arc<dyn LeaderStatsSink>;
    DiscoveryRefresh::new(
        Some(Arc::new(FixtureObserver { trips }) as Arc<dyn RoundTripSource>),
        sink,
        cfg(),
    )
}

#[tokio::test]
async fn observed_trips_become_versioned_scorecards() {
    let Some(db) = setup().await else {
        return not_run("observed_trips_become_versioned_scorecards");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let now = Utc::now();
    let leader = format!("lead-{}", uuid::Uuid::new_v4().simple());
    let job = job(
        Arc::clone(&db),
        vec![
            trip(&leader, 5_000_000, now),
            trip(&leader, -1_000_000, now),
        ],
    );

    let report = job.refresh_once(now).await;
    assert_eq!(report.outcome, RefreshOutcome::Written);
    assert_eq!(report.rows_written, 1);
    assert_eq!(report.eligible_cards, 1);

    let stored = repo
        .get(&leader, "7d", &cfg().method_version)
        .await
        .expect("get")
        .expect("scorecard persisted");
    assert_eq!(stored.sample_size, 2);
    assert_eq!(stored.realized_pnl_micros, 4_000_000);
    assert!(stored.eligible);
    assert!(stored.score_bps.is_some());
    assert_eq!(stored.method_version, cfg().method_version);

    let ranked = repo
        .ranked("7d", &cfg().method_version, 1000)
        .await
        .expect("ranked");
    assert!(
        ranked.iter().any(|r| r.leader == leader),
        "an eligible refreshed leader must be discoverable"
    );
}

#[tokio::test]
async fn ineligible_leader_is_stored_but_never_ranked() {
    let Some(db) = setup().await else {
        return not_run("ineligible_leader_is_stored_but_never_ranked");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let now = Utc::now();
    let leader = format!("thin-{}", uuid::Uuid::new_v4().simple());
    let job = job(Arc::clone(&db), vec![trip(&leader, 9_000_000, now)]);

    let report = job.refresh_once(now).await;
    assert_eq!(report.outcome, RefreshOutcome::Written);
    assert_eq!(report.eligible_cards, 0, "one trip is below min_samples");

    let stored = repo
        .get(&leader, "7d", &cfg().method_version)
        .await
        .expect("get")
        .expect("row kept with its honesty columns");
    assert!(!stored.eligible);
    assert!(stored.score_bps.is_none());
    assert_eq!(stored.min_samples, 2);

    let ranked = repo
        .ranked("7d", &cfg().method_version, 1000)
        .await
        .expect("ranked");
    assert!(
        !ranked.iter().any(|r| r.leader == leader),
        "an unsampled wallet must never appear in discovery"
    );
}

#[tokio::test]
async fn empty_observation_leaves_existing_history_untouched() {
    let Some(db) = setup().await else {
        return not_run("empty_observation_leaves_existing_history_untouched");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let now = Utc::now();
    let leader = format!("keep-{}", uuid::Uuid::new_v4().simple());

    // First pass writes a real scorecard.
    let first = job(
        Arc::clone(&db),
        vec![trip(&leader, 2_000_000, now), trip(&leader, 1_000_000, now)],
    )
    .refresh_once(now)
    .await;
    assert_eq!(first.outcome, RefreshOutcome::Written);
    let before = repo
        .get(&leader, "7d", &cfg().method_version)
        .await
        .expect("get")
        .expect("seeded");

    // Second pass observes nothing: it must not restate or delete the row.
    let second = job(Arc::clone(&db), Vec::new()).refresh_once(now).await;
    assert_eq!(second.outcome, RefreshOutcome::EmptyObservation);
    assert_eq!(second.rows_written, 0);

    let after = repo
        .get(&leader, "7d", &cfg().method_version)
        .await
        .expect("get")
        .expect("history must survive an empty read");
    assert_eq!(after.computed_at, before.computed_at);
    assert_eq!(after.realized_pnl_micros, before.realized_pnl_micros);
    assert_eq!(after.sample_size, before.sample_size);
}

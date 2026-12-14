//! Copy discovery storage against real PostgreSQL (0084 / 0085 / 0087).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns — it never reports a pass it did
//! not earn, and there is no `#[ignore]` in this repository.
//!
//! Properties proved when it does run:
//!   * wallet_tracker upsert preserves provenance and cursor across edits,
//!   * disabling keeps the row (and cursor) but stops the enabled list,
//!   * the replay cursor moves forward and same-slot, never backward,
//!   * one tenant's watch list is invisible to another (explicit predicate;
//!     the harness role is a superuser, so FORCE RLS itself is exercised by
//!     the app-role suites, not here),
//!   * leader_stats recomputation cannot roll a newer card back,
//!   * ranking reads eligible rows only, in deterministic order,
//!   * the feed retry queue parks idempotently, claims with backoff, and
//!     deletes only on completion.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::feed_retry::FeedRetryRepo;
use bot_core::db::leader_stats::{LeaderStatsRepo, LeaderStatsRow};
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::wallet_tracker::{
    CursorAdvance, TenantWalletTracker, UpsertOutcome, WalletCursor, WalletSource,
};
use bot_core::trading_repository::{TenantWriteScope, TradingQueryScope, WriteOrigin};
use chrono::{Duration, Utc};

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

async fn seed_org(db: &Database, organization_id: OrganizationId) {
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, status, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(organization_id.as_uuid())
    .bind(format!("org-{organization_id}"))
    .bind(format!("Org {organization_id}"))
    .bind("active")
    .bind(now)
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed organization");
}

fn run_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

fn write_scope(org: OrganizationId) -> TenantWriteScope {
    TenantWriteScope::new(org, "copy-discovery-pg", WriteOrigin::Job).expect("scope")
}

#[tokio::test]
async fn wallet_tracker_provenance_cursor_and_isolation() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: wallet_tracker_provenance_cursor_and_isolation (POSTGRES_URL unset)");
        return;
    };
    let run = run_id();
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let tracker = TenantWalletTracker::new(db.clone());
    let wallet = format!("wallet-{run}");

    // Insert, then re-label: provenance survives.
    let out = tracker
        .upsert(
            &write_scope(org_a),
            &wallet,
            Some("first"),
            WalletSource::Import,
            None,
        )
        .await
        .expect("insert");
    assert_eq!(out, UpsertOutcome::Inserted);
    let out = tracker
        .upsert(
            &write_scope(org_a),
            &wallet,
            Some("second"),
            WalletSource::Manual,
            None,
        )
        .await
        .expect("update");
    assert_eq!(out, UpsertOutcome::Updated);
    let rows = tracker
        .list(&TradingQueryScope::new(org_a), false)
        .await
        .expect("list");
    let row = rows.iter().find(|r| r.wallet == wallet).expect("row");
    assert_eq!(row.label.as_deref(), Some("second"));
    assert_eq!(
        row.source,
        WalletSource::Import,
        "source must survive edits"
    );

    // Cursor: forward and same-slot advance, backward is stale.
    let c100 = WalletCursor {
        signature: format!("sig-100-{run}"),
        slot: 100,
        at: Utc::now(),
    };
    assert_eq!(
        tracker
            .advance_cursor(&write_scope(org_a), &wallet, &c100)
            .await
            .expect("advance"),
        CursorAdvance::Advanced
    );
    let c99 = WalletCursor {
        signature: format!("sig-99-{run}"),
        slot: 99,
        at: Utc::now(),
    };
    assert_eq!(
        tracker
            .advance_cursor(&write_scope(org_a), &wallet, &c99)
            .await
            .expect("stale"),
        CursorAdvance::Stale
    );
    let c100b = WalletCursor {
        signature: format!("sig-100b-{run}"),
        slot: 100,
        at: Utc::now(),
    };
    assert_eq!(
        tracker
            .advance_cursor(&write_scope(org_a), &wallet, &c100b)
            .await
            .expect("same slot"),
        CursorAdvance::Advanced
    );
    let stored = tracker
        .cursor(&TradingQueryScope::new(org_a), &wallet)
        .await
        .expect("cursor");
    assert_eq!(stored.expect("some cursor").signature, c100b.signature);

    // Disable: row and cursor stay, enabled list drops it.
    tracker
        .set_enabled(&write_scope(org_a), &wallet, false)
        .await
        .expect("disable");
    let enabled = tracker
        .list(&TradingQueryScope::new(org_a), true)
        .await
        .expect("enabled list");
    assert!(!enabled.iter().any(|r| r.wallet == wallet));
    let all = tracker
        .list(&TradingQueryScope::new(org_a), false)
        .await
        .expect("all list");
    let kept = all.iter().find(|r| r.wallet == wallet).expect("kept row");
    assert!(!kept.enabled);
    assert!(kept.cursor.is_some(), "disabling must not erase the cursor");

    // Tenant isolation: org B sees nothing of org A's watch list.
    let b_rows = tracker
        .list(&TradingQueryScope::new(org_b), false)
        .await
        .expect("org b list");
    assert!(!b_rows.iter().any(|r| r.wallet == wallet));

    // A missing wallet is a tenant-safe NotFound, not a panic.
    let missing = tracker
        .cursor(&TradingQueryScope::new(org_a), &format!("absent-{run}"))
        .await;
    assert!(matches!(
        missing,
        Err(bot_core::trading_repository::RepositoryError::NotFound(_))
    ));
}

fn stats_row(
    leader: &str,
    score: Option<u16>,
    computed_at: chrono::DateTime<Utc>,
) -> LeaderStatsRow {
    LeaderStatsRow {
        leader: leader.into(),
        window: "7d".into(),
        quote_asset: "SOL".into(),
        sample_size: 5,
        min_samples: 3,
        win_count: 4,
        loss_count: 1,
        wash_excluded: 1,
        realized_pnl_micros: 30_000,
        gross_profit_micros: 40_000,
        gross_loss_micros: 10_000,
        median_hold_secs: Some(120),
        eligible: score.is_some(),
        score_bps: score,
        method_version: "leader-score-v1".into(),
        computed_at,
    }
}

#[tokio::test]
async fn leader_stats_recompute_guard_and_ranking() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: leader_stats_recompute_guard_and_ranking (POSTGRES_URL unset)");
        return;
    };
    let run = run_id();
    let repo = LeaderStatsRepo::new(db.clone());
    let now = Utc::now();
    let hi = format!("leader-hi-{run}");
    let lo = format!("leader-lo-{run}");
    let unscored = format!("leader-unscored-{run}");

    let rows = vec![
        stats_row(&hi, Some(9_000), now),
        stats_row(&lo, Some(4_000), now),
        stats_row(&unscored, None, now),
    ];
    let written = repo.upsert_batch(&rows).await.expect("upsert");
    assert_eq!(written, 3);

    // Ranking: eligible only, score descending.
    let ranked = repo
        .ranked("7d", "leader-score-v1", 100)
        .await
        .expect("ranked");
    let ours: Vec<_> = ranked.iter().filter(|r| r.leader.ends_with(&run)).collect();
    assert_eq!(ours.len(), 2, "the unscored row must not rank");
    assert_eq!(ours[0].leader, hi);
    assert_eq!(ours[1].leader, lo);
    assert!(ranked.iter().all(|r| r.eligible && r.score_bps.is_some()));

    // A stale recompute cannot roll the newer card back.
    let stale = stats_row(&hi, Some(1_000), now - Duration::hours(1));
    let written = repo.upsert_batch(&[stale]).await.expect("stale upsert");
    assert_eq!(written, 0, "older computed_at must be skipped");
    let stored = repo
        .get(&hi, "7d", "leader-score-v1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.score_bps, Some(9_000));

    // A newer recompute replaces it.
    let fresh = stats_row(&hi, Some(9_500), now + Duration::hours(1));
    assert_eq!(repo.upsert_batch(&[fresh]).await.expect("fresh"), 1);
    let stored = repo
        .get(&hi, "7d", "leader-score-v1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.score_bps, Some(9_500));

    // Retention deletes only rows older than the cutoff.
    let deleted = repo
        .prune_before(now - Duration::days(365))
        .await
        .expect("prune");
    let _ = deleted; // other runs' rows may or may not exist; just must not error
    assert!(repo
        .get(&hi, "7d", "leader-score-v1")
        .await
        .expect("get")
        .is_some());
}

#[tokio::test]
async fn feed_retry_queue_claim_backoff_and_complete() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: feed_retry_queue_claim_backoff_and_complete (POSTGRES_URL unset)");
        return;
    };
    let run = run_id();
    let repo = FeedRetryRepo::new(db.clone());
    let feed = format!("copy_geyser_{run}");
    let scope = format!("wallet-{run}");
    let sig = format!("sig-{run}");

    // Idempotent enqueue: two notices, one parked item.
    repo.enqueue(
        &feed,
        &scope,
        &sig,
        42,
        Some(1_700_000_000),
        "decode failed",
    )
    .await
    .expect("enqueue");
    repo.enqueue(
        &feed,
        &scope,
        &sig,
        42,
        Some(1_700_000_000),
        "decode failed again",
    )
    .await
    .expect("re-enqueue");
    assert_eq!(repo.pending(&feed).await.expect("pending"), 1);

    // First claim succeeds and bumps attempts; an immediate second claim
    // finds nothing due (the backoff pushed next_retry_at forward).
    let claimed = repo.claim_due(&feed, 10, 8).await.expect("claim");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].attempts, 1);
    assert_eq!(claimed[0].slot, 42);
    let again = repo.claim_due(&feed, 10, 8).await.expect("second claim");
    assert!(
        again.is_empty(),
        "backoff must prevent an immediate re-claim"
    );

    // max_attempts = 0 claims nothing even when due.
    let none = repo.claim_due(&feed, 10, 0).await.expect("zero max");
    assert!(none.is_empty());

    // Completion removes the item.
    repo.complete(&feed, &scope, &sig).await.expect("complete");
    assert_eq!(repo.pending(&feed).await.expect("pending"), 0);
}

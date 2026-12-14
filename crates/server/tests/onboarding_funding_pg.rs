//! Onboarding wallet-funding selection against real PostgreSQL (GAP 110).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns — it never reports a pass it
//! did not earn, and there is no `#[ignore]` in this repository. Set
//! `REQUIRE_POSTGRES=1` to turn an absent database into a hard failure.
//!
//! Properties proved when it does run (the corrected per-`(chain, address,
//! asset)` selection, not the old `MAX(ts)`-per-address conflation):
//!   * an old positive snapshot superseded by a newer ZERO snapshot for the
//!     SAME (chain, address, asset) does NOT count as funded;
//!   * a different asset whose LATEST snapshot is positive DOES count
//!     (per-asset, never conflated across assets/chains);
//!   * a timestamp tie is broken deterministically by `id DESC`;
//!   * an inactive wallet binding is never funded;
//!   * the exact numeric column is preferred, with a float fallback.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use chrono::{Duration, Utc};

use sniper_suite::trading_data_plane::onboarding::tenant_has_funded_wallet;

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

async fn seed_org(db: &Database, org: OrganizationId) {
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, status, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(org.as_uuid())
    .bind(format!("org-{org}"))
    .bind(format!("Org {org}"))
    .bind("active")
    .bind(now)
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed organization");
}

async fn bind_wallet(db: &Database, org: OrganizationId, label: &str, address: &str, active: bool) {
    sqlx::query(
        "INSERT INTO tenant_bindings (organization_id, kind, label, reference, active) \
         VALUES ($1,'wallet',$2,$3,$4)",
    )
    .bind(org.as_uuid())
    .bind(label)
    .bind(address)
    .bind(active)
    .execute(db.pool())
    .await
    .expect("bind wallet");
}

/// Insert one balance snapshot. `usd_exact` populates the exact numeric
/// column (preferred); `usd_float` populates the legacy float column.
#[allow(clippy::too_many_arguments)]
async fn snap(
    db: &Database,
    org: OrganizationId,
    chain: &str,
    address: &str,
    asset: &str,
    ts: chrono::DateTime<Utc>,
    usd_exact: Option<&str>,
    usd_float: Option<f64>,
) {
    sqlx::query(
        "INSERT INTO balance_snapshots \
         (organization_id, chain, address, asset, amount, usd_value, usd_value_exact, ts, source) \
         VALUES ($1,$2,$3,$4,$5,$6,$7::numeric,$8,'test')",
    )
    .bind(org.as_uuid())
    .bind(chain)
    .bind(address)
    .bind(asset)
    .bind(1.0_f64)
    .bind(usd_float)
    .bind(usd_exact)
    .bind(ts)
    .execute(db.pool())
    .await
    .expect("snapshot");
}

fn addr(tag: &str) -> String {
    format!(
        "Addr{tag}-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

#[tokio::test]
async fn funding_uses_latest_per_chain_address_asset() {
    let Some(db) = setup().await else {
        not_run("funding_uses_latest_per_chain_address_asset");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let a = addr("latest");
    bind_wallet(&db, org, "w1", &a, true).await;
    let now = Utc::now();

    // Old positive SOL superseded by a newer ZERO SOL (same chain/asset).
    snap(
        &db,
        org,
        "solana",
        &a,
        "SOL",
        now - Duration::seconds(60),
        Some("5.0"),
        None,
    )
    .await;
    snap(&db, org, "solana", &a, "SOL", now, Some("0.0"), None).await;
    assert!(
        !tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "a superseded positive balance must not count as funded"
    );

    // A different asset whose LATEST is positive ⇒ funded (per-asset).
    snap(&db, org, "solana", &a, "USDC", now, Some("1.25"), None).await;
    assert!(
        tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "a positive latest balance on another asset funds the wallet"
    );
}

#[tokio::test]
async fn funding_tie_break_is_deterministic_by_id() {
    let Some(db) = setup().await else {
        not_run("funding_tie_break_is_deterministic_by_id");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let a = addr("tie");
    bind_wallet(&db, org, "w1", &a, true).await;
    let ts = Utc::now();

    // Same ts; the later insert (higher id) is ZERO and must win id DESC.
    snap(&db, org, "solana", &a, "SOL", ts, Some("9.0"), None).await;
    snap(&db, org, "solana", &a, "SOL", ts, Some("0.0"), None).await;
    assert!(
        !tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "the id-DESC tie-break must select the newer zero row, not the tied positive"
    );
}

#[tokio::test]
async fn funding_requires_an_active_wallet_binding() {
    let Some(db) = setup().await else {
        not_run("funding_requires_an_active_wallet_binding");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let a = addr("inactive");
    bind_wallet(&db, org, "w1", &a, false).await;
    snap(&db, org, "solana", &a, "SOL", Utc::now(), Some("7.0"), None).await;
    assert!(
        !tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "an inactive binding is never funded, regardless of balance"
    );
}

#[tokio::test]
async fn funding_prefers_exact_and_falls_back_to_float() {
    let Some(db) = setup().await else {
        not_run("funding_prefers_exact_and_falls_back_to_float");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let a = addr("exact");
    bind_wallet(&db, org, "w1", &a, true).await;
    let now = Utc::now();

    // Exact zero overrides a positive float on the SAME latest row.
    snap(&db, org, "solana", &a, "SOL", now, Some("0.0"), Some(50.0)).await;
    assert!(
        !tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "the exact numeric value wins over the legacy float"
    );

    // A different asset with only a float value still funds via the fallback.
    snap(&db, org, "solana", &a, "USDC", now, None, Some(2.5)).await;
    assert!(
        tenant_has_funded_wallet(db.pool(), org).await.unwrap(),
        "the float fallback funds when no exact value is present"
    );
}

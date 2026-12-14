//! Durable Telegram UX settings adapter against real PostgreSQL (batch 11).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an
//! absent database into a hard failure. No `#[ignore]`.
//!
//! Proved when it runs: a put/get round-trip through the tenant-scoped 0082
//! table, the compiled default for an absent row, cross-organization
//! isolation for the same (chat, user), and refusal of an unattributable
//! Telegram identity.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use module_telegram::i18n::Locale;
use module_telegram::settings::{SettingsError, SettingsStore, UserSettings};
use sniper_suite::telegram_settings_store::PgSettingsStore;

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

#[tokio::test]
async fn settings_round_trip_and_default() {
    let Some(db) = setup().await else {
        return not_run("settings_round_trip_and_default");
    };
    let org = OrganizationId::from(uuid::Uuid::new_v4());
    seed_org(&db, org).await;
    let store = PgSettingsStore::new(Arc::clone(&db), org);

    // Absent row → compiled defaults.
    assert_eq!(store.get(100, 200).await.unwrap(), UserSettings::default());

    let s = UserSettings {
        language: Locale::Bn,
        alerts_enabled: false,
        slippage_bps: 250,
        default_buy_lamports: 5_000_000,
        panel_compact: true,
    };
    store.put(100, 200, &s).await.unwrap();
    assert_eq!(store.get(100, 200).await.unwrap(), s);
}

#[tokio::test]
async fn settings_are_isolated_per_organization() {
    let Some(db) = setup().await else {
        return not_run("settings_are_isolated_per_organization");
    };
    let a = OrganizationId::from(uuid::Uuid::new_v4());
    let b = OrganizationId::from(uuid::Uuid::new_v4());
    seed_org(&db, a).await;
    seed_org(&db, b).await;
    let sa = PgSettingsStore::new(Arc::clone(&db), a);
    let sb = PgSettingsStore::new(Arc::clone(&db), b);

    let s = UserSettings {
        language: Locale::Bn,
        ..UserSettings::default()
    };
    sa.put(7, 7, &s).await.unwrap();
    // Same (chat, user) in another org keeps its own defaults.
    assert_eq!(sb.get(7, 7).await.unwrap(), UserSettings::default());
    assert_eq!(sa.get(7, 7).await.unwrap().language, Locale::Bn);
}

#[tokio::test]
async fn unattributable_identity_is_refused() {
    let Some(db) = setup().await else {
        return not_run("unattributable_identity_is_refused");
    };
    let org = OrganizationId::from(uuid::Uuid::new_v4());
    seed_org(&db, org).await;
    let store = PgSettingsStore::new(Arc::clone(&db), org);
    assert_eq!(store.get(1, 0).await.unwrap_err(), SettingsError::Storage);
    assert_eq!(
        store.put(1, 0, &UserSettings::default()).await.unwrap_err(),
        SettingsError::Storage
    );
}

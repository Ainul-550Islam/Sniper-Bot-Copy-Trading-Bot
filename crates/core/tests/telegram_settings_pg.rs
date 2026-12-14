//! Telegram per-user UX settings against real PostgreSQL (0082).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without
//! it each test prints `NOT_RUN:` and returns — it never reports a pass it did
//! not earn, and there is no `#[ignore]` in this repository.
//!
//! Properties proved when it does run:
//!   * an absent row reads as `None` (defaults apply upstream, never invented),
//!   * upsert inserts then updates the same (org, chat, user) row in place,
//!   * out-of-bounds values are refused as `Validation` BEFORE any write,
//!   * one tenant's settings are invisible to another (explicit predicate;
//!     the harness role is a superuser, so FORCE RLS itself is exercised by
//!     the app-role suites, not here).

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::telegram_settings::{
    TelegramLanguage, TelegramSettingsValues, TenantTelegramSettings,
};
use bot_core::trading_repository::{TenantWriteScope, TradingQueryScope, WriteOrigin};
use chrono::Utc;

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

fn write_scope(org: OrganizationId) -> TenantWriteScope {
    TenantWriteScope::new(org, "telegram-ux", WriteOrigin::Operator).expect("write scope")
}

#[tokio::test]
async fn absent_row_reads_none_then_upsert_round_trips() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: telegram_settings_pg round_trip (POSTGRES_URL unset)");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let repo = TenantTelegramSettings::new(db.clone());
    let read = TradingQueryScope::new(org);

    // Absent ⇒ None (defaults are an upstream concern, never a fabricated row).
    assert!(repo.get(&read, 100, 200).await.expect("get").is_none());

    let values = TelegramSettingsValues {
        language: TelegramLanguage::Bn,
        alerts_enabled: false,
        slippage_bps: 250,
        default_buy_lamports: 1_000_000,
        panel_compact: true,
    };
    repo.upsert(&write_scope(org), 100, 200, &values)
        .await
        .expect("upsert");
    let row = repo
        .get(&read, 100, 200)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(row.values, values);
    assert_eq!(row.chat_id, 100);
    assert_eq!(row.user_id, 200);

    // Update in place: same key, new values.
    let updated = TelegramSettingsValues {
        language: TelegramLanguage::En,
        slippage_bps: 500,
        ..values
    };
    repo.upsert(&write_scope(org), 100, 200, &updated)
        .await
        .expect("update");
    let row = repo
        .get(&read, 100, 200)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(row.values, updated);
}

#[tokio::test]
async fn out_of_bounds_values_are_refused_before_write() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: telegram_settings_pg validation (POSTGRES_URL unset)");
        return;
    };
    let org = OrganizationId::new();
    seed_org(&db, org).await;
    let repo = TenantTelegramSettings::new(db.clone());

    let bad = TelegramSettingsValues {
        slippage_bps: 10_001,
        ..Default::default()
    };
    let err = repo
        .upsert(&write_scope(org), 1, 2, &bad)
        .await
        .unwrap_err();
    assert_eq!(err.as_str(), "validation");
    // Nothing was written.
    assert!(repo
        .get(&TradingQueryScope::new(org), 1, 2)
        .await
        .expect("get")
        .is_none());

    let negative = TelegramSettingsValues {
        default_buy_lamports: -1,
        ..Default::default()
    };
    assert!(repo
        .upsert(&write_scope(org), 1, 2, &negative)
        .await
        .is_err());
}

#[tokio::test]
async fn one_tenants_settings_are_invisible_to_another() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: telegram_settings_pg isolation (POSTGRES_URL unset)");
        return;
    };
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let repo = TenantTelegramSettings::new(db.clone());

    let values = TelegramSettingsValues {
        language: TelegramLanguage::Bn,
        ..Default::default()
    };
    repo.upsert(&write_scope(org_a), 7, 8, &values)
        .await
        .expect("upsert a");

    // Same chat/user ids, different tenant ⇒ invisible.
    assert!(repo
        .get(&TradingQueryScope::new(org_b), 7, 8)
        .await
        .expect("get b")
        .is_none());
    // The owning tenant still sees its row.
    let row = repo
        .get(&TradingQueryScope::new(org_a), 7, 8)
        .await
        .expect("get a")
        .expect("present");
    assert_eq!(row.organization_id, org_a);
    assert_eq!(row.values.language, TelegramLanguage::Bn);
}

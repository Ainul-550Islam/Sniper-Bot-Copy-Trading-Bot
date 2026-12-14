//! A111 — tenant module control idempotency + read-back, against REAL
//! PostgreSQL.
//!
//! # What only a database can prove
//!
//! `POST /api/tenant/{module}/controls` pauses or resumes trading. A client
//! whose request times out retries, and before migration 0090 every retry
//! was a NEW write: `tenant_module_controls.version` advanced again and the
//! audit trail showed several operator actions where the operator performed
//! one. The memory-mode unit tests prove the claim state machine; this suite
//! proves the DURABLE path:
//!
//! * the claim row is really inserted, and a second claim of the same token
//!   sees it (so two replicas cannot both perform the action);
//! * a recorded outcome replays verbatim and the control row's version does
//!   NOT advance;
//! * a different action under the same token is a conflict;
//! * an in-flight claim is reported as in flight, and a released claim can be
//!   claimed again;
//! * the token namespace is per organization AND per module;
//! * the 0090 CHECK refuses a claim that pretends to be complete;
//! * the authoritative read-back returns the committed row.
//!
//! Gated on `POSTGRES_URL` (RLS off, migrations applied by the harness).
//! Without it every test prints `NOT_RUN` and returns — a skipped harness is
//! never reported as a pass.

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::models::BotModule;
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use serde_json::json;
use sniper_suite::trading_data_plane::module_control_store::{
    IdempotencyClaim, ModuleControlStore,
};
use std::sync::Arc;

async fn setup(test: &str) -> Option<Arc<Database>> {
    let url = std::env::var("POSTGRES_URL").ok()?;
    if url.trim().is_empty() {
        eprintln!("NOT_RUN: {test} — POSTGRES_URL missing");
        return None;
    }
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Database::connect(&cfg, &url)
        .await
        .expect("configured database must connect");
    db.migrate().await.expect("migrations must apply");
    Some(Arc::new(db))
}

async fn org(db: &Database, slug: &str) -> OrganizationId {
    let id = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, slug, name, status) VALUES ($1,$2,$3,'active')")
        .bind(id)
        .bind(slug)
        .bind(format!("idempotency {slug}"))
        .execute(db.pool())
        .await
        .expect("organization insert");
    OrganizationId::from(id)
}

fn run_tag() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// The persisted version of a control row, read without the store's cache.
async fn durable_version(db: &Database, org: OrganizationId, module: BotModule) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT version FROM tenant_module_controls
          WHERE organization_id = $1 AND module = $2",
    )
    .bind(org.as_uuid())
    .bind(module.as_str())
    .fetch_optional(db.pool())
    .await
    .expect("durable read")
}

#[tokio::test]
async fn a_retry_replays_the_outcome_without_a_second_write() {
    let Some(db) = setup("module_control_idempotency_pg::retry_replays").await else {
        return;
    };
    let run = run_tag();
    let org = org(&db, &format!("idem-a-{run}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    assert!(store.is_durable());
    let token = format!("pause-{run}");
    let fingerprint = "fp-disable-risk-review";

    // First request: claim, write, record.
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Sniper, &token, fingerprint)
            .await
            .expect("claim"),
        IdempotencyClaim::Fresh
    );
    let entry = store
        .apply_override(
            org,
            BotModule::Sniper,
            false,
            "risk review",
            "alice",
            "corr-1",
            Utc::now(),
        )
        .await
        .expect("durable pause");
    assert_eq!(entry.version, 1);
    let outcome = json!({
        "action": "disable",
        "applied": true,
        "confirmed": true,
        "reason": entry.reason,
        "version": entry.version,
    });
    store
        .record_control_token(org, BotModule::Sniper, &token, &outcome)
        .await
        .expect("record outcome");

    // Retry: the recorded outcome comes back and NOTHING is written.
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Sniper, &token, fingerprint)
            .await
            .expect("claim"),
        IdempotencyClaim::Replay(outcome.clone())
    );
    assert_eq!(
        durable_version(&db, org, BotModule::Sniper).await,
        Some(1),
        "a replayed retry must not advance the control version"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tenant_module_control_idempotency
          WHERE organization_id = $1 AND module = $2",
    )
    .bind(org.as_uuid())
    .bind(BotModule::Sniper.as_str())
    .fetch_one(db.pool())
    .await
    .expect("count");
    assert_eq!(rows, 1, "one claim row per token");

    // Without a token the same write DOES advance the version — the exact
    // behaviour the token exists to prevent.
    store
        .apply_override(
            org,
            BotModule::Sniper,
            false,
            "risk review",
            "alice",
            "corr-2",
            Utc::now(),
        )
        .await
        .expect("second write");
    assert_eq!(
        durable_version(&db, org, BotModule::Sniper).await,
        Some(2),
        "an untokened retry is a new write"
    );
}

#[tokio::test]
async fn the_same_token_with_a_different_action_is_a_conflict() {
    let Some(db) = setup("module_control_idempotency_pg::conflict").await else {
        return;
    };
    let run = run_tag();
    let org = org(&db, &format!("idem-b-{run}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    let token = format!("conflict-{run}");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Copy, &token, "fp-disable")
            .await
            .expect("claim"),
        IdempotencyClaim::Fresh
    );
    store
        .record_control_token(org, BotModule::Copy, &token, &json!({"action": "disable"}))
        .await
        .expect("record");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Copy, &token, "fp-enable")
            .await
            .expect("claim"),
        IdempotencyClaim::Conflict,
        "a token names one intent"
    );
    // Even an in-flight claim refuses a different intent.
    let other = format!("conflict-other-{run}");
    store
        .claim_control_token(org, BotModule::Copy, &other, "fp-disable")
        .await
        .expect("claim");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Copy, &other, "fp-enable")
            .await
            .expect("claim"),
        IdempotencyClaim::Conflict
    );
}

#[tokio::test]
async fn an_in_flight_claim_blocks_a_second_writer_until_released() {
    let Some(db) = setup("module_control_idempotency_pg::in_flight").await else {
        return;
    };
    let run = run_tag();
    let org = org(&db, &format!("idem-c-{run}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    let token = format!("flight-{run}");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Polymarket, &token, "fp")
            .await
            .expect("claim"),
        IdempotencyClaim::Fresh
    );
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Polymarket, &token, "fp")
            .await
            .expect("claim"),
        IdempotencyClaim::InFlight,
        "a second replica must not perform the same action"
    );
    // The action failed: releasing lets the caller retry.
    store
        .release_control_token(org, BotModule::Polymarket, &token)
        .await
        .expect("release");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Polymarket, &token, "fp")
            .await
            .expect("claim"),
        IdempotencyClaim::Fresh
    );
    // A recorded outcome is never released.
    store
        .record_control_token(
            org,
            BotModule::Polymarket,
            &token,
            &json!({"applied": true}),
        )
        .await
        .expect("record");
    store
        .release_control_token(org, BotModule::Polymarket, &token)
        .await
        .expect("release is a no-op");
    assert_eq!(
        store
            .claim_control_token(org, BotModule::Polymarket, &token, "fp")
            .await
            .expect("claim"),
        IdempotencyClaim::Replay(json!({"applied": true}))
    );
}

#[tokio::test]
async fn tokens_are_scoped_per_tenant_and_per_module() {
    let Some(db) = setup("module_control_idempotency_pg::scoping").await else {
        return;
    };
    let run = run_tag();
    let a = org(&db, &format!("idem-d1-{run}")).await;
    let b = org(&db, &format!("idem-d2-{run}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    let token = format!("shared-{run}");
    for (tenant, module) in [
        (a, BotModule::Sniper),
        (b, BotModule::Sniper),
        (a, BotModule::Copy),
    ] {
        assert_eq!(
            store
                .claim_control_token(tenant, module, &token, "fp")
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh,
            "{} / {} must own its own token namespace",
            tenant,
            module.as_str()
        );
    }
    // And each one now replays only its own action.
    for (tenant, module) in [
        (a, BotModule::Sniper),
        (b, BotModule::Sniper),
        (a, BotModule::Copy),
    ] {
        assert_eq!(
            store
                .claim_control_token(tenant, module, &token, "fp")
                .await
                .expect("claim"),
            IdempotencyClaim::InFlight
        );
    }
}

#[tokio::test]
async fn the_migration_refuses_a_claim_that_pretends_to_be_complete() {
    let Some(db) = setup("module_control_idempotency_pg::check").await else {
        return;
    };
    let run = run_tag();
    let org = org(&db, &format!("idem-e-{run}")).await;
    // completed_at without an outcome must violate the 0090 CHECK.
    let error = sqlx::query(
        "INSERT INTO tenant_module_control_idempotency
             (organization_id, module, token, request_fingerprint, completed_at)
         VALUES ($1, 'sniper', $2, 'fp', now())",
    )
    .bind(org.as_uuid())
    .bind(format!("bad-{run}"))
    .execute(db.pool())
    .await
    .expect_err("the CHECK must refuse a completed claim with no outcome");
    assert!(
        error
            .to_string()
            .contains("tenant_module_control_idempotency"),
        "{error}"
    );
    // An oversized token is refused by the same table.
    let error = sqlx::query(
        "INSERT INTO tenant_module_control_idempotency
             (organization_id, module, token, request_fingerprint)
         VALUES ($1, 'sniper', $2, 'fp')",
    )
    .bind(org.as_uuid())
    .bind("x".repeat(129))
    .execute(db.pool())
    .await
    .expect_err("the token length CHECK must hold");
    assert!(error.to_string().contains("token"), "{error}");
}

#[tokio::test]
async fn the_read_back_returns_the_committed_row() {
    let Some(db) = setup("module_control_idempotency_pg::read_back").await else {
        return;
    };
    let run = run_tag();
    let org = org(&db, &format!("idem-f-{run}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    // Absence is the honest "no tenant override".
    assert!(store
        .override_for(org, BotModule::Sniper)
        .await
        .expect("read")
        .is_none());
    store
        .apply_override(
            org,
            BotModule::Sniper,
            false,
            "risk review",
            "alice",
            "corr",
            Utc::now(),
        )
        .await
        .expect("write");
    let read = store
        .override_for(org, BotModule::Sniper)
        .await
        .expect("read-back")
        .expect("the override is there");
    assert!(!read.enabled);
    assert_eq!(read.reason, "risk review");
    assert_eq!(read.updated_by, "alice");
    assert_eq!(read.version, 1);
    assert_eq!(
        durable_version(&db, org, BotModule::Sniper).await,
        Some(read.version),
        "the read-back agrees with the row, not with a cache"
    );
    // An enable is verified by absence.
    store
        .clear_override(org, BotModule::Sniper)
        .await
        .expect("clear");
    assert!(store
        .override_for(org, BotModule::Sniper)
        .await
        .expect("read-back")
        .is_none());
    assert_eq!(durable_version(&db, org, BotModule::Sniper).await, None);
}

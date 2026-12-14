//! Part A entry A131 — the tracked-wallet watch list (0084) and the REST
//! surface's repository contract against REAL PostgreSQL under RLS.
//!
//! Env-gated exactly like the other PG suites: every test prints `NOT_RUN:`
//! and returns unless `POSTGRES_URL` points at an isolated migrated database.
//! `REQUIRE_POSTGRES=1` turns an absent database into a hard failure and
//! `REQUIRE_RLS=1` turns an absent RLS foundation into a hard failure. No
//! `#[ignore]` anywhere.
//!
//! What this harness proves when it runs:
//!
//! 1. **CRUD round-trips.** Insert → read → relabel → disable → re-enable,
//!    with the row's provenance and cursor intact at every step.
//! 2. **An edit never rewrites provenance.** A second upsert with a different
//!    `source` keeps the ORIGINAL source, because 0084's ON CONFLICT path
//!    only refreshes label/notes.
//! 3. **Disabling retains the row.** The watch list keeps provenance and the
//!    replay cursor so re-enabling resumes rather than replaying history.
//! 4. **The cursor only moves forward.** A stale slot is `Stale`, not a write.
//! 5. **Tenant isolation under RLS.** Org A cannot see org B's rows, an unset
//!    tenant context sees nothing, and a cross-tenant WRITE is refused by the
//!    policy's WITH CHECK — asserted with a NON-BYPASS role, because a
//!    superuser would silently skip the policy and prove nothing.
//!
//! Scope honesty: this exercises the repository the HTTP handlers call. It
//! does not claim an end-to-end authenticated HTTP round-trip (that needs a
//! running server with credentials), and it does not claim the copy feed
//! advanced any cursor on its own.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::wallet_tracker::{
    cursor_instant, CursorAdvance, TenantWalletTracker, UpsertOutcome, WalletCursor, WalletSource,
};
use bot_core::trading_repository::{TenantWriteScope, TradingQueryScope, WriteOrigin};
use chrono::Utc;
use sqlx::Row;
use uuid::Uuid;

fn url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn require_postgres() -> bool {
    std::env::var("REQUIRE_POSTGRES").unwrap_or_default() == "1"
}

fn require_rls() -> bool {
    std::env::var("REQUIRE_RLS").unwrap_or_default() == "1"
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

fn address(n: u8) -> String {
    bs58::encode([n; 32]).into_string()
}

fn write_scope(org: OrganizationId) -> TenantWriteScope {
    TenantWriteScope::new(org, "wallet-tracker-harness", WriteOrigin::Http).expect("write scope")
}

async fn rls_foundation(db: &Database) -> bool {
    sqlx::query("SELECT to_regprocedure('app.current_org_id()') IS NOT NULL AS ok")
        .fetch_one(db.pool())
        .await
        .expect("regprocedure")
        .get("ok")
}

/// Pick a role under which RLS is actually enforced, or `None` when the
/// current role already is non-bypass.
async fn rls_probe_role(pool: &sqlx::PgPool) -> Option<String> {
    let enforced: bool = sqlx::query(
        "SELECT NOT (rolsuper OR rolbypassrls) AS enforced FROM pg_roles \
         WHERE rolname = current_user",
    )
    .fetch_one(pool)
    .await
    .expect("current_user attributes")
    .get("enforced");
    if enforced {
        return None;
    }
    sqlx::query(
        "DO $$ BEGIN \
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'batch20_tracker_probe') THEN \
                 CREATE ROLE batch20_tracker_probe NOLOGIN NOBYPASSRLS; \
             END IF; \
         END $$",
    )
    .execute(pool)
    .await
    .expect("create probe role");
    sqlx::query(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON public.wallet_tracker TO batch20_tracker_probe",
    )
    .execute(pool)
    .await
    .expect("grant probe table");
    sqlx::query("GRANT SELECT ON public.organizations TO batch20_tracker_probe")
        .execute(pool)
        .await
        .expect("grant organizations");
    sqlx::query("GRANT EXECUTE ON FUNCTION app.current_org_id() TO batch20_tracker_probe")
        .execute(pool)
        .await
        .expect("grant tenant function");
    Some("batch20_tracker_probe".to_string())
}

#[tokio::test]
async fn crud_round_trips_and_provenance_survives_edits() {
    let Some(db) = setup().await else {
        return not_run("crud_round_trips_and_provenance_survives_edits");
    };
    let org = Uuid::new_v4();
    seed_org(&db, org).await;
    let org_id = OrganizationId::from(org);
    let tracker = TenantWalletTracker::new(Arc::clone(&db));
    let write = write_scope(org_id);
    let read = TradingQueryScope::new(org_id);
    let wallet = address(2);

    let outcome = tracker
        .upsert(&write, &wallet, Some("first"), WalletSource::Import, None)
        .await
        .expect("insert");
    assert_eq!(outcome, UpsertOutcome::Inserted);

    // A second upsert claiming a DIFFERENT source must not rewrite it.
    let outcome = tracker
        .upsert(
            &write,
            &wallet,
            Some("renamed"),
            WalletSource::Discovery,
            Some("note"),
        )
        .await
        .expect("update");
    assert_eq!(outcome, UpsertOutcome::Updated);
    let rows = tracker.list(&read, false).await.expect("list");
    let row = rows.iter().find(|r| r.wallet == wallet).expect("row");
    assert_eq!(row.label.as_deref(), Some("renamed"));
    assert_eq!(row.notes.as_deref(), Some("note"));
    assert_eq!(
        row.source,
        WalletSource::Import,
        "provenance survives an edit"
    );
    assert!(row.enabled, "an edit does not disable");

    // Disable keeps the row; re-enable keeps provenance.
    tracker
        .set_enabled(&write, &wallet, false)
        .await
        .expect("disable");
    let enabled = tracker.list(&read, true).await.expect("enabled list");
    assert!(
        !enabled.iter().any(|r| r.wallet == wallet),
        "disabled entries leave the enabled list"
    );
    let all = tracker.list(&read, false).await.expect("all");
    let kept = all.iter().find(|r| r.wallet == wallet).expect("retained");
    assert_eq!(kept.source, WalletSource::Import, "provenance retained");
    tracker
        .set_enabled(&write, &wallet, true)
        .await
        .expect("re-enable");
    let back = tracker.list(&read, true).await.expect("enabled again");
    assert!(back.iter().any(|r| r.wallet == wallet));
}

#[tokio::test]
async fn the_cursor_only_moves_forward_and_survives_a_disable() {
    let Some(db) = setup().await else {
        return not_run("the_cursor_only_moves_forward_and_survives_a_disable");
    };
    let org = Uuid::new_v4();
    seed_org(&db, org).await;
    let org_id = OrganizationId::from(org);
    let tracker = TenantWalletTracker::new(Arc::clone(&db));
    let write = write_scope(org_id);
    let read = TradingQueryScope::new(org_id);
    let wallet = address(3);
    tracker
        .upsert(&write, &wallet, None, WalletSource::Manual, None)
        .await
        .expect("insert");

    assert_eq!(
        tracker.cursor(&read, &wallet).await.expect("cursor"),
        None,
        "never observed is None, not slot 0"
    );
    // PostgreSQL keeps microseconds, so the cursor is built at the resolution
    // the repository stores (see `cursor_instant`). Comparing a nanosecond
    // instant against a microsecond column would assert something the
    // database cannot provide.
    let first = WalletCursor {
        signature: "sig-100".into(),
        slot: 100,
        at: cursor_instant(Utc::now()),
    };
    assert_eq!(
        tracker
            .advance_cursor(&write, &wallet, &first)
            .await
            .expect("advance"),
        CursorAdvance::Advanced
    );
    let stale = WalletCursor {
        signature: "sig-99".into(),
        slot: 99,
        at: cursor_instant(Utc::now()),
    };
    assert_eq!(
        tracker
            .advance_cursor(&write, &wallet, &stale)
            .await
            .expect("stale advance"),
        CursorAdvance::Stale,
        "an older slot must not rewind the cursor"
    );
    assert_eq!(
        tracker.cursor(&read, &wallet).await.expect("read"),
        Some(first.clone()),
        "the stored cursor is unchanged"
    );
    tracker
        .set_enabled(&write, &wallet, false)
        .await
        .expect("disable");
    assert_eq!(
        tracker.cursor(&read, &wallet).await.expect("after disable"),
        Some(first),
        "disabling retains the replay position"
    );
}

#[tokio::test]
async fn an_unknown_wallet_is_not_found_not_a_silent_create() {
    let Some(db) = setup().await else {
        return not_run("an_unknown_wallet_is_not_found_not_a_silent_create");
    };
    let org = Uuid::new_v4();
    seed_org(&db, org).await;
    let org_id = OrganizationId::from(org);
    let tracker = TenantWalletTracker::new(Arc::clone(&db));
    let write = write_scope(org_id);
    let read = TradingQueryScope::new(org_id);
    let missing = address(9);
    assert!(
        tracker.set_enabled(&write, &missing, false).await.is_err(),
        "disabling an untracked wallet must not create it"
    );
    assert!(tracker.cursor(&read, &missing).await.is_err());
    let rows = tracker.list(&read, false).await.expect("list");
    assert!(
        !rows.iter().any(|r| r.wallet == missing),
        "no row was invented"
    );
}

#[tokio::test]
async fn watch_list_rows_are_tenant_isolated_under_rls() {
    let Some(db) = setup().await else {
        return not_run("watch_list_rows_are_tenant_isolated_under_rls");
    };
    if !rls_foundation(&db).await {
        assert!(
            !require_rls(),
            "REQUIRE_RLS=1 but app.current_org_id() is missing: isolation cannot be proved"
        );
        println!("NOT_RUN: watch_list_rows_are_tenant_isolated_under_rls (no RLS foundation)");
        return;
    }
    let org_a = Uuid::new_v4();
    let org_b = Uuid::new_v4();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let probe = rls_probe_role(db.pool()).await;
    let role_clause = match &probe {
        Some(role) => format!("SET LOCAL ROLE {role}; "),
        None => String::new(),
    };
    let wallet_a = address(4);
    let wallet_b = address(5);

    // Write each tenant's row under its OWN context, exactly as the handler
    // does for an authenticated request.
    for (org, wallet) in [(org_a, &wallet_a), (org_b, &wallet_b)] {
        let mut tx = db.pool().begin().await.expect("begin");
        sqlx::raw_sql(&format!(
            "{role_clause}SELECT set_config('app.org_id', '{org}', true)"
        ))
        .execute(&mut *tx)
        .await
        .expect("set tenant context");
        sqlx::query(
            "INSERT INTO public.wallet_tracker (organization_id, wallet, label, source) \
             VALUES ($1,$2,$3,'manual')",
        )
        .bind(org)
        .bind(wallet)
        .bind("harness")
        .execute(&mut *tx)
        .await
        .expect("insert as tenant");
        tx.commit().await.expect("commit");
    }

    // Tenant A sees only its own row.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '{org_a}', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("set tenant A");
    let visible: Vec<String> =
        sqlx::query("SELECT wallet FROM public.wallet_tracker ORDER BY wallet")
            .fetch_all(&mut *tx)
            .await
            .expect("read as tenant A")
            .iter()
            .map(|r| r.get::<String, _>("wallet"))
            .collect();
    assert_eq!(
        visible,
        vec![wallet_a.clone()],
        "tenant A sees only its row"
    );
    tx.commit().await.expect("commit read");

    // An unset tenant context sees nothing (fail-closed).
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("clear tenant context");
    let count: i64 = sqlx::query("SELECT count(*) AS n FROM public.wallet_tracker")
        .fetch_one(&mut *tx)
        .await
        .expect("count without tenant")
        .get("n");
    assert_eq!(count, 0, "an unset tenant context must see no rows");
    tx.commit().await.expect("commit");

    // A cross-tenant WRITE is refused by the policy's WITH CHECK.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '{org_a}', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("set tenant A");
    let forged = sqlx::query(
        "INSERT INTO public.wallet_tracker (organization_id, wallet, source) \
         VALUES ($1,$2,'manual')",
    )
    .bind(org_b)
    .bind(address(6))
    .execute(&mut *tx)
    .await;
    assert!(
        forged.is_err(),
        "tenant A must not be able to write a row for tenant B"
    );
    let _ = tx.rollback().await;
}

#[tokio::test]
async fn the_repository_scope_refuses_a_foreign_cursor_read() {
    let Some(db) = setup().await else {
        return not_run("the_repository_scope_refuses_a_foreign_cursor_read");
    };
    let org_a = Uuid::new_v4();
    let org_b = Uuid::new_v4();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let tracker = TenantWalletTracker::new(Arc::clone(&db));
    let wallet = address(7);
    tracker
        .upsert(
            &write_scope(OrganizationId::from(org_a)),
            &wallet,
            Some("a"),
            WalletSource::Manual,
            None,
        )
        .await
        .expect("seed A");
    // Reading through B's scope must not surface A's row, even though the
    // wallet address is identical and public.
    let b_rows = tracker
        .list(&TradingQueryScope::new(OrganizationId::from(org_b)), false)
        .await
        .expect("list as B");
    assert!(
        !b_rows.iter().any(|r| r.wallet == wallet),
        "a foreign scope reads no foreign row"
    );
    assert!(
        tracker
            .cursor(
                &TradingQueryScope::new(OrganizationId::from(org_b)),
                &wallet
            )
            .await
            .is_err(),
        "a foreign cursor read is not-found, not another tenant's cursor"
    );
}

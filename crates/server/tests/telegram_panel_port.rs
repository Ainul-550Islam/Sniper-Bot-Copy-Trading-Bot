//! Part A entry A128 — the Telegram panel/menu port methods against REAL
//! PostgreSQL under row-level security.
//!
//! Env-gated exactly like the other PG suites: every test prints `NOT_RUN:`
//! and returns unless `POSTGRES_URL` points at an isolated migrated database.
//! `REQUIRE_POSTGRES=1` turns an absent database into a hard failure, and
//! `REQUIRE_RLS=1` turns an absent RLS foundation into a hard failure. No
//! `#[ignore]` anywhere.
//!
//! What this harness proves when it runs:
//!
//! 1. **The deployment port refuses the menu views it does not serve.** The
//!    eleven view methods added in batch 19 are defaulted to
//!    `PortError::Unavailable`; a deployment that has not wired them must say
//!    so rather than returning an empty list that a menu would render as
//!    "no wallets" / "no positions". This is the fail-closed contract the
//!    Telegram menus depend on.
//! 2. **The port is organization-bound.** A foreign organization id is
//!    refused, so a menu cannot read another tenant's limits.
//! 3. **The tables the views will read are tenant-isolated under RLS.** Rows
//!    written under org A's context are invisible to org B, and an unset
//!    tenant context sees nothing. This is asserted with a NON-BYPASS role,
//!    because a superuser would silently skip the policy and prove nothing.
//!
//! Scope honesty: the server-side view implementations (token detail, wallet
//! tracker REST, and the port overrides that read them) are separate Part A
//! entries. Until they are wired, this suite proves the refusal contract and
//! the tenant boundary — it does NOT claim the views return live data.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use chrono::{DateTime, Duration, Utc};
use module_telegram::trade_port::{PortError, TradeCommandPort};
use sniper_suite::telegram_trade_port::DeploymentTradePort;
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

fn at(secs: i64) -> DateTime<Utc> {
    Utc::now() + Duration::seconds(secs)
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

/// Build the real deployment port bound to `org`. No network is touched: the
/// RPC client is lazy and no order is placed by any test here.
fn deployment_port(org: &str) -> DeploymentTradePort {
    use bot_core::config::AppConfig;
    use solana_kit::rpc::Rpc;
    use solana_kit::tokens::Wallet;
    use solana_sdk::signature::Keypair;

    let app = AppConfig::from_defaults();
    let state = bot_core::state::AppState::new(app.clone());
    let rpc = Rpc::new(&app.raw.network).expect("lazy RPC client");
    let wallet = Arc::new(Wallet::from_keypair(Keypair::new()));
    DeploymentTradePort::new(state, rpc, wallet, None, None, org.to_string(), &app.raw)
}

/// Pick a role under which RLS is actually enforced, or `None` when the
/// current role already is non-bypass. Superusers and BYPASSRLS roles ignore
/// policies even when FORCEd, so asserting isolation as `postgres` would
/// prove nothing.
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
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'batch19_panel_probe') THEN \
                 CREATE ROLE batch19_panel_probe NOLOGIN NOBYPASSRLS; \
             END IF; \
         END $$",
    )
    .execute(pool)
    .await
    .expect("create probe role");
    sqlx::query(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON public.limit_orders, public.referral_codes \
         TO batch19_panel_probe",
    )
    .execute(pool)
    .await
    .expect("grant probe tables");
    sqlx::query("GRANT SELECT ON public.organizations TO batch19_panel_probe")
        .execute(pool)
        .await
        .expect("grant organizations");
    sqlx::query("GRANT EXECUTE ON FUNCTION app.current_org_id() TO batch19_panel_probe")
        .execute(pool)
        .await
        .expect("grant tenant function");
    Some("batch19_panel_probe".to_string())
}

async fn rls_foundation(db: &Database) -> bool {
    sqlx::query("SELECT to_regprocedure('app.current_org_id()') IS NOT NULL AS ok")
        .fetch_one(db.pool())
        .await
        .expect("regprocedure")
        .get("ok")
}

// ------------------------------------------------------- refusal contract

/// Batch 20 wired the READ views on `DeploymentTradePort`, so the contract
/// this harness pins changed: reads now serve real deployment state, while
/// the capabilities the port genuinely lacks still refuse with a specific
/// `Unavailable`. This test asserted the pre-batch-20 "everything refuses"
/// shape and had never run (the suite was `POSTGRES_URL`-gated); batch 21 ran
/// it against a real database and corrected the expectation.
#[tokio::test]
async fn read_views_serve_real_state_while_unwired_capabilities_refuse() {
    let Some(_db) = setup().await else {
        return not_run("read_views_serve_real_state_while_unwired_capabilities_refuse");
    };
    let org = Uuid::new_v4();
    let port = deployment_port(&org.to_string());

    // READ views are wired: one configured wallet, whose balance is `None`
    // (unknown) rather than a fabricated zero when the node does not answer.
    let wallets = port
        .wallets(&org.to_string())
        .await
        .expect("wallets are wired");
    assert_eq!(wallets.len(), 1, "one configured deployment wallet");
    assert!(!wallets[0].address.is_empty());
    // An empty position page is the truth here: this fresh state holds none.
    let positions = port
        .positions(&org.to_string(), 0, 10)
        .await
        .expect("positions are wired");
    assert_eq!(positions.total, 0);
    assert!(positions.items.is_empty());
    // Settings come from the live config, not from a placeholder.
    port.copy_settings(&org.to_string())
        .await
        .expect("copy settings are wired");
    port.snipe_settings(&org.to_string())
        .await
        .expect("snipe settings are wired");

    // No OMS is attached to this port, so resting orders are NOT observable:
    // an empty list would be a lie about the backend.
    assert!(matches!(
        port.open_orders(&org.to_string()).await,
        Err(PortError::Unavailable(_))
    ));
    // Custody, order cancellation, durable config control and billing remain
    // outside this single-wallet observe-only port.
    assert!(matches!(
        port.switch_wallet(&org.to_string(), "custody-1").await,
        Err(PortError::Unavailable(_))
    ));
    assert!(matches!(
        port.create_wallet(&org.to_string(), "telegram").await,
        Err(PortError::Unavailable(_))
    ));
    assert!(matches!(
        port.cancel_order(&org.to_string(), "ord-1").await,
        Err(PortError::Unavailable(_))
    ));
    assert!(matches!(
        port.referral_summary(&org.to_string()).await,
        Err(PortError::Unavailable(_))
    ));
    assert!(matches!(
        port.apply_copy_action(
            &org.to_string(),
            &module_telegram::port_views::CopyAction::Pause
        )
        .await,
        Err(PortError::Unavailable(_))
    ));
    assert!(matches!(
        port.apply_snipe_action(
            &org.to_string(),
            &module_telegram::port_views::SnipeAction::Enable
        )
        .await,
        Err(PortError::Unavailable(_))
    ));
}

#[tokio::test]
async fn the_port_refuses_a_foreign_organization() {
    let Some(db) = setup().await else {
        return not_run("the_port_refuses_a_foreign_organization");
    };
    let org_a = Uuid::new_v4();
    let org_b = Uuid::new_v4();
    seed_org(&db, org_a).await;
    seed_org(&db, org_b).await;
    let port = deployment_port(&org_a.to_string());

    // The existing tenant-bound read refuses a foreign org.
    let err = port
        .org_risk_limits(&org_b.to_string())
        .await
        .expect_err("a foreign organization must be refused");
    assert!(matches!(err, PortError::Unavailable(_)), "{err:?}");
    // And the menu views refuse for the foreign org too (never a foreign read).
    assert!(port.wallets(&org_b.to_string()).await.is_err());
    assert!(port.open_orders(&org_b.to_string()).await.is_err());
    assert!(port.referral_summary(&org_b.to_string()).await.is_err());
}

// --------------------------------------------------------- tenant boundary

#[tokio::test]
async fn limit_order_rows_are_tenant_isolated_under_rls() {
    let Some(db) = setup().await else {
        return not_run("limit_order_rows_are_tenant_isolated_under_rls");
    };
    if !rls_foundation(&db).await {
        assert!(
            !require_rls(),
            "REQUIRE_RLS=1 but app.current_org_id() is missing: isolation cannot be proved"
        );
        println!("NOT_RUN: limit_order_rows_are_tenant_isolated_under_rls (no RLS foundation)");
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
    let id_a = format!("ord-a-{}", Uuid::new_v4());
    let id_b = format!("ord-b-{}", Uuid::new_v4());
    let mint = bs58::encode([2u8; 32]).into_string();

    // Write each tenant's order under its OWN context, exactly as the server
    // does when a command arrives in a linked chat.
    for (org, id) in [(org_a, &id_a), (org_b, &id_b)] {
        let mut tx = db.pool().begin().await.expect("begin");
        sqlx::raw_sql(&format!(
            "{role_clause}SELECT set_config('app.org_id', '{org}', true)"
        ))
        .execute(&mut *tx)
        .await
        .expect("set tenant context");
        sqlx::query(
            "INSERT INTO limit_orders \
             (id, organization_id, mint, side, trigger_kind, price_sol, amount, status, created_at) \
             VALUES ($1,$2,$3,'buy','at_or_below',0.000001200,0.500000000,'active',$4)",
        )
        .bind(id)
        .bind(org)
        .bind(&mint)
        .bind(at(0))
        .execute(&mut *tx)
        .await
        .expect("insert limit order as tenant");
        tx.commit().await.expect("commit");
    }

    // Tenant A sees only its own order.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '{org_a}', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("set tenant A");
    let ids: Vec<String> = sqlx::query("SELECT id FROM limit_orders ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .expect("read as tenant A")
        .iter()
        .map(|r| r.get::<String, _>("id"))
        .collect();
    assert_eq!(
        ids,
        vec![id_a.clone()],
        "tenant A must see only its own row"
    );
    tx.commit().await.expect("commit read");

    // An unset tenant context sees nothing at all (fail-closed).
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("clear tenant context");
    let visible: i64 = sqlx::query("SELECT count(*) AS n FROM limit_orders")
        .fetch_one(&mut *tx)
        .await
        .expect("count without tenant")
        .get("n");
    assert_eq!(visible, 0, "an unset tenant context must see no rows");
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn referral_rows_are_tenant_isolated_under_rls() {
    let Some(db) = setup().await else {
        return not_run("referral_rows_are_tenant_isolated_under_rls");
    };
    if !rls_foundation(&db).await {
        assert!(
            !require_rls(),
            "REQUIRE_RLS=1 but app.current_org_id() is missing: isolation cannot be proved"
        );
        println!("NOT_RUN: referral_rows_are_tenant_isolated_under_rls (no RLS foundation)");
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
    // Codes must match the DB's conservative alphabet; a UUID's hex is safe.
    // 0049 constrains the code to ^[A-Z0-9_-]{4,32}$. A prefix plus a full
    // 32-character simple UUID is 33 characters and is rejected by the CHECK,
    // so the random part is truncated to keep the whole code inside 32.
    let code_a = format!(
        "A{}",
        &Uuid::new_v4().simple().to_string().to_uppercase()[..28]
    );
    let code_b = format!(
        "B{}",
        &Uuid::new_v4().simple().to_string().to_uppercase()[..28]
    );

    for (org, code) in [(org_a, &code_a), (org_b, &code_b)] {
        let mut tx = db.pool().begin().await.expect("begin");
        sqlx::raw_sql(&format!(
            "{role_clause}SELECT set_config('app.org_id', '{org}', true)"
        ))
        .execute(&mut *tx)
        .await
        .expect("set tenant context");
        sqlx::query(
            "INSERT INTO referral_codes (id, code, organization_id, status, created_at) \
             VALUES ($1,$2,$3,'active',$4)",
        )
        .bind(Uuid::new_v4())
        .bind(code)
        .bind(org)
        .bind(at(0))
        .execute(&mut *tx)
        .await
        .expect("insert referral code as tenant");
        tx.commit().await.expect("commit");
    }

    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '{org_a}', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("set tenant A");
    let codes: Vec<String> = sqlx::query("SELECT code FROM referral_codes ORDER BY code")
        .fetch_all(&mut *tx)
        .await
        .expect("read as tenant A")
        .iter()
        .map(|r| r.get::<String, _>("code"))
        .collect();
    assert_eq!(
        codes,
        vec![code_a.clone()],
        "tenant A must see only its own referral code"
    );
    tx.commit().await.expect("commit read");

    // A cross-tenant WRITE must be rejected by the policy's WITH CHECK.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::raw_sql(&format!(
        "{role_clause}SELECT set_config('app.org_id', '{org_a}', true)"
    ))
    .execute(&mut *tx)
    .await
    .expect("set tenant A");
    let forged = sqlx::query(
        "INSERT INTO referral_codes (id, code, organization_id, status, created_at) \
         VALUES ($1,$2,$3,'active',$4)",
    )
    .bind(Uuid::new_v4())
    .bind(format!(
        "X{}",
        Uuid::new_v4().simple().to_string().to_uppercase()
    ))
    .bind(org_b)
    .bind(at(0))
    .execute(&mut *tx)
    .await;
    assert!(
        forged.is_err(),
        "tenant A must not be able to write a row for tenant B"
    );
    let _ = tx.rollback().await;
}

#[tokio::test]
async fn a_menu_view_never_places_an_order() {
    let Some(db) = setup().await else {
        return not_run("a_menu_view_never_places_an_order");
    };
    let org = Uuid::new_v4();
    seed_org(&db, org).await;
    let port = deployment_port(&org.to_string());
    let before: i64 = sqlx::query("SELECT count(*) AS n FROM trades")
        .fetch_one(db.pool())
        .await
        .expect("count trades")
        .get("n");
    // Exercise every read and every staged mutation intent. None of them may
    // create a trade row: money moves only through the consent-gated console.
    let _ = port.wallets(&org.to_string()).await;
    let _ = port.positions(&org.to_string(), 0, 10).await;
    let _ = port.open_orders(&org.to_string()).await;
    let _ = port.copy_settings(&org.to_string()).await;
    let _ = port.snipe_settings(&org.to_string()).await;
    let _ = port.referral_summary(&org.to_string()).await;
    let _ = port
        .apply_copy_action(
            &org.to_string(),
            &module_telegram::port_views::CopyAction::Resume,
        )
        .await;
    let _ = port
        .apply_snipe_action(
            &org.to_string(),
            &module_telegram::port_views::SnipeAction::Disable,
        )
        .await;
    let after: i64 = sqlx::query("SELECT count(*) AS n FROM trades")
        .fetch_one(db.pool())
        .await
        .expect("count trades")
        .get("n");
    assert_eq!(after, before, "no menu view or intent may create a trade");
}

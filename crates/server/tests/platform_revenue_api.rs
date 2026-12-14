//! A124 — the operator-only realized-revenue read and its bounded CSV export.
//!
//! # What this surface must never do
//!
//! `/api/saas/platform-revenue[/export]` answers "what did this tenant actually
//! pay us, proven by a confirmed fill or a realized settlement?". Three
//! failures would be serious:
//!
//! * a TENANT reading the operator's book (or another tenant's economics);
//! * a machine API key acquiring platform scope because its role says
//!   `PlatformAdmin` — cross-tenant power requires a human platform admin;
//! * an unbounded export, or a CSV cell that executes as a spreadsheet
//!   formula when an operator opens it.
//!
//! # Split of proof
//!
//! The AUTHORIZATION and EXPORT-POLICY tests are fully hermetic: they run
//! without a database, because every one of those refusals happens before the
//! handler touches storage. The DATA tests (totals, integer micros as strings,
//! per-tenant isolation, CSV escaping) need real rows and are gated on
//! `POSTGRES_URL`; without it they print `NOT_RUN` and return. A skipped test
//! is never reported as a pass.
//!
//! Run with `--test-threads=1`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use bot_core::audit::AuditTrail;
use bot_core::auth::RateLimiter;
use bot_core::billing::platform_fee::FeeSurface;
use bot_core::config::{AppConfig, DatabaseConfig};
use bot_core::db::Database;
use bot_core::membership::{Membership, MembershipRole};
use bot_core::models::ExecutionMode;
use bot_core::obs::health::HealthRegistry;
use bot_core::session::token::hash_password_with;
use bot_core::state::AppState;
use bot_core::tenant::{Organization, OrganizationId, User, UserId, UserStatus};
use bot_core::trading_repository::platform_revenue::{
    RealizedRevenue, RevenueEvidence, TenantRevenueLedger,
};
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use chrono::{TimeZone, Utc};

use sniper_suite::api::{router, ApiState};
use sniper_suite::saas::api_keys::build_api_key;
use sniper_suite::saas::SaasStore;

const PASSWORD: &str = "correct-horse-battery-staple";

async fn setup() -> Option<Arc<Database>> {
    let url = std::env::var("POSTGRES_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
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

fn state_with(saas: Arc<SaasStore>, db: Option<Arc<Database>>, csv_max_rows: u64) -> ApiState {
    let mut config = AppConfig::from_defaults();
    config.raw.platform_revenue.csv_max_rows = csv_max_rows;
    let shared = AppState::new(config);
    ApiState {
        audit: AuditTrail::new(None, shared.events.clone()),
        shared,
        api_key: None,
        auth: None,
        limiter: RateLimiter::new(0),
        sensitive_limiter: RateLimiter::new(0),
        trusted_proxies: Default::default(),
        db,
        journal: None,
        chain_probe: None,
        serve_dashboard: false,
        health: Arc::new(HealthRegistry::new()),
        metrics_enabled: false,
        saas,
        trading: None,
        module_registry: Arc::new(
            sniper_suite::module_runtime::module_registry::TenantModuleRegistry::new(),
        ),
    }
}

/// A human user with a REAL password hash, optionally a platform admin.
fn user(email: &str, platform_admin: bool) -> User {
    let now = Utc::now();
    User {
        id: UserId::new(),
        email: email.into(),
        email_verified: true,
        display_name: "Revenue Test".into(),
        // The encoded hash carries its own iteration count, so the login
        // endpoint verifies it through the REAL path. A test fixture uses a
        // low count to keep the suite fast; production hashes are 600k.
        password_hash: hash_password_with(PASSWORD, b"revenue-test-16b", 1_000),
        status: UserStatus::Active,
        platform_admin,
        created_at: now,
        updated_at: now,
        last_login_at: None,
    }
}

/// One organization plus an active membership for `member`.
async fn organization(saas: &SaasStore, member: &User, role: MembershipRole) -> Organization {
    let now = Utc::now();
    let org = Organization::new(
        OrganizationId::new(),
        format!("revenue-{}", uuid::Uuid::new_v4().simple()),
        "Revenue test tenant",
        Some(member.id),
        now,
    );
    saas.create_organization(&org).await.expect("organization");
    saas.create_membership(&Membership::new(org.id, member.id, role, None, now))
        .await
        .expect("membership");
    org
}

async fn call(
    state: ApiState,
    path: &str,
    bearer: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let app = router(state);
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("served");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .expect("body");
    (status, headers, bytes.to_vec())
}

async fn json_call(state: ApiState, path: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    let (status, _, bytes) = call(state, path, bearer).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

/// Log in through the REAL endpoint and return the session token.
async fn login(saas: Arc<SaasStore>, email: &str, slug: Option<&str>) -> String {
    let mut body = serde_json::json!({ "email": email, "password": PASSWORD });
    if let Some(slug) = slug {
        body["organization"] = Value::String(slug.to_string());
    }
    let request = Request::builder()
        .method("POST")
        .uri("/api/saas/sessions")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = router(state_with(saas, None, 1_000))
        .oneshot(request)
        .await
        .expect("login served");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("login body");
    let value: Value = serde_json::from_slice(&bytes).expect("login JSON");
    assert_eq!(status, StatusCode::OK, "login failed: {value}");
    value["token"].as_str().expect("session token").to_string()
}

/// Mirror an in-memory identity organization into the trading database.
///
/// The identity plane in this harness is hermetic (`new_in_memory_identity`),
/// but `platform_revenue_ledger.organization_id` is a real foreign key. The
/// row must therefore exist in Postgres as well, or the ledger would refuse
/// the insert for a reason that has nothing to do with what is under test.
async fn persist_org(db: &Database, org: &Organization) {
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, status) VALUES ($1, $2, $3, 'active')
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(org.id.as_uuid())
    .bind(&org.slug)
    .bind(&org.name)
    .execute(db.pool())
    .await
    .expect("organization row");
}

fn write_scope(org: OrganizationId) -> TenantWriteScope {
    TenantWriteScope::new(org, "user:revenue-test", WriteOrigin::Http).expect("write scope")
}

fn micros() -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(1_764_000_000, 123_456_000).unwrap()
}

fn revenue(org: OrganizationId, intent: &str, fee: i64) -> RealizedRevenue {
    RealizedRevenue {
        organization_id: org,
        intent_id: intent.into(),
        surface: FeeSurface::Copy,
        mode: ExecutionMode::Live,
        evidence: RevenueEvidence::ConfirmedFill,
        reference_id: format!("sig-{intent}"),
        asset: "SOL".into(),
        fee_micros: fee,
        notional_micros: 1_000_000,
        fee_bps: 100,
        wallet: Some("TenantWallet1111111111111111111111111111111".into()),
        trade_id: Some(format!("trade-{intent}")),
        position_id: Some(format!("pos-{intent}")),
        occurred_at: micros(),
    }
}

// ---------------------------------------------------------------------------
// Hermetic: authorization and export policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_tenant_session_cannot_read_the_operators_revenue_book() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let owner = user("owner@revenue.test", false);
    saas.create_user(&owner).await.expect("user");
    let org = organization(&saas, &owner, MembershipRole::OrgOwner).await;
    let token = login(saas.clone(), &owner.email, Some(&org.slug)).await;

    let path = format!(
        "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
        org.id
    );
    let (status, body) =
        json_call(state_with(saas.clone(), None, 1_000), &path, Some(&token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "operator_only", "{body}");

    // The export is the same book in another format: same refusal.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue/export?organization_id={}&mode=live",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "operator_only", "{body}");

    // An Owner of ANOTHER tenant is still a tenant: being an owner is not
    // platform scope.
    let other_owner = user("other@revenue.test", false);
    saas.create_user(&other_owner).await.expect("other user");
    let other = organization(&saas, &other_owner, MembershipRole::OrgOwner).await;
    let other_token = login(saas.clone(), &other_owner.email, Some(&other.slug)).await;
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            org.id
        ),
        Some(&other_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "operator_only", "{body}");
}

#[tokio::test]
async fn an_api_key_never_acquires_platform_scope_even_with_an_admin_role() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    // The key's CREATOR is a real platform admin, and the key's role is
    // PlatformAdmin. Neither may confer cross-tenant power on a machine.
    let admin = user("admin@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let key = build_api_key(
        org.id,
        "revenue key",
        MembershipRole::PlatformAdmin,
        vec![],
        Some(admin.id),
        None,
        Utc::now(),
    );
    saas.create_api_key(&key.key).await.expect("api key");

    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            org.id
        ),
        Some(&key.plaintext),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "operator_only", "{body}");

    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue/export?organization_id={}&mode=live",
            org.id
        ),
        Some(&key.plaintext),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "operator_only", "{body}");
}

#[tokio::test]
async fn an_unauthenticated_caller_is_refused_before_any_revenue_is_read() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin2@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let (status, _) = json_call(
        state_with(saas, None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            org.id
        ),
        None,
    )
    .await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "an anonymous caller must be refused, got {status}"
    );
}

#[tokio::test]
async fn an_operator_must_name_a_tenant_and_a_mode_explicitly() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin3@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let token = login(saas.clone(), &admin.email, Some(&org.slug)).await;

    // No organization: there is no "all tenants" aggregate.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        "/api/saas/platform-revenue?mode=live&asset=SOL",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "missing_organization", "{body}");

    // A malformed organization is refused, not silently treated as absent.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        "/api/saas/platform-revenue?organization_id=not-a-uuid&mode=live&asset=SOL",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_organization", "{body}");

    // No mode: a paper model must never be read as live money by omission.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&asset=SOL",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_mode", "{body}");

    // An unknown mode is refused.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=real&asset=SOL",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_mode", "{body}");

    // Totals need an asset: micros without a unit are meaningless.
    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_asset", "{body}");
}

#[tokio::test]
async fn a_zero_ceiling_refuses_the_export_and_a_nonpositive_limit_is_invalid() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin4@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let token = login(saas.clone(), &admin.email, Some(&org.slug)).await;
    let base = format!(
        "/api/saas/platform-revenue/export?organization_id={}&mode=live",
        org.id
    );

    // csv_max_rows = 0 means the operator disabled the export outright.
    let (status, body) = json_call(state_with(saas.clone(), None, 0), &base, Some(&token)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "export_disabled", "{body}");

    // A nonpositive limit is a bad request, never "no rows".
    for limit in [0, -1] {
        let (status, body) = json_call(
            state_with(saas.clone(), None, 100),
            &format!("{base}&limit={limit}"),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "invalid_limit", "{body}");
    }
}

// ---------------------------------------------------------------------------
// PostgreSQL: totals, isolation and CSV
// ---------------------------------------------------------------------------

#[tokio::test]
async fn operator_totals_are_integer_micros_strings_for_one_tenant_only() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_api::totals — POSTGRES_URL missing");
        return;
    };
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin5@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let other = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    persist_org(&db, &org).await;
    persist_org(&db, &other).await;
    let token = login(saas.clone(), &admin.email, Some(&org.slug)).await;

    let ledger = TenantRevenueLedger::new(db.clone());
    // Two copy rows plus one large row whose total exceeds 2^53: a JSON
    // NUMBER would be rounded by a JavaScript client, so the API must send a
    // string.
    ledger
        .post(&write_scope(org.id), &revenue(org.id, "t1", 10_000))
        .await
        .expect("post");
    ledger
        .post(&write_scope(org.id), &revenue(org.id, "t2", 20_000))
        .await
        .expect("post");
    let mut big = revenue(org.id, "t3", i64::MAX / 2);
    big.notional_micros = i64::MAX;
    big.fee_bps = 500;
    ledger
        .post(&write_scope(org.id), &big)
        .await
        .expect("post big");
    // Another tenant's revenue must not appear in this tenant's totals.
    ledger
        .post(&write_scope(other.id), &revenue(other.id, "t1", 999_999))
        .await
        .expect("post other");

    let (status, body) = json_call(
        state_with(saas.clone(), Some(db.clone()), 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["evidence"], "realized", "{body}");
    assert_eq!(body["mode"], "live");
    assert_eq!(body["organization_id"], org.id.to_string());
    let copy = body["surfaces"]
        .as_array()
        .expect("surfaces")
        .iter()
        .find(|s| s["surface"] == "copy")
        .expect("copy surface");
    assert_eq!(copy["rows"], 3);
    let expected = 30_000_i128 + i128::from(i64::MAX) / 2;
    assert_eq!(
        copy["fee_micros"].as_str().expect("micros as string"),
        expected.to_string(),
        "micros must be an exact string, not a rounded JSON number: {body}"
    );
    assert!(
        expected > 9_007_199_254_740_992_i128,
        "the fixture must exceed 2^53 to prove the string encoding matters"
    );

    // The other tenant's book is a different, smaller number.
    let (status, body) = json_call(
        state_with(saas.clone(), Some(db.clone()), 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            other.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let copy = body["surfaces"]
        .as_array()
        .expect("surfaces")
        .iter()
        .find(|s| s["surface"] == "copy")
        .expect("copy surface");
    assert_eq!(copy["rows"], 1);
    assert_eq!(copy["fee_micros"], "999999");

    // Paper is a separate mode: this tenant has none.
    let (status, body) = json_call(
        state_with(saas.clone(), Some(db.clone()), 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=paper&asset=SOL",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "paper");
    assert!(body["surfaces"].as_array().expect("surfaces").is_empty());
}

#[tokio::test]
async fn the_export_is_clamped_labelled_and_its_cells_cannot_execute() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_api::export — POSTGRES_URL missing");
        return;
    };
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin6@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let other = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    persist_org(&db, &org).await;
    persist_org(&db, &other).await;
    let token = login(saas.clone(), &admin.email, Some(&org.slug)).await;

    let ledger = TenantRevenueLedger::new(db.clone());
    for index in 0..5 {
        ledger
            .post(
                &write_scope(org.id),
                &revenue(org.id, &format!("e{index}"), 1_000),
            )
            .await
            .expect("post");
    }
    // A hostile reference id: a spreadsheet formula and an embedded quote.
    let mut hostile = revenue(org.id, "evil", 1_000);
    hostile.reference_id = "=HYPERLINK(\"http://evil.test\",\"click\")".into();
    ledger
        .post(&write_scope(org.id), &hostile)
        .await
        .expect("post hostile");
    // Another tenant's row must never be exported.
    ledger
        .post(&write_scope(other.id), &revenue(other.id, "foreign", 7_000))
        .await
        .expect("post foreign");

    let base = format!(
        "/api/saas/platform-revenue/export?organization_id={}&mode=live",
        org.id
    );

    // A requested limit above the ceiling is clamped, and the response says so.
    let (status, headers, bytes) = call(
        state_with(saas.clone(), Some(db.clone()), 3),
        &format!("{base}&limit=500"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("x-revenue-row-limit")
            .and_then(|v| v.to_str().ok()),
        Some("3"),
        "the effective limit must be reported"
    );
    assert_eq!(
        headers
            .get("x-revenue-limit-clamped")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8")
    );
    let disposition = headers
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .expect("content disposition");
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    assert!(disposition.contains(&org.id.to_string()), "{disposition}");

    let text = String::from_utf8(bytes).expect("utf8 csv");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "header plus the clamped three rows:\n{text}"
    );
    assert!(lines[0].starts_with("organization_id,intent_id,surface,mode,evidence"));
    assert!(
        lines[1..].iter().all(|l| l.contains(&org.id.to_string())),
        "another tenant's row must not be exported:\n{text}"
    );
    assert!(
        !text.contains("foreign"),
        "the foreign intent must be absent:\n{text}"
    );

    // A limit within the ceiling is not clamped.
    let (status, headers, bytes) = call(
        state_with(saas.clone(), Some(db.clone()), 3),
        &format!("{base}&limit=2"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("x-revenue-limit-clamped")
            .and_then(|v| v.to_str().ok()),
        Some("false")
    );
    assert_eq!(String::from_utf8(bytes).expect("utf8").lines().count(), 3);

    // The hostile cell is exported (it is a real fact) but defanged and quoted.
    let (status, _, bytes) = call(
        state_with(saas.clone(), Some(db.clone()), 100),
        &base,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(bytes).expect("utf8");
    assert!(
        text.contains("\"'=HYPERLINK("),
        "a leading formula must be prefixed so a spreadsheet cannot execute it:\n{text}"
    );
    assert!(
        text.contains("\"\"http://evil.test\"\""),
        "embedded quotes must be doubled, not left to break the cell:\n{text}"
    );
    // Integers stay integers: no float formatting of micros.
    assert!(
        text.contains(",1000,"),
        "micros must not be rendered as 1000.0:\n{text}"
    );
}

#[tokio::test]
async fn without_storage_the_operator_read_says_so_instead_of_inventing_zero() {
    let saas = Arc::new(SaasStore::new_in_memory_identity());
    let admin = user("admin7@revenue.test", true);
    saas.create_user(&admin).await.expect("admin");
    let org = organization(&saas, &admin, MembershipRole::OrgOwner).await;
    let token = login(saas.clone(), &admin.email, Some(&org.slug)).await;

    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue?organization_id={}&mode=live&asset=SOL",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "storage_unavailable", "{body}");

    let (status, body) = json_call(
        state_with(saas.clone(), None, 1_000),
        &format!(
            "/api/saas/platform-revenue/export?organization_id={}&mode=live",
            org.id
        ),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "storage_unavailable", "{body}");
}

//! Part A entry A130 — the leader-discovery FEED contract, its tenant
//! scoping, and the event-websocket smoke, in one harness.
//!
//! Two layers, exactly like the other integration suites:
//!
//! 1. **Hermetic (always runs).** The discovery routes refuse anonymous
//!    callers; an authenticated tenant without an attached data plane gets
//!    an honest `503 trading_data_plane_unavailable` — never an invented
//!    ranking; the guard chain's ORDER is pinned (the plane gate precedes
//!    lifecycle and entitlement, so even a suspended or non-entitled tenant
//!    sees 503 before any data question is asked); a closed organization and
//!    a foreign `x-organization` confirm are refused at authentication; and
//!    `/api/events` refuses missing/wrong keys but upgrades for the right
//!    one, with the copy-event JSON frame contract pinned alongside.
//! 2. **Durable (`POSTGRES_URL` required, else `NOT_RUN:`).** With a real
//!    plane over a migrated database: the ranked feed serves ONLY persisted
//!    eligible scorecards in deterministic order with provenance
//!    (`source: leader_stats`), the single-leader read distinguishes present
//!    from absent, bad query parameters are 400s, lifecycle and entitlement
//!    refusals fire once the plane exists, and two tenants read the same
//!    PUBLIC rows while every response stays bound to its own caller.
//!
//! `REQUIRE_POSTGRES=1` turns an absent database into a hard failure. No
//! `#[ignore]` anywhere. The refresh job that WRITES scorecards from a chain
//! observer is separate; this harness seeds rows through the repository and
//! never claims a live observer ran.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use bot_core::audit::AuditTrail;
use bot_core::auth::RateLimiter;
use bot_core::billing::entitlement::{Entitlement, EntitlementSource};
use bot_core::billing::plan::features;
use bot_core::config::{AppConfig, DatabaseConfig};
use bot_core::db::leader_stats::{LeaderStatsRepo, LeaderStatsRow};
use bot_core::db::Database;
use bot_core::events::AppEvent;
use bot_core::membership::MembershipRole;
use bot_core::models::{PositionSide, Venue, WalletTrade};
use bot_core::obs::health::HealthRegistry;
use bot_core::state::AppState;
use bot_core::tenant::{Organization, OrganizationId, OrganizationStatus};

use sniper_suite::api::{router, ApiState};
use sniper_suite::saas::api_keys::build_api_key;
use sniper_suite::saas::SaasStore;
use sniper_suite::trading_data_plane::TenantTradingDataPlane;
use sniper_suite::ws::event_to_json;

const RANKED: &str = "/api/tenant/copy/discovery";
const METHOD: &str = "leader-score-v1";

// ---------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------

fn state_with(
    saas: Arc<SaasStore>,
    db: Option<Arc<Database>>,
    trading: Option<Arc<TenantTradingDataPlane>>,
    api_key: Option<&str>,
) -> ApiState {
    let shared = AppState::new(AppConfig::from_defaults());
    ApiState {
        audit: AuditTrail::new(None, shared.events.clone()),
        shared,
        api_key: api_key.map(str::to_string),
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
        trading,
        module_registry: Arc::new(
            sniper_suite::module_runtime::module_registry::TenantModuleRegistry::new(),
        ),
    }
}

/// One in-memory tenant with a Viewer API key (BotRead) and, optionally,
/// the `module.copy` entitlement. Returns the organization id and the
/// plaintext key secret.
async fn tenant(
    saas: &SaasStore,
    status: OrganizationStatus,
    copy_entitled: bool,
) -> (OrganizationId, String) {
    let now = Utc::now();
    let mut org = Organization::new(
        OrganizationId::new(),
        format!("discovery-{}", Uuid::new_v4().simple()),
        "Discovery harness tenant",
        None,
        now,
    );
    org.status = status;
    saas.create_organization(&org).await.expect("create org");
    if copy_entitled {
        saas.upsert_entitlement(&Entitlement::new(
            org.id,
            features::MODULE_COPY,
            None,
            EntitlementSource::Override,
            now,
        ))
        .await
        .expect("copy entitlement");
    }
    let key = build_api_key(
        org.id,
        "discovery harness",
        MembershipRole::Viewer,
        vec![],
        None,
        None,
        now,
    );
    saas.create_api_key(&key.key).await.expect("create key");
    (org.id, key.plaintext)
}

/// GET with an optional bearer credential and optional extra headers.
async fn get(
    state: ApiState,
    path: &str,
    bearer: Option<&str>,
    extra: &[(&str, String)],
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        builder = builder.header(*name, value);
    }
    let response = router(state)
        .oneshot(builder.body(Body::empty()).expect("build request"))
        .await
        .expect("oneshot");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

fn pg_url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn require_postgres() -> bool {
    std::env::var("REQUIRE_POSTGRES").unwrap_or_default() == "1"
}

fn not_run(name: &str) {
    if require_postgres() {
        panic!("REQUIRE_POSTGRES=1 but POSTGRES_URL is unset — {name} cannot prove itself");
    }
    println!("NOT_RUN: {name} (POSTGRES_URL unset)");
}

async fn setup_db() -> Option<Arc<Database>> {
    let url = pg_url()?;
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Database::connect(&cfg, &url).await.expect("connect");
    db.migrate().await.expect("migrations");
    Some(Arc::new(db))
}

fn scorecard(leader: &str, score: u16, sample: u32, eligible: bool) -> LeaderStatsRow {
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
        method_version: METHOD.into(),
        computed_at: Utc::now(),
    }
}

// ---------------------------------------------------------------------
// Hermetic contract (always runs)
// ---------------------------------------------------------------------

#[tokio::test]
async fn the_discovery_feed_refuses_anonymous_callers() {
    let saas = Arc::new(SaasStore::new());
    for path in [RANKED, &format!("{RANKED}/some-leader")] {
        let (status, body) = get(state_with(saas.clone(), None, None, None), path, None, &[]).await;
        assert!(
            status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
            "{path} answered {status} to an anonymous caller"
        );
        assert!(
            body.get("items").is_none(),
            "an anonymous caller must never receive a ranking: {body}"
        );
    }
}

#[tokio::test]
async fn without_a_plane_the_feed_is_503_and_the_plane_gate_comes_first() {
    // Three tenants — entitled+active, active without the copy entitlement,
    // and suspended. With NO plane attached, every one of them must receive
    // the SAME honest 503: the plane gate (step 3) precedes lifecycle (4)
    // and entitlement (5–6), and no data question is reached at all.
    let saas = Arc::new(SaasStore::new());
    let (_, entitled) = tenant(&saas, OrganizationStatus::Active, true).await;
    let (_, plain) = tenant(&saas, OrganizationStatus::Active, false).await;
    let (_, suspended) = tenant(&saas, OrganizationStatus::Suspended, true).await;
    for (label, secret) in [
        ("entitled", &entitled),
        ("non-entitled", &plain),
        ("suspended", &suspended),
    ] {
        let (status, body) = get(
            state_with(saas.clone(), None, None, None),
            RANKED,
            Some(secret),
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{label} tenant without a plane: {body}"
        );
        assert_eq!(body["error"], "trading_data_plane_unavailable", "{body}");
        assert!(body.get("items").is_none(), "no fabricated ranking: {body}");
    }
}

#[tokio::test]
async fn closed_tenants_and_foreign_organization_confirms_are_refused() {
    let saas = Arc::new(SaasStore::new());
    // A CLOSED organization cannot even authenticate (step 1), whatever
    // the plane's state.
    let (_, closed) = tenant(&saas, OrganizationStatus::Closed, true).await;
    let (status, body) = get(
        state_with(saas.clone(), None, None, None),
        RANKED,
        Some(&closed),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "closed tenant: {body}");

    // A key may only CONFIRM its own organization. Naming another tenant in
    // `x-organization` is a cross-tenant attempt and is refused before any
    // plane or data access.
    let (org_a, key_a) = tenant(&saas, OrganizationStatus::Active, true).await;
    let (org_b, _key_b) = tenant(&saas, OrganizationStatus::Active, true).await;
    assert_ne!(org_a, org_b);
    let (status, body) = get(
        state_with(saas.clone(), None, None, None),
        RANKED,
        Some(&key_a),
        &[("x-organization", org_b.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "foreign confirm: {body}");
    assert!(body.get("items").is_none(), "{body}");

    // Confirming its OWN organization is accepted at authentication and
    // then fails closed on the missing plane — the confirm itself is legal.
    let (status, body) = get(
        state_with(saas, None, None, None),
        RANKED,
        Some(&key_a),
        &[("x-organization", org_a.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "trading_data_plane_unavailable", "{body}");
}

/// Send a raw HTTP/1.1 websocket upgrade request over a real TCP stream and
/// read the response head (up to the blank line). The smoke needs a REAL
/// hyper connection: axum's `WebSocketUpgrade` extractor requires hyper's
/// `OnUpgrade` extension, which `tower::oneshot` cannot provide.
async fn ws_handshake(
    addr: std::net::SocketAddr,
    key_query: Option<&str>,
) -> (String, tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let uri = match key_query {
        Some(key) => format!("/api/events?key={key}"),
        None => "/api/events".to_string(),
    };
    let request = format!(
        "GET {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write upgrade request");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.expect("read response head");
        if n == 0 {
            break;
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    (String::from_utf8_lossy(&head).into_owned(), stream)
}

/// Read ONE unmasked server→client text frame (the feed only sends text).
async fn read_text_frame(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut header = [0u8; 2];
    stream.read_exact(&mut header).await.expect("frame header");
    assert_eq!(header[0] & 0x0f, 0x1, "the feed sends text frames");
    assert_eq!(header[1] & 0x80, 0, "server frames are never masked");
    let len = match header[1] & 0x7f {
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).await.expect("16-bit length");
            u16::from_be_bytes(ext) as usize
        }
        127 => {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext).await.expect("64-bit length");
            u64::from_be_bytes(ext) as usize
        }
        n => n as usize,
    };
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .await
        .expect("frame payload");
    String::from_utf8(payload).expect("text frame is UTF-8")
}

#[tokio::test]
async fn the_events_websocket_refuses_bad_keys_and_upgrades_for_the_right_one() {
    // The dashboard feed is the WS smoke: with a legacy key configured the
    // stream must authenticate, a valid upgrade must produce a real 101 with
    // the RFC 6455 accept token, and the upgraded socket must deliver the
    // hello frame plus a published copy-event frame.
    let saas = Arc::new(SaasStore::new());
    let state = state_with(saas, None, None, Some("legacy-secret"));
    let shared = state.shared.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, router(state)).await.expect("serve");
    });

    // No key at all → 401, never an upgrade.
    let (head, _stream) = ws_handshake(addr, None).await;
    assert!(head.starts_with("HTTP/1.1 401"), "anonymous: {head}");

    // A wrong key → 401, never an upgrade.
    let (head, _stream) = ws_handshake(addr, Some("not-the-secret")).await;
    assert!(head.starts_with("HTTP/1.1 401"), "wrong key: {head}");

    // The right key (query param, as the dashboard sends it) → 101 with the
    // deterministic accept token for the RFC 6455 sample nonce.
    let (head, mut stream) = ws_handshake(addr, Some("legacy-secret")).await;
    assert!(head.starts_with("HTTP/1.1 101"), "valid key: {head}");
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
        "the upgrade must carry the RFC 6455 accept token: {head}"
    );

    // The upgraded socket delivers the hello snapshot frame immediately…
    let hello = read_text_frame(&mut stream).await;
    let hello_json: Value = serde_json::from_str(&hello).expect("hello is JSON");
    assert_eq!(hello_json["kind"], "hello");
    assert!(hello_json.get("summary").is_some(), "{hello}");

    // …and then a published copy-event frame, with the same contract the
    // pure serialiser test pins. Publishing AFTER the hello frame means the
    // socket's subscriber is already registered — no race.
    let now = Utc::now();
    shared.events.publish(AppEvent::WalletTrade {
        ts: now,
        trade: Box::new(WalletTrade {
            wallet: "WhaleWallet11111111111111111111111111111111111".into(),
            signature: "5".repeat(88),
            slot: 42,
            block_time: Some(now),
            side: PositionSide::Long,
            mint: "TokenMint111111111111111111111111111111111111".into(),
            symbol: None,
            token_amount: 1.0,
            sol_amount: 0.5,
            venue: Venue::PumpFun,
            fee_sol: 0.0,
            discriminator: None,
            observed_at: now,
        }),
    });
    let frame = read_text_frame(&mut stream).await;
    let frame_json: Value = serde_json::from_str(&frame).expect("event frame is JSON");
    assert_eq!(frame_json["kind"], "wallet_trade");
    assert_eq!(frame_json["trade"]["slot"], 42);
}

#[tokio::test]
async fn the_copy_event_frame_contract_is_stable() {
    // The WS feed serialises AppEvent as JSON with a `kind` discriminator.
    // A decoded whale trade (the copy module's live feed frame) must keep
    // its public wallet identity and never carry key material.
    let now = Utc::now();
    let event = Arc::new(AppEvent::WalletTrade {
        ts: now,
        trade: Box::new(WalletTrade {
            wallet: "WhaleWallet11111111111111111111111111111111111".into(),
            signature: "5".repeat(88),
            slot: 123_456_789,
            block_time: Some(now),
            side: PositionSide::Long,
            mint: "TokenMint111111111111111111111111111111111111".into(),
            symbol: Some("WHALE".into()),
            token_amount: 1_000.0,
            sol_amount: 2.5,
            venue: Venue::PumpFun,
            fee_sol: 0.000_005,
            discriminator: None,
            observed_at: now,
        }),
    });
    let frame = event_to_json(&event);
    assert_eq!(frame["kind"], "wallet_trade");
    assert_eq!(
        frame["trade"]["wallet"],
        "WhaleWallet11111111111111111111111111111111111"
    );
    assert_eq!(frame["trade"]["slot"], 123_456_789);
    let rendered = frame.to_string();
    for banned in ["secret", "private_key", "keypair", "seed_phrase"] {
        assert!(
            !rendered.contains(banned),
            "the feed frame must never carry key material ({banned})"
        );
    }
}

// ---------------------------------------------------------------------
// Durable feed contract (POSTGRES_URL required)
// ---------------------------------------------------------------------

#[tokio::test]
async fn the_ranked_feed_serves_persisted_scorecards_with_provenance() {
    let Some(db) = setup_db().await else {
        return not_run("the_ranked_feed_serves_persisted_scorecards_with_provenance");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let suffix = Uuid::new_v4().simple().to_string();
    let a = format!("feed-a-{suffix}");
    let b = format!("feed-b-{suffix}");
    let c = format!("feed-c-{suffix}");
    // Per-run method_version namespace: the ranked feed is a global TOP-N
    // query, so a fixed method_version lets accumulated eligible rows scoring
    // >= 500 push `a` (500) past LIMIT 100 and flake the assertion. A unique
    // namespace means only this run's three scorecards are ranked.
    let method = format!("{METHOD}-{suffix}");
    let mut seed = [
        scorecard(&a, 500, 10, true),
        scorecard(&b, 900, 5, true),
        scorecard(&c, 0, 1, false), // ineligible: never ranked
    ];
    for r in &mut seed {
        r.method_version = method.clone();
    }
    repo.upsert_batch(&seed).await.expect("seed scorecards");

    let saas = Arc::new(SaasStore::new());
    let (org, secret) = tenant(&saas, OrganizationStatus::Active, true).await;
    let plane = Arc::new(TenantTradingDataPlane::new(
        Arc::clone(&db),
        &bot_core::config::Config::default(),
    ));
    let state = || state_with(saas.clone(), Some(db.clone()), Some(plane.clone()), None);

    // The ranked feed: persisted rows only, deterministic order, provenance.
    let (status, body) = get(
        state(),
        &format!("{RANKED}?window=7d&method_version={method}&limit=100"),
        Some(&secret),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["organization_id"], org.to_string());
    assert_eq!(body["window"], "7d");
    assert_eq!(body["method_version"], method);
    assert_eq!(body["source"], "leader_stats");
    assert_eq!(
        body["count"],
        body["items"].as_array().map(Vec::len).unwrap_or(0)
    );
    let items = body["items"].as_array().expect("items array");
    let leaders: Vec<&str> = items
        .iter()
        .map(|r| r["leader"].as_str().unwrap_or(""))
        .collect();
    let pb = leaders.iter().position(|l| *l == b).expect("b ranked");
    let pa = leaders.iter().position(|l| *l == a).expect("a ranked");
    assert!(pb < pa, "higher score ranks first: {leaders:?}");
    assert!(
        !leaders.contains(&c.as_str()),
        "ineligible scorecards must never rank"
    );
    // Every served row is eligible and carries integer score bps.
    for row in items {
        assert_eq!(row["eligible"], true, "{row}");
        assert!(
            row["score_bps"].is_u64(),
            "score_bps stays an integer: {row}"
        );
    }

    // The single-leader read: present vs absent.
    let (status, body) = get(
        state(),
        &format!("{RANKED}/{a}?window=7d&method_version={method}"),
        Some(&secret),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scorecard"]["leader"], a);
    assert_eq!(body["scorecard"]["score_bps"], 500);
    let (status, body) = get(
        state(),
        &format!("{RANKED}/no-such-leader-{suffix}?window=7d&method_version={method}"),
        Some(&secret),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "not_found");
    assert_eq!(body["kind"], "leader_scorecard");

    // Bad query parameters are refusals, never silent defaults.
    let (status, body) = get(
        state(),
        &format!("{RANKED}?window=11d&method_version={method}"),
        Some(&secret),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "validation");
    let (status, body) = get(
        state(),
        &format!("{RANKED}?window=7d&method_version={method}&limit=0"),
        Some(&secret),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "validation");
}

#[tokio::test]
async fn lifecycle_and_entitlement_refuse_once_the_plane_exists() {
    let Some(db) = setup_db().await else {
        return not_run("lifecycle_and_entitlement_refuse_once_the_plane_exists");
    };
    let saas = Arc::new(SaasStore::new());
    let plane = Arc::new(TenantTradingDataPlane::new(
        Arc::clone(&db),
        &bot_core::config::Config::default(),
    ));
    let state = || state_with(saas.clone(), Some(db.clone()), Some(plane.clone()), None);

    // Suspended: authentication and the plane gate pass, then lifecycle
    // refuses BEFORE any data access.
    let (_, suspended) = tenant(&saas, OrganizationStatus::Suspended, true).await;
    let (status, body) = get(state(), RANKED, Some(&suspended), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "suspended: {body}");
    assert_eq!(body["error"], "tenant_lifecycle_blocked", "{body}");

    // No copy entitlement: the module family gate refuses.
    let (_, plain) = tenant(&saas, OrganizationStatus::Active, false).await;
    let (status, body) = get(state(), RANKED, Some(&plain), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-entitled: {body}");
    assert_eq!(body["error"], "module_not_entitled", "{body}");

    // An entitled, active tenant passes the whole chain (empty feed is the
    // honest "no scored leaders yet" state when nothing is seeded).
    let (_, entitled) = tenant(&saas, OrganizationStatus::Active, true).await;
    let (status, body) = get(
        state(),
        &format!("{RANKED}?window=7d&method_version={METHOD}&limit=5"),
        Some(&entitled),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "entitled: {body}");
    assert_eq!(body["source"], "leader_stats");
}

#[tokio::test]
async fn the_feed_is_public_but_every_response_is_bound_to_its_caller() {
    let Some(db) = setup_db().await else {
        return not_run("the_feed_is_public_but_every_response_is_bound_to_its_caller");
    };
    let repo = LeaderStatsRepo::new(Arc::clone(&db));
    let suffix = Uuid::new_v4().simple().to_string();
    let leader = format!("shared-{suffix}");
    repo.upsert_batch(&[scorecard(&leader, 700, 4, true)])
        .await
        .expect("seed");

    let saas = Arc::new(SaasStore::new());
    let (org_a, key_a) = tenant(&saas, OrganizationStatus::Active, true).await;
    let (org_b, key_b) = tenant(&saas, OrganizationStatus::Active, true).await;
    let plane = Arc::new(TenantTradingDataPlane::new(
        Arc::clone(&db),
        &bot_core::config::Config::default(),
    ));
    let state = || state_with(saas.clone(), Some(db.clone()), Some(plane.clone()), None);
    let query = format!("{RANKED}?window=7d&method_version={METHOD}&limit=100");

    let (status_a, body_a) = get(state(), &query, Some(&key_a), &[]).await;
    let (status_b, body_b) = get(state(), &query, Some(&key_b), &[]).await;
    assert_eq!(status_a, StatusCode::OK, "{body_a}");
    assert_eq!(status_b, StatusCode::OK, "{body_b}");

    // The scorecards are PUBLIC: both tenants see the same seeded row…
    let saw = |body: &Value| {
        body["items"]
            .as_array()
            .map(|rows| rows.iter().any(|r| r["leader"] == leader))
            .unwrap_or(false)
    };
    assert!(saw(&body_a), "A sees the public scorecard: {body_a}");
    assert!(saw(&body_b), "B sees the public scorecard: {body_b}");
    // …but each response is bound to its OWN caller, never the other's.
    assert_eq!(body_a["organization_id"], org_a.to_string());
    assert_eq!(body_b["organization_id"], org_b.to_string());
    assert_ne!(body_a["organization_id"], body_b["organization_id"]);

    // B's key confirming A's organization is refused even with a live plane.
    let (status, body) = get(
        state(),
        &query,
        Some(&key_b),
        &[("x-organization", org_a.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "foreign confirm: {body}");
    assert!(body.get("items").is_none(), "{body}");
}

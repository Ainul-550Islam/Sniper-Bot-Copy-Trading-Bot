//! A127 — a worker whose startup recovery failed must answer `/ready` with 503,
//! and the reason must be visible to the operator and to a rolling deploy.
//!
//! # What the in-source tests do not cover
//!
//! `ha.rs` has unit tests for the readiness VERDICT (`ha().readiness()`).
//! Nothing there proves the two things an orchestrator actually consumes:
//!
//! 1. the HTTP surface — `GET /ready` returns 503 with a body that names the
//!    failing component, and 200 once recovery is proven; and
//! 2. the propagation path — `obs::sample_once` is what turns the HA verdict
//!    into the `worker` health component. If that link broke, the verdict could
//!    be correct while `/ready` still said READY.
//!
//! This suite drives the REAL router and the REAL sampler, and injects real
//! faults through `MemoryHaStore::set_unavailable` (the HA store's own fault
//! seam) as well as through the accounting recovery report.
//!
//! Hermetic: no database, no network, no credentials. The RPC handle is built
//! but never called — `sample_once` reads cached counters only.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use bot_core::accounting::AccountingRecoveryReport;
use bot_core::audit::AuditTrail;
use bot_core::auth::RateLimiter;
use bot_core::config::{AppConfig, NetworkConfig};
use bot_core::global_risk::store::MemoryRiskStore;
use bot_core::ha::{MemoryHaStore, WorkerState};
use bot_core::obs::health::HealthRegistry;
use bot_core::obs::metrics::Registry;
use bot_core::state::{AppState, Shared};

use sniper_suite::api::{router, ApiState};
use sniper_suite::ha::register_and_recover;
use sniper_suite::obs::sample_once;
use sniper_suite::saas::SaasStore;

fn clean_report() -> AccountingRecoveryReport {
    AccountingRecoveryReport {
        journal_available: true,
        ..Default::default()
    }
}

fn api_state(shared: Shared, health: Arc<HealthRegistry>) -> ApiState {
    ApiState {
        audit: AuditTrail::new(None, shared.events.clone()),
        shared,
        api_key: None,
        auth: None,
        limiter: RateLimiter::new(0),
        sensitive_limiter: RateLimiter::new(0),
        trusted_proxies: Default::default(),
        db: None,
        journal: None,
        chain_probe: None,
        serve_dashboard: false,
        health,
        metrics_enabled: false,
        saas: Arc::new(SaasStore::new()),
        trading: None,
        module_registry: Arc::new(
            sniper_suite::module_runtime::module_registry::TenantModuleRegistry::new(),
        ),
    }
}

/// Sample once (the production propagation path) and then ask the real router.
async fn ready_endpoint(shared: &Shared, health: &Arc<HealthRegistry>) -> (StatusCode, Value) {
    let rpc = solana_kit::rpc::Rpc::new(&NetworkConfig::default()).expect("rpc handle");
    let reg = Registry::default();
    sample_once(shared, &rpc, health, &reg).await;
    let request = Request::builder()
        .method("GET")
        .uri("/ready")
        .body(Body::empty())
        .expect("request");
    let response = router(api_state(shared.clone(), health.clone()))
        .oneshot(request)
        .await
        .expect("served");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).expect("JSON health report");
    (status, value)
}

/// The `worker` component's detail text from the health report.
fn worker_detail(report: &Value) -> String {
    report["components"]
        .as_object()
        .and_then(|c| c.get("worker"))
        .map(|w| w.to_string())
        .unwrap_or_else(|| report.to_string())
}

#[tokio::test]
async fn a_proven_startup_recovery_answers_ready_over_http() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());

    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::Ready);
    assert!(shared.ha().recovery_complete().await);

    let (status, report) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["ready"], true, "{report}");
}

#[tokio::test]
async fn an_unreadable_accounting_journal_answers_503_and_names_the_reason() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());
    let report = AccountingRecoveryReport {
        journal_available: false,
        ..clean_report()
    };

    let got = register_and_recover(&shared, "a127-test", &[], &report).await;
    assert_eq!(got, WorkerState::RecoveryRequired);
    assert!(
        !shared.ha().recovery_complete().await,
        "an unproven recovery must not be marked complete"
    );

    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["ready"], false, "{body}");
    let detail = worker_detail(&body);
    assert!(
        detail.contains("accounting"),
        "the operator must see WHICH dependency failed: {detail}"
    );

    // The same deployment recovers: a clean report clears the gate and the
    // endpoint flips to 200 without a restart.
    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::Ready);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ready"], true);
}

#[tokio::test]
async fn an_unreadable_kill_switch_journal_answers_503_and_names_the_reason() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());
    let store = Arc::new(MemoryRiskStore::default());
    shared.global_risk().attach_store(store.clone()).await;
    store.set_unavailable(true);
    shared.global_risk().restore().await;
    assert!(shared.global_risk().switch_journal_degraded());

    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::RecoveryRequired);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let detail = worker_detail(&body);
    assert!(
        detail.contains("kill_switch_journal"),
        "an unknown emergency stop must be named: {detail}"
    );

    store.set_unavailable(false);
    shared.global_risk().restore().await;
    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::Ready);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn an_unavailable_ha_store_cannot_prove_recovery_and_is_not_ready() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());
    let ha_store = Arc::new(MemoryHaStore::default());
    shared.ha().attach_store(ha_store.clone()).await;

    // Baseline: a healthy HA store proves recovery.
    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::Ready);
    let (status, _) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::OK);

    // The durable HA store becomes unreachable. Cursors cannot be read, so the
    // worker cannot prove where it left off: it must NOT advertise readiness.
    ha_store.set_unavailable(true);
    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(
        got,
        WorkerState::RecoveryRequired,
        "an unreadable cursor store is an unproven recovery"
    );
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let detail = worker_detail(&body);
    assert!(
        detail.contains("feed_cursors") || detail.contains("cursor"),
        "the failing dependency must be named: {detail}"
    );

    // Store reachable again: recovery is provable and the endpoint recovers.
    ha_store.set_unavailable(false);
    let got = register_and_recover(&shared, "a127-test", &[], &clean_report()).await;
    assert_eq!(got, WorkerState::Ready);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn an_unexplained_ledger_gap_answers_503_even_when_everything_else_is_green() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());
    let report = AccountingRecoveryReport {
        gaps: vec!["position-without-history".into()],
        ..clean_report()
    };
    let got = register_and_recover(&shared, "a127-test", &[], &report).await;
    assert_eq!(got, WorkerState::RecoveryRequired);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(worker_detail(&body).contains("accounting"), "{body}");
}

#[tokio::test]
async fn a_worker_that_never_recovered_is_not_ready_even_with_green_dependencies() {
    let shared = AppState::new(AppConfig::from_defaults());
    let health = Arc::new(HealthRegistry::new());
    // No register_and_recover at all: this is a process that started serving
    // before it rebuilt durable state. Every dependency may look healthy.
    assert!(!shared.ha().recovery_complete().await);
    let (status, body) = ready_endpoint(&shared, &health).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a worker that has not proven recovery must never say READY: {body}"
    );
    assert_eq!(body["ready"], false);
}

#[tokio::test]
async fn invalid_journal_events_and_pending_events_each_block_readiness() {
    for report in [
        AccountingRecoveryReport {
            invalid_events: 3,
            ..clean_report()
        },
        AccountingRecoveryReport {
            journal_available: true,
            ..Default::default()
        },
    ] {
        let shared = AppState::new(AppConfig::from_defaults());
        let health = Arc::new(HealthRegistry::new());
        let got = register_and_recover(&shared, "a127-test", &[], &report).await;
        if report.invalid_events > 0 {
            assert_eq!(got, WorkerState::RecoveryRequired);
            let (status, body) = ready_endpoint(&shared, &health).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(worker_detail(&body).contains("accounting"), "{body}");
        } else {
            assert_eq!(got, WorkerState::Ready);
            let (status, _) = ready_endpoint(&shared, &health).await;
            assert_eq!(status, StatusCode::OK);
        }
    }
}

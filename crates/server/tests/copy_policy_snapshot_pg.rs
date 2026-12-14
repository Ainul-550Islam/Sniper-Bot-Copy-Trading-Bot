//! GAP (Part A A033, "freeze policy") — the DURABLE frozen-policy artifact for
//! tenant copy execution (batch 28), against REAL PostgreSQL.
//!
//! Migration 0091 adds two append-only, RLS-forced tables:
//! `copy_policy_artifacts` (content-addressed policy document) and
//! `copy_event_policy` (which policy was frozen for which leader event).
//!
//! # What is proved
//!
//! 1. END TO END: a factory-built tenant copy engine runs a REAL mirror against
//!    the offline mock node; the policy that produced it is durable, carries
//!    the sizing rule and the execution mode, and belongs to the acting
//!    organization only.
//! 2. An identical re-freeze is an idempotent replay; the SAME event under a
//!    CHANGED policy is a conflict and the original artifact survives.
//! 3. A `policy_id` that is not the digest of its document is refused before
//!    anything is written.
//! 4. One artifact is shared by many events (no kilobyte-per-trade duplication).
//! 5. A sink built for another tenant refuses the freeze, and a tenant cannot
//!    read another tenant's artifact by event id.
//! 6. Both tables are append-only for `bot_app` (UPDATE/DELETE revoked).
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. Run with
//! `--test-threads=1`. Paper mode against a scripted mock node: no broadcast,
//! no credentials, no live venue.

#[path = "../../module-copy/tests/common/mod.rs"]
mod copy_common;

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode};
use bot_core::tenant::{OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider};
use bot_core::trading_repository::copy::model::TenantLeader;
use bot_core::trading_repository::copy::{
    policy_id_for, PolicyFreeze, TenantCopyEventRepo, TenantCopyPolicy, TenantCopyPolicyStore,
    TenantCopyRead, TenantCopyWrite,
};
use bot_core::trading_repository::positions::{TenantPositionWrite, TenantTradeRepo};
use bot_core::trading_repository::query_scope::TradingQueryScope;
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use bot_core::trading_repository::RepositoryError;
use chrono::Utc;
use copy_common::{copy_config, CopyWorld};
use module_copy::event::CopyStage;
use module_copy::policy_snapshot::CopyPolicySnapshot;
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::TenantCopySink;
use serde_json::{json, Value};
use sniper_suite::module_runtime::tenant_module_factory::{RepoCopySink, TenantModuleFactory};
use sniper_suite::runtime_registry::{PgRuntimeStore, RuntimeStore, TenantRuntimeRecord};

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

fn run_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

async fn org(db: &Database, slug: &str) -> OrganizationId {
    let id = uuid::Uuid::new_v4();
    sqlx::query(
        r#"INSERT INTO organizations (id, slug, name, status)
           VALUES ($1, $2, $3, 'active')"#,
    )
    .bind(id)
    .bind(slug)
    .bind(format!("Org {slug}"))
    .execute(db.pool())
    .await
    .expect("insert organization");
    OrganizationId::from(id)
}

fn issued_on(
    organization: OrganizationId,
    address: &str,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
) -> TenantExecutionContext {
    let scope = bot_core::execution::ExecutionScope::new(
        organization,
        runtime,
        generation,
        BotModule::Copy,
        ExecutionMode::Paper,
    )
    .expect("scope");
    let mut checklist = AuthorityChecklist::new();
    let now = Utc::now();
    for name in AUTHORITY_CHECK_ORDER {
        checklist.record(name, now).expect("authority check");
    }
    let authority = checklist.finish(&scope, now).expect("authority");
    TenantExecutionContext::issue(
        organization,
        runtime,
        generation,
        BotModule::Copy,
        ExecutionMode::Paper,
        authority,
        bot_core::tenant::TenantWalletRef::new(organization, address).expect("wallet ref"),
        bot_core::tenant::TenantSignerRef::new(organization, SignerProvider::Local, "pg-key")
            .expect("signer ref"),
        ExecutionTrace::for_request(),
    )
    .expect("issued context")
}

async fn bind_signer(db: &Arc<Database>, org: OrganizationId, key_ref: &str) {
    use sniper_suite::tenant::registry::{
        PgTenantBindingRegistry, SignerBindingRow, TenantBindingRegistry,
    };
    PgTenantBindingRegistry::new(Arc::clone(db))
        .put_signer(SignerBindingRow {
            organization_id: org,
            provider: SignerProvider::Local,
            key_ref: key_ref.to_string(),
            active: true,
            created_at: Utc::now(),
        })
        .await
        .expect("seed signer binding");
}

async fn seed_leader(db: &Arc<Database>, organization: OrganizationId, address: &str) {
    let now = Utc::now();
    let rec = TenantLeader {
        organization_id: organization,
        address: address.to_string(),
        label: "pg-leader".to_string(),
        status: "active".to_string(),
        source: "config".to_string(),
        followed_at: now,
        status_since: now,
        events_seen: 0,
        mirrored: 0,
        rejected: 0,
        last_event_at: None,
        last_slot: None,
        updated_at: now,
    };
    TenantCopyWrite::new(Arc::clone(db))
        .upsert_leader(
            &TenantWriteScope::new(organization, "pg:test", WriteOrigin::Http).unwrap(),
            &rec,
        )
        .await
        .expect("seed leader");
}

#[derive(Debug, Default)]
struct TenantOracle;

#[async_trait::async_trait]
impl bot_core::risk::GlobalRiskOracle for TenantOracle {
    async fn count_open(&self, _module: BotModule) -> Option<usize> {
        None
    }

    async fn realized_today(&self) -> Option<f64> {
        None
    }

    async fn count_open_for(
        &self,
        organization: Option<OrganizationId>,
        _module: BotModule,
    ) -> Option<usize> {
        organization?;
        Some(0)
    }

    async fn realized_today_for(&self, organization: Option<OrganizationId>) -> Option<f64> {
        organization?;
        Some(0.0)
    }

    async fn realized_today_for_module(
        &self,
        organization: Option<OrganizationId>,
        _module: BotModule,
    ) -> Option<f64> {
        organization?;
        Some(0.0)
    }

    async fn has_open_symbol_for(
        &self,
        _organization: OrganizationId,
        _module: BotModule,
        _symbol: &str,
    ) -> Option<bool> {
        Some(false)
    }

    async fn open_exposure_for(
        &self,
        _organization: OrganizationId,
        _module: BotModule,
    ) -> Option<f64> {
        Some(0.0)
    }
}

fn loaded_wallet_with_address() -> (solana_kit::tokens::Wallet, String) {
    use solana_sdk::signer::Signer;
    let kp = solana_sdk::signature::Keypair::new();
    let address = kp.pubkey().to_string();
    let b58 = bs58::encode(kp.to_bytes()).into_string();
    (
        solana_kit::tokens::Wallet::load(&b58).expect("wallet"),
        address,
    )
}

fn write_for(organization: OrganizationId) -> TenantWriteScope {
    TenantWriteScope::new(organization, "pg:test", WriteOrigin::Job).unwrap()
}

fn sink_for(db: &Arc<Database>, organization: OrganizationId) -> RepoCopySink {
    RepoCopySink::new(
        TenantCopyEventRepo::new(Arc::clone(db)),
        TenantPositionWrite::new(Arc::clone(db)),
        TenantTradeRepo::new(Arc::clone(db)),
        TenantCopyPolicyStore::new(Arc::clone(db)),
        write_for(organization),
    )
}

/// A small hand-built policy row for the store-level contracts.
fn snapshot(organization: OrganizationId, event_id: &str, fixed_sol: f64) -> TenantCopyPolicy {
    let policy = json!({
        "leader_rule": {"address": "leader-x", "fixed_sol": fixed_sol},
        "copy": {"slippage_pct": 15.0},
    });
    TenantCopyPolicy {
        organization_id: organization,
        event_id: event_id.to_string(),
        policy_id: policy_id_for(&policy),
        leader: "leader-x".to_string(),
        mode: ExecutionMode::Paper,
        policy,
    }
}

#[tokio::test]
async fn a_tenant_mirror_freezes_its_policy_before_it_trades() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b28-pol-a-{run}")).await;
    let tenant_b = org(&db, &format!("b28-pol-b-{run}")).await;

    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));

    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    store
        .insert(&TenantRuntimeRecord::new_active(
            tenant_a,
            runtime,
            generation,
            "b28-copy-policy",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    let (funding, address) = loaded_wallet_with_address();
    let factory = TenantModuleFactory::new(Arc::clone(&db));
    let mut executor = factory
        .build_copy(
            world.state.clone(),
            copy_common::mock_rpc(&world.url),
            Arc::new(funding),
            None,
            issued_on(tenant_a, &address, runtime, generation),
        )
        .await
        .expect("factory copy engine");

    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = executor.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");

    // The event id is the pipeline's deterministic identity; read it from the
    // tenant's own durable outcome row rather than recomputing it.
    let events = TenantCopyRead::new(Arc::clone(&db))
        .events_for_leader(&TradingQueryScope::new(tenant_a), copy_common::LEADER, 10)
        .await
        .expect("copy events read");
    assert_eq!(events.len(), 1);
    let event_id = events[0].event_id.clone();

    let policies = TenantCopyPolicyStore::new(Arc::clone(&db));
    let frozen = policies
        .get(&TradingQueryScope::new(tenant_a), &event_id)
        .await
        .expect("policy read")
        .expect("the mirror's policy must be durable");
    let expected = CopyPolicySnapshot::capture(&cfg, copy_common::LEADER).expect("capture");
    assert_eq!(frozen.policy_id, expected.policy_id);
    assert_eq!(frozen.organization_id, tenant_a);
    assert_eq!(frozen.leader, copy_common::LEADER);
    assert_eq!(frozen.mode, ExecutionMode::Paper);
    assert_eq!(
        frozen.policy["leader_rule"]["fixed_sol"],
        json!(0.05),
        "the artifact explains the size the mirror used"
    );
    assert!(frozen.policy["risk"].is_object());
    assert_eq!(
        policies
            .events_for_policy(&TradingQueryScope::new(tenant_a), &frozen.policy_id)
            .await
            .expect("reuse count"),
        1
    );

    // Another organization sees nothing — not the binding, not the document.
    assert!(policies
        .get(&TradingQueryScope::new(tenant_b), &event_id)
        .await
        .expect("foreign read")
        .is_none());
    assert_eq!(
        policies
            .events_for_policy(&TradingQueryScope::new(tenant_b), &frozen.policy_id)
            .await
            .expect("foreign count"),
        0
    );
}

#[tokio::test]
async fn an_identical_refreeze_replays_and_a_changed_policy_conflicts() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b28-replay-{run}")).await;
    let event_id = format!("evt-{run}");
    let store = TenantCopyPolicyStore::new(Arc::clone(&db));
    let write = write_for(tenant);
    let scope = TradingQueryScope::new(tenant);

    let original = snapshot(tenant, &event_id, 0.05);
    assert_eq!(
        store.freeze(&write, &original).await.expect("first freeze"),
        PolicyFreeze::Inserted
    );
    assert_eq!(
        store.freeze(&write, &original).await.expect("replay"),
        PolicyFreeze::IdenticalReplay
    );

    // The SAME event under a CHANGED policy: a conflict, never an overwrite.
    let changed = snapshot(tenant, &event_id, 0.5);
    assert_ne!(original.policy_id, changed.policy_id);
    let error = store
        .freeze(&write, &changed)
        .await
        .expect_err("a changed policy for a frozen event must be refused");
    assert!(
        matches!(error, RepositoryError::Conflict(_)),
        "the refusal must be the conflict branch: {error}"
    );

    let still = store
        .get(&scope, &event_id)
        .await
        .expect("read")
        .expect("the original artifact must survive");
    assert_eq!(still.policy_id, original.policy_id);
    assert_eq!(still.policy["leader_rule"]["fixed_sol"], json!(0.05));
    assert_eq!(
        store
            .events_for_policy(&scope, &original.policy_id)
            .await
            .expect("count"),
        1,
        "a refused re-freeze must not add a binding"
    );
}

#[tokio::test]
async fn a_policy_id_that_is_not_the_documents_digest_is_refused() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b28-digest-{run}")).await;
    let store = TenantCopyPolicyStore::new(Arc::clone(&db));
    let write = write_for(tenant);
    let event_id = format!("evt-{run}");

    let mut tampered = snapshot(tenant, &event_id, 0.05);
    tampered.policy_id = format!("cpol_{}", "0".repeat(64));
    let error = store
        .freeze(&write, &tampered)
        .await
        .expect_err("a borrowed address must be refused");
    assert!(
        matches!(error, RepositoryError::Validation(_)),
        "the id must be verified before SQL: {error}"
    );
    assert!(store
        .get(&TradingQueryScope::new(tenant), &event_id)
        .await
        .expect("read")
        .is_none());

    // A malformed address is refused by the same guard.
    let mut malformed = snapshot(tenant, &event_id, 0.05);
    malformed.policy_id = "not-an-address".to_string();
    assert!(store.freeze(&write, &malformed).await.is_err());
}

#[tokio::test]
async fn one_artifact_is_shared_by_many_events() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b28-share-{run}")).await;
    let store = TenantCopyPolicyStore::new(Arc::clone(&db));
    let write = write_for(tenant);
    let scope = TradingQueryScope::new(tenant);

    let mut policy_id = String::new();
    for i in 0..3 {
        let row = snapshot(tenant, &format!("evt-{run}-{i}"), 0.05);
        policy_id = row.policy_id.clone();
        let outcome = store.freeze(&write, &row).await.expect("freeze");
        assert_eq!(outcome, PolicyFreeze::Inserted);
    }
    assert_eq!(
        store
            .events_for_policy(&scope, &policy_id)
            .await
            .expect("count"),
        3
    );
    let documents: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.copy_policy_artifacts WHERE organization_id = $1",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.pool())
    .await
    .expect("artifact count");
    assert_eq!(
        documents, 1,
        "an unchanged policy is stored once, not once per leader trade"
    );
}

#[tokio::test]
async fn a_foreign_sink_cannot_freeze_and_the_tables_are_append_only() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b28-scope-a-{run}")).await;
    let tenant_b = org(&db, &format!("b28-scope-b-{run}")).await;
    let (_, address) = loaded_wallet_with_address();
    let foreign = CopyTenantContext::adapt(issued_on(
        tenant_a,
        &address,
        RuntimeId::new(),
        RuntimeGeneration::first(),
    ))
    .expect("copy context");
    let snapshot_a = CopyPolicySnapshot::from_rule(&copy_config(), &copy_config().copy.wallets[0]);

    let error = sink_for(&db, tenant_b)
        .record_policy(&foreign, &format!("evt-{run}"), &snapshot_a)
        .await
        .expect_err("a sink must refuse another tenant's context");
    assert!(
        error.to_string().contains("organization mismatch"),
        "the scope check fires before any write: {error}"
    );

    // Append-only for the application role: the artifact is evidence, so the
    // privileges themselves are part of the contract.
    for table in ["copy_policy_artifacts", "copy_event_policy"] {
        for privilege in ["UPDATE", "DELETE"] {
            let allowed: bool = sqlx::query_scalar("SELECT has_table_privilege('bot_app', $1, $2)")
                .bind(format!("public.{table}"))
                .bind(privilege)
                .fetch_one(db.pool())
                .await
                .expect("privilege probe");
            assert!(!allowed, "bot_app must not be able to {privilege} {table}");
        }
        let rls: bool = sqlx::query_scalar(
            "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid = $1::regclass",
        )
        .bind(format!("public.{table}"))
        .fetch_one(db.pool())
        .await
        .expect("rls probe");
        assert!(rls, "{table} must have RLS enabled AND forced");
    }

    // A document written by A is invisible to B even by direct policy id.
    let store = TenantCopyPolicyStore::new(Arc::clone(&db));
    let row = snapshot(tenant_a, &format!("evt-{run}-a"), 0.05);
    store
        .freeze(&write_for(tenant_a), &row)
        .await
        .expect("freeze");
    let value: Value = store
        .get(&TradingQueryScope::new(tenant_b), &row.event_id)
        .await
        .expect("foreign read")
        .map(|p| p.policy)
        .unwrap_or(Value::Null);
    assert_eq!(value, Value::Null);
}

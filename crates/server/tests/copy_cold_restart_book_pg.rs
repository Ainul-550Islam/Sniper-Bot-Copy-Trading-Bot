//! GAP (copy cold-restart residual, batch 31) — after a REAL process restart the
//! tenant copy executor's operational book is rebuilt from the tenant's own
//! durable positions, so it can still manage what it holds.
//!
//! Batch 29 re-seeds the mirror signature from `state.position(id)`; batch 30
//! made the link journal durable. Both still assumed the operational book held
//! the position. `AppState` is in-process memory: after a real restart it is
//! empty, so the signature re-seed claimed nothing AND the engine's exit path
//! (`state.find_open(Copy, mint)`) refused the leader's sell with
//! `NoPositionToExit` — the tenant kept holding a mirrored token it could no
//! longer exit, while its own durable `positions` row said the position was open.
//!
//! # What is proved (the "restart" is a FRESH empty state, not a shared one)
//!
//! 1. a factory engine restores this tenant's own open COPY position into a
//!    fresh operational book (identity, figures and mirror signature intact);
//! 2. END TO END: after that cold restart the leader's SELL is mirrored and the
//!    exit fill is booked into the acting tenant's `trades` against the restored
//!    position id;
//! 3. a DIFFERENT tenant's cold restart restores nothing and exits nothing;
//! 4. a position the process already holds is NEVER clobbered by its durable
//!    projection (a live record is fresher).
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. Paper mode
//! against a scripted mock node: no broadcast, no credentials, no live venue.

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
use bot_core::trading_repository::copy::TenantCopyWrite;
use bot_core::trading_repository::pagination::TenantPageRequest;
use bot_core::trading_repository::positions::{model::TenantTrade, TenantTradeRepo};
use bot_core::trading_repository::query_scope::TradingQueryScope;
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use chrono::Utc;
use copy_common::{copy_config, CopyWorld};
use module_copy::event::CopyStage;
use sniper_suite::module_runtime::tenant_module_factory::TenantModuleFactory;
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

async fn rows(db: &Arc<Database>, organization: OrganizationId) -> Vec<TenantTrade> {
    TenantTradeRepo::new(Arc::clone(db))
        .list_page(
            &TradingQueryScope::new(organization),
            &TenantPageRequest::new(organization, Some(50), None).unwrap(),
        )
        .await
        .expect("tenant trade history read")
        .items
}

/// The acting tenant's durable link journal, read straight from PostgreSQL.
async fn link_rows(
    db: &Arc<Database>,
    organization: OrganizationId,
) -> Vec<bot_core::trading_repository::copy::model::TenantCopyLink> {
    bot_core::trading_repository::copy::TenantCopyRead::new(Arc::clone(db))
        .open_links(&TradingQueryScope::new(organization))
        .await
        .expect("tenant link journal read")
}

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Poll until the tenant's trade history reaches `want` rows (the projection
/// is a spawned task doing real PG writes), or return what exists after a
/// bounded wait.
async fn wait_for_rows(
    db: &Arc<Database>,
    organization: OrganizationId,
    want: usize,
) -> Vec<TenantTrade> {
    for _ in 0..200 {
        let rows = rows(db, organization).await;
        if rows.len() >= want {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    rows(db, organization).await
}

/// Build a factory engine over an EXPLICIT state (the cold-restart book).
async fn build_on(
    db: &Arc<Database>,
    state: bot_core::state::Shared,
    world: &CopyWorld,
    organization: OrganizationId,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
) -> module_copy::tenant_executor::TenantCopyExecutor {
    let (funding, address) = loaded_wallet_with_address();
    TenantModuleFactory::new(Arc::clone(db))
        .build_copy(
            state,
            copy_common::mock_rpc(&world.url),
            Arc::new(funding),
            None,
            issued_on(organization, &address, runtime, generation),
        )
        .await
        .expect("factory copy engine")
}

/// A COLD operational book: a fresh `AppState` over the same mock node/config,
/// holding no positions and no trades — what a real process restart starts with.
async fn cold_state() -> bot_core::state::Shared {
    let state = copy_common::state_with(copy_config());
    state.set_balances(Some(10.0), Some(1_000.0)).await;
    state.attach_risk_oracle(Arc::new(TenantOracle));
    state
}

/// The acting tenant's durable open positions, read straight from PostgreSQL.
async fn position_rows(
    db: &Arc<Database>,
    organization: OrganizationId,
) -> Vec<bot_core::trading_repository::positions::model::TenantPosition> {
    bot_core::trading_repository::positions::TenantPositionRead::new(Arc::clone(db))
        .list_open(&TradingQueryScope::new(organization))
        .await
        .expect("tenant position read")
}

/// Poll until the tenant's durable position row exists (the projection is a
/// spawned task doing real PG writes).
async fn wait_for_position(
    db: &Arc<Database>,
    organization: OrganizationId,
    id: &str,
) -> Vec<bot_core::trading_repository::positions::model::TenantPosition> {
    for _ in 0..200 {
        let rows = position_rows(db, organization).await;
        if rows.iter().any(|r| r.id == id) {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    position_rows(db, organization).await
}

/// Mirror one leader BUY on a live engine and return (position id, mirror sig).
async fn mirror_entry(
    engine: &mut module_copy::tenant_executor::TenantCopyExecutor,
    world: &CopyWorld,
) -> (String, String) {
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = engine.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    (
        outcome.position_id.clone().expect("entry position id"),
        outcome.signature.clone().expect("mirror signature"),
    )
}

/// Register a live runtime + signer + leader for one tenant.
async fn admit(
    db: &Arc<Database>,
    store: &Arc<dyn RuntimeStore>,
    organization: OrganizationId,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
    label: &str,
) {
    store
        .insert(&TenantRuntimeRecord::new_active(
            organization,
            runtime,
            generation,
            label,
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(db, organization, "pg-key").await;
    seed_leader(db, organization, copy_common::LEADER).await;
}

#[tokio::test]
async fn a_cold_restart_restores_the_tenants_own_copy_position() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b31-cold-a-{run}")).await;
    let tenant_b = org(&db, &format!("b31-cold-b-{run}")).await;

    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant_a, runtime, generation, "b31-cold").await;

    let mut a = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant_a,
        runtime,
        generation,
    )
    .await;
    let (position_id, entry_signature) = mirror_entry(&mut a, &world).await;
    wait_for_position(&db, tenant_a, &position_id).await;
    settle().await;
    drop(a);

    // The cold restart: a FRESH empty operational book, same durable tenant rows.
    let cold = cold_state().await;
    assert!(
        cold.position(&position_id).await.is_none(),
        "a cold book starts empty"
    );
    let _b = build_on(&db, cold.clone(), &world, tenant_a, runtime, generation).await;

    let restored = cold
        .position(&position_id)
        .await
        .expect("the cold restart must restore this tenant's own open copy position");
    assert_eq!(restored.source, bot_core::models::TradeSource::Copy);
    assert_eq!(restored.status, bot_core::models::PositionStatus::Open);
    assert_eq!(
        restored.entry_signature.as_deref(),
        Some(entry_signature.as_str()),
        "the mirror signature the batch-29 re-seed needs is restored"
    );
    assert!(restored.qty > 0.0 && restored.cost_basis > 0.0);
    assert_eq!(restored.copied_wallet.as_deref(), Some(copy_common::LEADER));

    // Another organization's cold restart restores nothing of A's book.
    let runtime_b = RuntimeId::new();
    admit(&db, &store, tenant_b, runtime_b, generation, "b31-cold-b").await;
    let cold_b = cold_state().await;
    let _c = build_on(&db, cold_b.clone(), &world, tenant_b, runtime_b, generation).await;
    assert!(
        cold_b.position(&position_id).await.is_none(),
        "a different tenant must never restore A's position"
    );
    assert!(
        position_rows(&db, tenant_b).await.is_empty(),
        "a different tenant's durable book stays empty"
    );
}

#[tokio::test]
async fn a_cold_restart_mirrors_the_leaders_exit_into_tenant_history() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b31-exit-{run}")).await;

    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b31-exit").await;

    let mut a = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, _) = mirror_entry(&mut a, &world).await;
    wait_for_position(&db, tenant, &position_id).await;
    let entry_rows = wait_for_rows(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry fill is booked: {entry_rows:?}"
    );
    drop(a);

    // Cold restart, then the leader exits. The engine must still hold the
    // position (restored) and mirror the sell.
    let cold = cold_state().await;
    let mut b = build_on(&db, cold.clone(), &world, tenant, runtime, generation).await;
    let cfg = cold.config_snapshot().await;
    let sell = copy_common::leader_sell(copy_common::LEADER, world.mint, 2, 1_000_000.0);
    let outcome = b.process_trade(&sell, "pg-feed", &cfg).await;
    assert_eq!(
        outcome.stage,
        CopyStage::ExitMirrored,
        "after a cold restart the leader's exit must still be mirrored: {outcome:?}"
    );
    assert_eq!(outcome.position_id.as_deref(), Some(position_id.as_str()));
    assert!(outcome.rejection.is_none(), "no refusal: {outcome:?}");

    let booked = wait_for_rows(&db, tenant, 2).await;
    assert_eq!(
        booked.len(),
        2,
        "the exit fill must be booked beside the entry: {booked:?}"
    );
    let exit = booked
        .iter()
        .find(|r| r.position_id.as_deref() == Some(position_id.as_str()) && r.side == "short")
        .unwrap_or_else(|| panic!("no exit row against the restored position: {booked:?}"));
    assert!(
        exit.amount_in > 0.0 && exit.price > 0.0,
        "the exit row carries the engine's figures: {exit:?}"
    );

    // The durable link journal must close with the mirrored exit (batch 30):
    // `open_links` only returns open rows, so the link must disappear.
    let mut links = link_rows(&db, tenant).await;
    for _ in 0..60 {
        if links.iter().all(|l| l.position_id != position_id) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        links = link_rows(&db, tenant).await;
    }
    assert!(
        links.iter().all(|l| l.position_id != position_id),
        "no open link may survive the mirrored exit: {links:?}"
    );
}

#[tokio::test]
async fn a_different_tenants_cold_restart_exits_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b31-x-a-{run}")).await;
    let tenant_b = org(&db, &format!("b31-x-b-{run}")).await;

    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant_a, runtime, generation, "b31-x-a").await;

    let mut a = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant_a,
        runtime,
        generation,
    )
    .await;
    let (position_id, _) = mirror_entry(&mut a, &world).await;
    wait_for_position(&db, tenant_a, &position_id).await;
    settle().await;
    drop(a);

    let runtime_b = RuntimeId::new();
    admit(&db, &store, tenant_b, runtime_b, generation, "b31-x-b").await;
    let cold_b = cold_state().await;
    let mut b = build_on(&db, cold_b.clone(), &world, tenant_b, runtime_b, generation).await;
    let cfg = cold_b.config_snapshot().await;
    let sell = copy_common::leader_sell(copy_common::LEADER, world.mint, 2, 1_000_000.0);
    let outcome = b.process_trade(&sell, "pg-feed", &cfg).await;
    assert_ne!(
        outcome.stage,
        CopyStage::ExitMirrored,
        "a tenant that holds nothing must not mirror an exit: {outcome:?}"
    );
    let rejection = outcome
        .rejection
        .as_ref()
        .unwrap_or_else(|| panic!("expected a refusal, got {outcome:?}"));
    assert_eq!(
        rejection.reason,
        module_copy::event::RejectReason::NoPositionToExit,
        "the empty book must fail closed with NoPositionToExit: {outcome:?}"
    );
    settle().await;
    assert!(
        rows(&db, tenant_b).await.is_empty(),
        "no exit may be booked under another organization"
    );
}

#[tokio::test]
async fn a_live_position_is_never_clobbered_by_its_durable_projection() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b31-warm-{run}")).await;

    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b31-warm").await;

    let mut a = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, _) = mirror_entry(&mut a, &world).await;
    wait_for_position(&db, tenant, &position_id).await;
    settle().await;

    // A concurrent live fill resized the in-process record AFTER the durable
    // projection was written. A warm re-build must not roll it back.
    world
        .state
        .with_position(&position_id, |p| p.qty = 999.0)
        .await
        .expect("live position");
    let _b = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let live = world
        .state
        .position(&position_id)
        .await
        .expect("live position still present");
    assert!(
        (live.qty - 999.0).abs() < f64::EPSILON,
        "the restore must never overwrite a live in-process position: {}",
        live.qty
    );
}

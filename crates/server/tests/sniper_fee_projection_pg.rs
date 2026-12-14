//! GAP row 111 (platform fee projection, sniper surface, batch 36) — the
//! tenant's immutable fee PROJECTION journal is execution-wired for the SNIPER
//! entry direct-curve seam: a factory-built sniper records the acting
//! organization's assessed fee under its own organization, tied to the
//! intent-time policy (0077), idempotent on replay.
//!
//! Before this batch the sniper entry assessed an atomic platform fee and froze
//! the intent-time rate, but NO execution path wrote the tenant projection
//! journal (`platform_fee_projections`, 0076): a tenant's snipes were assessed
//! fees while its own per-surface fee statement stayed empty. This mirrors the
//! copy entry seam (batch 32) on the sniper surface.
//!
//! SCOPE: the entry direct-curve (PumpCurve) route only. The PumpSwap/Jupiter
//! sniper routes and the exit seam are a later batch. The projection is NOT
//! revenue: paper rows are non-cash projections. Without `POSTGRES_URL` every
//! test prints `NOT_RUN` and returns. Paper mode against a scripted mock node:
//! no broadcast, no credentials, no live venue.

#[path = "../../module-sniper/tests/common/mod.rs"]
mod sniper_common;

use std::sync::Arc;

use bot_core::billing::platform_fee::FeeSurface;
use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode};
use bot_core::tenant::{OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider};
use bot_core::trading_repository::platform_fee::TenantFeeProjectionStore;
use bot_core::trading_repository::query_scope::TradingQueryScope;
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use chrono::Utc;
use module_sniper::pipeline::SniperStage;
use module_sniper::tenant_executor::TenantSniperExecutor;
use module_sniper::{LaunchEvent, LaunchProtocol};
use sniper_common::{
    base_config, mint_bytes, mock_rpc, sniper, spawn_mock_node, state_with, MockNode, World,
};
use sniper_suite::module_runtime::tenant_module_factory::TenantModuleFactory;
use sniper_suite::runtime_registry::{PgRuntimeStore, RuntimeStore, TenantRuntimeRecord};
use solana_kit::consts::{RAYDIUM_CPMM, RAYDIUM_LAUNCHLAB, TOKEN_PROGRAM, WSOL_MINT};
use solana_kit::venues::raydium_cpmm::accounts::{encode_synthetic_amm_config, SyntheticPoolState};
use solana_kit::venues::raydium_launchlab::accounts::{
    encode_synthetic_global_config, encode_synthetic_platform_config,
    SyntheticPoolState as LaunchLabSyntheticPoolState,
};
use solana_sdk::pubkey::Pubkey;
use sqlx::Row;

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
        BotModule::Sniper,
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
        BotModule::Sniper,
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

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// A sniper world whose config assesses a real platform fee (1% into a vault
/// that is never the payer), so the entry direct-curve seam prepares a fee
/// instruction and projects it. The token is a fresh (non-graduated) curve, so
/// the snipe routes through PumpCurve — the seam wired in this batch.
async fn fee_world() -> World {
    let mut cfg = base_config();
    cfg.platform_fee.bps = 100; // 1%
    cfg.platform_fee.vault = solana_sdk::pubkey::Pubkey::new_unique().to_string();
    World::new(cfg).await
}

/// Build a factory sniper engine over an EXPLICIT state, bound to one tenant.
async fn build_on(
    db: &Arc<Database>,
    state: bot_core::state::Shared,
    world: &World,
    organization: OrganizationId,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
) -> TenantSniperExecutor {
    let (funding, address) = loaded_wallet_with_address();
    TenantModuleFactory::new(Arc::clone(db))
        .build_sniper(
            state,
            mock_rpc(&world.url),
            Arc::new(funding),
            None,
            issued_on(organization, &address, runtime, generation),
        )
        .await
        .expect("factory sniper engine")
}

/// Snipe one launch on a live engine and return (position id, intent id).
async fn snipe_entry(engine: &mut TenantSniperExecutor, world: &World) -> (String, String) {
    let outcome = engine.consider_event(world.event(1)).await;
    assert_eq!(
        outcome.stage,
        SniperStage::Confirmed,
        "paper snipe confirms: {:?}",
        outcome.rejection
    );
    assert!(outcome.accepted());
    (
        outcome.position_id.expect("entry position id"),
        outcome.intent_id.expect("entry intent id"),
    )
}

/// Register a live runtime + signer for one tenant (sniper follows no leader).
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
}

#[derive(Debug)]
struct ProjectionRow {
    charge_id: String,
    surface: String,
    mode: String,
    asset: String,
    venue: String,
    fee_micros: i64,
    intent_id: Option<String>,
}

/// The acting tenant's durable fee projections, read under its own org context
/// (the table is RLS-forced, so set app.org_id exactly as the store does).
async fn projection_rows(db: &Arc<Database>, organization: OrganizationId) -> Vec<ProjectionRow> {
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(organization.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .expect("set org");
    let rows = sqlx::query(
        "SELECT charge_id, surface, mode, asset, charge->>'venue' AS venue, fee_micros, intent_id \
         FROM public.platform_fee_projections WHERE organization_id = $1 ORDER BY charge_id",
    )
    .bind(organization.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .expect("projection read");
    tx.commit().await.expect("commit");
    rows.into_iter()
        .map(|r| ProjectionRow {
            charge_id: r.try_get("charge_id").unwrap(),
            surface: r.try_get("surface").unwrap(),
            mode: r.try_get("mode").unwrap(),
            asset: r.try_get("asset").unwrap(),
            venue: r.try_get("venue").unwrap(),
            fee_micros: r.try_get("fee_micros").unwrap(),
            intent_id: r.try_get("intent_id").unwrap(),
        })
        .collect()
}

async fn wait_for_projection(
    db: &Arc<Database>,
    organization: OrganizationId,
    want: usize,
) -> Vec<ProjectionRow> {
    for _ in 0..200 {
        let rows = projection_rows(db, organization).await;
        if rows.len() >= want {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    projection_rows(db, organization).await
}

#[tokio::test]
async fn a_factory_snipe_projects_the_tenants_fee_under_its_own_organization() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b36-fee-{run}")).await;
    let other = org(&db, &format!("b36-fee-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b36-fee").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, intent) = snipe_entry(&mut engine, &world).await;

    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        rows.len(),
        1,
        "one snipe assesses one fee projection: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.surface, "sniper");
    assert_eq!(row.mode, "paper", "paper projections are non-cash");
    assert_eq!(row.asset, "SOL");
    assert_eq!(
        row.venue, "pump.fun",
        "the direct-curve snipe projects under the curve venue"
    );
    assert!(row.fee_micros > 0, "the assessed fee is positive: {row:?}");
    let linked = row
        .intent_id
        .as_deref()
        .expect("projection links its intent");
    assert_eq!(linked, intent, "the projection links the snipe intent");
    assert_eq!(
        row.charge_id,
        format!("sniper-fee:{intent}"),
        "the charge id is derived from the intent (idempotent identity)"
    );

    // The intent-time policy was frozen under the SAME tenant, matching the fee.
    let frozen = sqlx::query(
        "SELECT fee_bps, surface, mode FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen policy read");
    let frozen = frozen.expect("the projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "sniper");

    // Per-surface totals agree with the journaled fee.
    let totals = TenantFeeProjectionStore::new(Arc::clone(&db))
        .totals_by_surface(&TradingQueryScope::new(tenant), ExecutionMode::Paper, "SOL")
        .await
        .expect("totals");
    assert!(
        totals
            .iter()
            .any(|(s, v)| *s == FeeSurface::Sniper && *v == i128::from(row.fee_micros)),
        "sniper surface total matches the projection: {totals:?}"
    );

    // Another organization sees none of it.
    assert!(
        projection_rows(&db, other).await.is_empty(),
        "another tenant must never see this tenant's fee projection"
    );
}

#[tokio::test]
async fn a_replayed_snipe_does_not_double_project() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b36-replay-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b36-replay").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _intent) = snipe_entry(&mut engine, &world).await;
    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(rows.len(), 1);

    // A fresh engine over the same shared state replays the SAME launch: the
    // authoritative launch dedup (`mark_launch_seen` on the shared state)
    // suppresses the snipe, so no second projection is written.
    let mut restarted = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let again = restarted.consider_event(world.event(1)).await;
    assert!(
        !again.accepted(),
        "the replayed launch must not snipe again: {again:?}"
    );
    settle().await;
    let after = projection_rows(&db, tenant).await;
    assert_eq!(
        after.len(),
        1,
        "a replayed snipe must not double-project: {after:?}"
    );
    assert_eq!(after[0].charge_id, rows[0].charge_id);
}

#[tokio::test]
async fn a_disabled_fee_projects_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b36-nofee-{run}")).await;

    // Default base config: bps 0 / empty vault => no fee instruction, no
    // projection. The snipe still confirms and books a position.
    let world = World::new(base_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b36-nofee").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _intent) = snipe_entry(&mut engine, &world).await;
    settle().await;
    assert!(
        projection_rows(&db, tenant).await.is_empty(),
        "no assessed fee means no projection"
    );
}

#[tokio::test]
async fn an_operator_snipe_with_a_bound_sink_projects_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let organization = org(&db, &format!("b36-operator-{run}")).await;

    // Operator mode: a plain (non-tenant) sniper. Even with a fee-projection
    // sink bound and a real assessed fee, the entry seam is a no-op without a
    // tenant context — operator behaviour is byte-for-byte unchanged.
    let mut world = fee_world().await;
    let write = TenantWriteScope::new(organization, "pg:test", WriteOrigin::Http).unwrap();
    world.sniper.set_fee_projection(Some(Arc::new(
        sniper_suite::module_runtime::tenant_sniper_fee_projection::TenantSniperFeeProjection::new(
            Arc::clone(&db),
            write,
        ),
    )));

    let outcome = world.sniper.consider_event(world.event(1)).await;
    assert_eq!(
        outcome.stage,
        SniperStage::Confirmed,
        "the operator snipe still confirms: {:?}",
        outcome.rejection
    );
    settle().await;
    assert!(
        projection_rows(&db, organization).await.is_empty(),
        "operator mode (no tenant context) must never write a tenant projection"
    );
}

// ---- Batch 37: the sniper's own protective exit projects the tenant fee ----

/// Force a deterministic stop-loss on the open sniper position: any positive
/// mark the sweeper reads is `<= stop`, so `check_exit` fires `StopLoss`
/// regardless of the scripted price. The sweeper still marks from RPC first.
async fn arm_stop_loss(state: &bot_core::state::Shared, position_id: &str) {
    state
        .with_position(position_id, |p| p.stop_loss = Some(1e9))
        .await;
}

#[tokio::test]
async fn a_sweeper_stop_loss_exit_projects_the_tenants_curve_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b37-sweep-curve-{run}")).await;
    let other = org(&db, &format!("b37-sweep-curve-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b37-sweep-curve").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, entry_intent) = snipe_entry(&mut engine, &world).await;
    let entry_rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry projects one fee: {entry_rows:?}"
    );
    assert_eq!(
        entry_rows[0].intent_id.as_deref(),
        Some(entry_intent.as_str())
    );

    // The tenant sniper's OWN protective sweep — driven exactly as the runtime
    // drives it (the inner sniper carries the factory-bound broadcast guard,
    // position sink and fee-projection sink) — fires its stop-loss and sells
    // through `sell_on_curve`, projecting the exit fee under the acting tenant
    // (batch 37 seam, driven end to end).
    arm_stop_loss(&world.state, &position_id).await;
    engine.sweep_once().await.expect("sweep");

    let rows = wait_for_projection(&db, tenant, 2).await;
    assert_eq!(
        rows.len(),
        2,
        "entry and exit each project one fee: {rows:?}"
    );
    let exit = rows
        .iter()
        .find(|r| r.intent_id.as_deref() != Some(entry_intent.as_str()))
        .unwrap_or_else(|| panic!("a distinct exit projection must exist: {rows:?}"));
    assert_eq!(exit.surface, "sniper");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert_eq!(
        exit.venue, "pump.fun",
        "the curve exit projects under the curve venue"
    );
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("sniper-fee:{exit_intent}"));

    // The exit's intent-time policy is frozen under the same tenant (the
    // adapter freezes it under the tenant write scope before recording).
    let frozen = sqlx::query(
        "SELECT fee_bps, surface FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    let frozen = frozen.expect("the exit projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "sniper");

    // Another organization sees none of it.
    assert!(projection_rows(&db, other).await.is_empty());
}

#[tokio::test]
async fn a_disabled_fee_exit_projects_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b37-nofee-exit-{run}")).await;

    // Default base config: bps 0 / empty vault => no fee instruction on entry
    // or exit, so no projection. The snipe and the exit still run.
    let world = World::new(base_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b37-nofee-exit").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, _intent) = snipe_entry(&mut engine, &world).await;
    arm_stop_loss(&world.state, &position_id).await;
    engine.sweep_once().await.expect("sweep");
    settle().await;
    assert!(
        projection_rows(&db, tenant).await.is_empty(),
        "no assessed fee on entry or exit means no projection"
    );
}

// ---- Batch 38: take-profit / trailing-stop / kill-switch exits also project ----
//
// `sell_on_curve` was projection-wired in batch 37 and proven there with a
// stop-loss sweep. The take-profit, trailing-stop and kill-switch triggers use
// the SAME `check_exit` -> `sell_position` -> `sell_on_curve` seam, so they are
// already wired; these tests drive each trigger end to end to close the
// batch-37 "TP/trailing not separately driven" limit.

/// Assert the second (exit) projection is a distinct, tenant-scoped curve fee
/// with its own frozen intent policy, and that another organization sees none.
async fn assert_exit_projection(
    db: &Arc<Database>,
    tenant: OrganizationId,
    other: OrganizationId,
    entry_intent: &str,
) {
    let rows = wait_for_projection(db, tenant, 2).await;
    assert_eq!(
        rows.len(),
        2,
        "entry and exit each project one fee: {rows:?}"
    );
    let exit = rows
        .iter()
        .find(|r| r.intent_id.as_deref() != Some(entry_intent))
        .unwrap_or_else(|| panic!("a distinct exit projection must exist: {rows:?}"));
    assert_eq!(exit.surface, "sniper");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert_eq!(
        exit.venue, "pump.fun",
        "the curve exit projects under the curve venue"
    );
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("sniper-fee:{exit_intent}"));
    let frozen = sqlx::query(
        "SELECT fee_bps, surface FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    let frozen = frozen.expect("the exit projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "sniper");
    assert!(projection_rows(db, other).await.is_empty());
}

#[tokio::test]
async fn a_sweeper_take_profit_exit_projects_the_tenants_curve_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b38-tp-{run}")).await;
    let other = org(&db, &format!("b38-tp-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b38-tp").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, entry_intent) = snipe_entry(&mut engine, &world).await;
    assert_eq!(wait_for_projection(&db, tenant, 1).await.len(), 1);

    // A take-profit already reached (mark ~ entry >= entry/2); disable the stop
    // so the take-profit rule owns the exit. Default sell fraction is 1.0.
    world
        .state
        .with_position(&position_id, |p| {
            p.take_profit = Some(p.avg_entry * 0.5);
            p.stop_loss = Some(0.0);
        })
        .await;
    engine.sweep_once().await.expect("sweep");
    assert_exit_projection(&db, tenant, other, &entry_intent).await;
}

#[tokio::test]
async fn a_sweeper_trailing_stop_exit_projects_the_tenants_curve_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b38-trail-{run}")).await;
    let other = org(&db, &format!("b38-trail-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b38-trail").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, entry_intent) = snipe_entry(&mut engine, &world).await;
    assert_eq!(wait_for_projection(&db, tenant, 1).await.len(), 1);

    // A high-water mark far above the current mark trails the stop well above
    // the mark (hwm > entry, mark <= hwm*(1-25%)); disable stop-loss and
    // take-profit so the trailing rule owns the exit. The sweeper's mark update
    // keeps the high-water at max(current, mark) = 1e9.
    world
        .state
        .with_position(&position_id, |p| {
            p.stop_loss = Some(0.0);
            p.take_profit = Some(1e9);
            p.trailing_stop = Some(0.25);
            p.trailing_high_water = Some(1e9);
        })
        .await;
    engine.sweep_once().await.expect("sweep");
    assert_exit_projection(&db, tenant, other, &entry_intent).await;
}

#[tokio::test]
async fn a_sweeper_kill_switch_exit_projects_the_tenants_curve_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b38-kill-{run}")).await;
    let other = org(&db, &format!("b38-kill-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b38-kill").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (position_id, entry_intent) = snipe_entry(&mut engine, &world).await;
    assert_eq!(wait_for_projection(&db, tenant, 1).await.len(), 1);
    let _ = position_id;

    // Engage the kill switch: the sweeper flattens the position regardless of
    // price (no mark needed), selling through the same curve seam.
    world.state.set_kill_switch(true, "b38 flattening").await;
    engine.sweep_once().await.expect("sweep");
    assert_exit_projection(&db, tenant, other, &entry_intent).await;
}

// ---------------------------------------------------------------------------
// Batch 39 — Raydium CPMM entry-route projection proof.
//
// The CPMM entry arm already assesses the atomic platform fee and freezes the
// intent-time policy (exactly as the direct-curve arm batch 36 wired); this
// batch adds the tenant fee PROJECTION call there, attributed to the CPMM
// venue. The pool fixture reuses solana-kit's PUBLIC synthetic encoders
// (`SyntheticPoolState::encode` + `encode_synthetic_amm_config`) — no hand-rolled
// account bytes, no mainnet data. `simulate_sell` is off, so no honeypot sell
// probe is simulated; paper mode never broadcasts.
// ---------------------------------------------------------------------------

/// Encode an initialized 165-byte SPL token account (a pool vault) holding
/// `amount` of `mint`, authority `authority`. Layout: mint[0..32],
/// owner[32..64], amount u64 LE[64..72], state = 1 (initialized) at [108].
fn token_account_bytes(mint: Pubkey, authority: Pubkey, amount: u64) -> Vec<u8> {
    let mut d = vec![0u8; 165];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(authority.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1;
    d
}

/// A sniper world whose token trades on a Raydium CPMM pool (a SOL pair) with a
/// real 1% platform fee into a vault that is never the payer. Returns the world
/// and the pool address the CPMM launch event must carry.
async fn cpmm_world() -> (World, Pubkey) {
    let mut cfg = base_config();
    cfg.platform_fee.bps = 100; // 1%
    cfg.platform_fee.vault = Pubkey::new_unique().to_string();
    cfg.sniper.trade_raydium_cpmm = true; // route CPMM launches directly
    cfg.sniper.simulate_sell = false; // skip the honeypot sell probe (paper)
    let node = Arc::new(MockNode::default());
    let url = spawn_mock_node(node.clone()).await;
    let mint = Pubkey::new_unique();
    let creator = Pubkey::new_unique();
    // Base mint: authorities revoked, 6 decimals, initialized.
    node.set_account(
        mint,
        *TOKEN_PROGRAM,
        mint_bytes(None, None, 1_000_000_000_000_000, 6),
    );
    // WSOL mint: the CPMM route wraps/unwraps SOL, so the paper execution
    // engine reads the WSOL mint account (9 decimals) when it settles the fill.
    node.set_account(*WSOL_MINT, *TOKEN_PROGRAM, mint_bytes(None, None, 0, 9));
    // CPMM pool: token_0 = base mint, token_1 = WSOL (a SOL pair).
    let pool = Pubkey::new_unique();
    let amm_config = Pubkey::new_unique();
    let base_vault = Pubkey::new_unique();
    let quote_vault = Pubkey::new_unique();
    let pool_authority = Pubkey::new_unique();
    let base_reserve = 1_000_000_000_000u64; // 1e6 whole tokens @ 6 decimals
    let quote_reserve = 30_000_000_000u64; // 30 SOL
    let pool_state = SyntheticPoolState {
        amm_config,
        token_0_mint: mint,
        token_1_mint: *WSOL_MINT,
        token_0_vault: base_vault,
        token_1_vault: quote_vault,
        mint_0_decimals: 6,
        mint_1_decimals: 9,
        status: 0, // swaps enabled
        // The authority PDA's canonical bump, so the built swap is usable
        // (exactly as the solana-kit CPMM instruction fixtures set it).
        auth_bump: solana_kit::venues::raydium_cpmm::pda::authority_pda().1,
        open_time: Utc::now().timestamp().max(0) as u64,
        ..Default::default()
    };
    node.set_account(pool, *RAYDIUM_CPMM, pool_state.encode());
    node.set_account(
        amm_config,
        *RAYDIUM_CPMM,
        encode_synthetic_amm_config(0, 2_500, 120_000, 0, 0),
    );
    node.set_account(
        base_vault,
        *TOKEN_PROGRAM,
        token_account_bytes(mint, pool_authority, base_reserve),
    );
    node.set_account(
        quote_vault,
        *TOKEN_PROGRAM,
        token_account_bytes(*WSOL_MINT, pool_authority, quote_reserve),
    );
    let state = state_with(cfg);
    let (sniper, wallet) = sniper(state.clone(), mock_rpc(&url)).await;
    (
        World {
            node,
            url,
            state,
            sniper,
            wallet,
            mint,
            creator,
        },
        pool,
    )
}

/// A Raydium CPMM launch event for the world's mint, carrying the pool address
/// the market loader needs. Built from the harness pump event by switching the
/// protocol + pool and recomputing the deterministic event id.
fn cpmm_event(world: &World, pool: Pubkey, sig_tag: u8) -> LaunchEvent {
    let mut event = world.event(sig_tag);
    event.protocol = LaunchProtocol::RaydiumCpmm;
    event.pool = Some(pool.to_string());
    event.event_id = event.compute_event_id();
    event
}

#[tokio::test]
async fn a_cpmm_snipe_projects_the_tenants_fee_under_the_cpmm_venue() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b39-cpmm-{run}")).await;
    let other = org(&db, &format!("b39-cpmm-other-{run}")).await;

    let (world, pool) = cpmm_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b39-cpmm").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let outcome = engine.consider_event(cpmm_event(&world, pool, 1)).await;
    assert_eq!(
        outcome.stage,
        SniperStage::Confirmed,
        "paper CPMM snipe confirms: {:?}",
        outcome.rejection
    );
    assert!(outcome.accepted());
    let intent = outcome.intent_id.expect("entry intent id");

    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        rows.len(),
        1,
        "one CPMM snipe assesses one fee projection: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.surface, "sniper");
    assert_eq!(row.mode, "paper", "paper projections are non-cash");
    assert_eq!(row.asset, "SOL");
    assert_eq!(
        row.venue, "raydium-cpmm",
        "the CPMM snipe projects under the CPMM venue, not pump.fun"
    );
    assert!(row.fee_micros > 0, "the assessed fee is positive: {row:?}");
    assert_eq!(
        row.intent_id.as_deref(),
        Some(intent.as_str()),
        "the projection links the snipe intent"
    );
    assert_eq!(
        row.charge_id,
        format!("sniper-fee:{intent}"),
        "the charge id is derived from the intent (idempotent identity)"
    );

    // The intent-time policy was frozen under the SAME tenant, matching the fee.
    let frozen = sqlx::query(
        "SELECT fee_bps, surface FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(&intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen policy read");
    let frozen = frozen.expect("the projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "sniper");

    // Another organization sees none of it.
    assert!(
        projection_rows(&db, other).await.is_empty(),
        "another tenant must never see this tenant's fee projection"
    );
}

// ---------------------------------------------------------------------------
// Batch 40 — Raydium LaunchLab entry-route projection proof.
//
// The LaunchLab entry arm already assesses the atomic platform fee and freezes
// the intent-time policy (exactly as the curve arm batch 36 and the CPMM arm
// batch 39 wired); this batch adds the tenant fee PROJECTION call there,
// attributed to the LaunchLab venue. The pool fixture reuses solana-kit's
// PUBLIC synthetic encoders (`SyntheticPoolState::encode` +
// `encode_synthetic_global_config` + `encode_synthetic_platform_config`) — no
// hand-rolled account bytes, no mainnet data. The pool stays in Fund status
// (curve open, not migrated); `simulate_sell` is off, so no honeypot sell probe
// is simulated; paper mode never broadcasts.
// ---------------------------------------------------------------------------

/// A sniper world whose token trades on a Raydium LaunchLab bonding-curve pool
/// (a SOL pair, Fund status) with a real 1% platform fee into a vault that is
/// never the payer. Returns the world and the pool address the launch event
/// must carry.
async fn launchlab_world() -> (World, Pubkey) {
    let mut cfg = base_config();
    cfg.platform_fee.bps = 100; // 1%
    cfg.platform_fee.vault = Pubkey::new_unique().to_string();
    cfg.sniper.trade_raydium_launchlab = true; // route LaunchLab launches directly
    cfg.sniper.simulate_sell = false; // skip the honeypot sell probe (paper)
    let node = Arc::new(MockNode::default());
    let url = spawn_mock_node(node.clone()).await;
    let mint = Pubkey::new_unique();
    let creator = Pubkey::new_unique();
    // Base mint: authorities revoked, 6 decimals, initialized.
    node.set_account(
        mint,
        *TOKEN_PROGRAM,
        mint_bytes(None, None, 1_000_000_000_000_000, 6),
    );
    // WSOL mint: the LaunchLab route wraps/unwraps SOL, so the paper execution
    // engine reads the WSOL mint account (9 decimals) when it settles the fill.
    node.set_account(*WSOL_MINT, *TOKEN_PROGRAM, mint_bytes(None, None, 0, 9));
    // LaunchLab pool: Fund status (curve open), constant-product curve, the
    // default fresh virtual reserves; base = the mint, quote = WSOL.
    let pool = Pubkey::new_unique();
    let global_config = Pubkey::new_unique();
    let platform_config = Pubkey::new_unique();
    let base_vault = Pubkey::new_unique();
    let quote_vault = Pubkey::new_unique();
    let pool_state = LaunchLabSyntheticPoolState {
        global_config,
        platform_config,
        base_mint: mint,
        quote_mint: *WSOL_MINT,
        base_vault,
        quote_vault,
        creator,
        // The vault authority PDA's canonical bump, so the built swap is
        // usable (the adapter derives the authority from the stored bump).
        auth_bump: solana_kit::venues::raydium_launchlab::pda::auth_pda().1,
        ..Default::default()
    };
    node.set_account(pool, *RAYDIUM_LAUNCHLAB, pool_state.encode());
    node.set_account(
        global_config,
        *RAYDIUM_LAUNCHLAB,
        encode_synthetic_global_config(
            solana_kit::consts::RAYDIUM_LAUNCHLAB_CURVE_CONSTANT,
            &WSOL_MINT,
        ),
    );
    node.set_account(
        platform_config,
        *RAYDIUM_LAUNCHLAB,
        encode_synthetic_platform_config(10_000, 0),
    );
    // Pool vaults: the base vault holds the unsold supply; the quote vault is
    // empty (a fresh curve — the virtual reserves price the buy).
    let authority = solana_kit::venues::raydium_launchlab::pda::auth();
    node.set_account(
        base_vault,
        *TOKEN_PROGRAM,
        token_account_bytes(mint, authority, 1_000_000_000_000_000),
    );
    node.set_account(
        quote_vault,
        *TOKEN_PROGRAM,
        token_account_bytes(*WSOL_MINT, authority, 0),
    );
    let state = state_with(cfg);
    let (sniper, wallet) = sniper(state.clone(), mock_rpc(&url)).await;
    (
        World {
            node,
            url,
            state,
            sniper,
            wallet,
            mint,
            creator,
        },
        pool,
    )
}

/// A Raydium LaunchLab launch event for the world's mint, carrying the pool
/// address. Built from the harness pump event by switching the protocol + pool
/// and recomputing the deterministic event id.
fn launchlab_event(world: &World, pool: Pubkey, sig_tag: u8) -> LaunchEvent {
    let mut event = world.event(sig_tag);
    event.protocol = LaunchProtocol::RaydiumLaunchLab;
    event.pool = Some(pool.to_string());
    event.event_id = event.compute_event_id();
    event
}

#[tokio::test]
async fn a_launchlab_snipe_projects_the_tenants_fee_under_the_launchlab_venue() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b40-ll-{run}")).await;
    let other = org(&db, &format!("b40-ll-other-{run}")).await;

    let (world, pool) = launchlab_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b40-ll").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let outcome = engine
        .consider_event(launchlab_event(&world, pool, 1))
        .await;
    assert_eq!(
        outcome.stage,
        SniperStage::Confirmed,
        "paper LaunchLab snipe confirms: {:?}",
        outcome.rejection
    );
    assert!(outcome.accepted());
    let intent = outcome.intent_id.expect("entry intent id");

    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        rows.len(),
        1,
        "one LaunchLab snipe assesses one fee projection: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.surface, "sniper");
    assert_eq!(row.mode, "paper", "paper projections are non-cash");
    assert_eq!(row.asset, "SOL");
    assert_eq!(
        row.venue, "raydium-launchlab",
        "the LaunchLab snipe projects under the LaunchLab venue, not pump.fun"
    );
    assert!(row.fee_micros > 0, "the assessed fee is positive: {row:?}");
    assert_eq!(
        row.intent_id.as_deref(),
        Some(intent.as_str()),
        "the projection links the snipe intent"
    );
    assert_eq!(
        row.charge_id,
        format!("sniper-fee:{intent}"),
        "the charge id is derived from the intent (idempotent identity)"
    );

    // The intent-time policy was frozen under the SAME tenant, matching the fee.
    let frozen = sqlx::query(
        "SELECT fee_bps, surface FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(&intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen policy read");
    let frozen = frozen.expect("the projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "sniper");

    // Another organization sees none of it.
    assert!(
        projection_rows(&db, other).await.is_empty(),
        "another tenant must never see this tenant's fee projection"
    );
}

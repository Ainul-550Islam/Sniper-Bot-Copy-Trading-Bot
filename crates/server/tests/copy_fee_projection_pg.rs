//! GAP row 114 (platform fee projection, batch 32) — the tenant's immutable fee
//! PROJECTION journal is execution-wired: a factory-built copy mirror records the
//! acting organization's assessed fee under its own organization, tied to the
//! intent-time policy (0077), idempotent on replay.
//!
//! Before this batch the projection store (`platform_fee_projections`, 0076)
//! existed and was tested in isolation, but NO execution path wrote it: a
//! tenant's mirrors were assessed platform fees while its own per-surface fee
//! statement stayed empty. The entry direct-curve seam now records it.
//!
//! The projection is NOT revenue: paper/simulate rows are non-cash projections.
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

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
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

use bot_core::billing::platform_fee::FeeSurface;
use bot_core::trading_repository::platform_fee::TenantFeeProjectionStore;
use sqlx::Row;

/// A copy world whose config assesses a real platform fee (1% into a vault that
/// is never the payer), so the entry direct-curve seam prepares a fee instruction.
async fn fee_world() -> CopyWorld {
    let mut cfg = copy_config();
    cfg.platform_fee.bps = 100; // 1%
    cfg.platform_fee.vault = solana_sdk::pubkey::Pubkey::new_unique().to_string();
    CopyWorld::new(cfg).await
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
async fn a_factory_mirror_projects_the_tenants_fee_under_its_own_organization() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b32-fee-{run}")).await;
    let other = org(&db, &format!("b32-fee-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b32-fee").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _sig) = mirror_entry(&mut engine, &world).await;

    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        rows.len(),
        1,
        "one mirror assesses one fee projection: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.surface, "copy");
    assert_eq!(row.mode, "paper", "paper projections are non-cash");
    assert_eq!(row.asset, "SOL");
    assert!(row.fee_micros > 0, "the assessed fee is positive: {row:?}");
    let intent = row
        .intent_id
        .as_deref()
        .expect("projection links its intent");
    assert!(!intent.is_empty());
    assert_eq!(
        row.charge_id,
        format!("copy-fee:{intent}"),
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
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "copy");

    // Per-surface totals agree with the journaled fee.
    let totals = TenantFeeProjectionStore::new(Arc::clone(&db))
        .totals_by_surface(&TradingQueryScope::new(tenant), ExecutionMode::Paper, "SOL")
        .await
        .expect("totals");
    assert!(
        totals
            .iter()
            .any(|(s, v)| *s == FeeSurface::Copy && *v == i128::from(row.fee_micros)),
        "copy surface total matches the projection: {totals:?}"
    );

    // Another organization sees none of it.
    assert!(
        projection_rows(&db, other).await.is_empty(),
        "another tenant must never see this tenant's fee projection"
    );
}

#[tokio::test]
async fn a_replayed_mirror_does_not_double_project() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b32-replay-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b32-replay").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let cfg = world.state.config_snapshot().await;
    let first = engine.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(first.stage, CopyStage::Filled, "{first:?}");
    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(rows.len(), 1);

    // A fresh engine over the same durable journal replays the SAME leader
    // event: the durable dedup suppresses the mirror, so no second projection.
    let mut restarted = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let again = restarted.process_trade(&buy, "pg-feed", &cfg).await;
    assert_ne!(
        again.stage,
        CopyStage::Filled,
        "the replay must not mirror again: {again:?}"
    );
    settle().await;
    let after = projection_rows(&db, tenant).await;
    assert_eq!(
        after.len(),
        1,
        "a replayed mirror must not double-project: {after:?}"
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
    let tenant = org(&db, &format!("b32-nofee-{run}")).await;

    // Default config: bps 0 / empty vault => no fee instruction, no projection.
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b32-nofee").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _sig) = mirror_entry(&mut engine, &world).await;
    settle().await;
    assert!(
        projection_rows(&db, tenant).await.is_empty(),
        "no assessed fee means no projection"
    );
}

#[tokio::test]
async fn a_mirror_exit_projects_the_tenants_exit_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b33-exit-{run}")).await;
    let other = org(&db, &format!("b33-exit-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b33-exit").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _sig) = mirror_entry(&mut engine, &world).await;
    let entry_rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry projects one fee: {entry_rows:?}"
    );
    let entry_intent = entry_rows[0].intent_id.clone().expect("entry intent");

    // The leader exits: the mirror-exit path sells through the SAME
    // `sell_position` -> `sell_on_curve` seam the sweeper uses, so the exit
    // direct-curve fee is projected under the acting tenant too (batch 33).
    let cfg = world.state.config_snapshot().await;
    let sell = copy_common::leader_sell(copy_common::LEADER, world.mint, 2, 1_000_000.0);
    let outcome = engine.process_trade(&sell, "pg-feed", &cfg).await;
    assert_eq!(
        outcome.stage,
        CopyStage::ExitMirrored,
        "the exit must mirror: {outcome:?}"
    );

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
    assert_eq!(exit.surface, "copy");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("copy-fee:{exit_intent}"));

    // The exit's intent-time policy is frozen under the same tenant.
    let frozen = sqlx::query(
        "SELECT fee_bps FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    assert!(
        frozen.is_some(),
        "the exit projection's intent policy must be frozen"
    );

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
    let tenant = org(&db, &format!("b33-nofee-exit-{run}")).await;

    let world = CopyWorld::new(copy_config()).await; // bps 0 / empty vault
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b33-nofee-exit").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _sig) = mirror_entry(&mut engine, &world).await;
    let cfg = world.state.config_snapshot().await;
    let sell = copy_common::leader_sell(copy_common::LEADER, world.mint, 2, 1_000_000.0);
    let outcome = engine.process_trade(&sell, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::ExitMirrored, "{outcome:?}");
    settle().await;
    assert!(
        projection_rows(&db, tenant).await.is_empty(),
        "no assessed fee on entry or exit means no projection"
    );
}

// ---- Batch 34: the Jupiter copy route (entry + exit) projects the tenant fee ----

/// A scripted `GET /quote` answering `outAmount = amount * 2`, so both the
/// entry (WSOL->mint) and the exit probe (mint->WSOL) get a positive, fee-bearing
/// notional without a live aggregator. Paper mode never builds a swap.
async fn spawn_mock_jupiter() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/quote", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let query = req
                    .split_whitespace()
                    .nth(1)
                    .and_then(|path| path.split('?').nth(1))
                    .unwrap_or("");
                let param = |name: &str| -> Option<u64> {
                    query.split('&').find_map(|kv| {
                        let (k, v) = kv.split_once('=')?;
                        (k == name).then(|| v.parse::<u64>().ok())?
                    })
                };
                let amount = param("amount").unwrap_or(0);
                let out = amount.saturating_mul(2);
                // Echo the requested platform fee so `validate_requested_fee`
                // accepts the quote (rate must match, amount must parse).
                let platform_fee = param("platformFeeBps").filter(|bps| *bps > 0).map(|bps| {
                    serde_json::json!({
                        "amount": (amount.saturating_mul(bps) / 10_000).to_string(),
                        "feeBps": bps,
                    })
                });
                let body = serde_json::json!({
                    "inputMint": solana_sdk::pubkey::Pubkey::new_unique().to_string(),
                    "inAmount": amount.to_string(),
                    "outputMint": solana_kit::consts::WSOL_MINT.to_string(),
                    "outAmount": out.to_string(),
                    "otherAmountThreshold": out.to_string(),
                    "swapMode": "ExactIn",
                    "slippageBps": 50,
                    "priceImpactPct": "0",
                    "routePlan": [],
                    "platformFee": platform_fee,
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    url
}

/// A copy world whose token has GRADUATED (so entry and exit route through the
/// aggregator) with a configured 1% platform fee into a validated WSOL fee token
/// account. Returns the world and the scripted Jupiter quote URL.
async fn jupiter_fee_world() -> (CopyWorld, String) {
    let mut cfg = copy_config();
    cfg.platform_fee.bps = 100; // 1%
    cfg.platform_fee.vault = solana_sdk::pubkey::Pubkey::new_unique().to_string();
    cfg.sniper.use_jupiter_fallback = true;
    let wsol_fee_account = solana_sdk::pubkey::Pubkey::new_unique();
    cfg.platform_fee.jupiter_fee_account = wsol_fee_account.to_string();
    let world = CopyWorld::new(cfg).await;
    // Graduate the curve: a complete bonding curve routes the mirror to Jupiter.
    copy_common::install_pump_token(
        &world.node,
        world.mint,
        world.creator,
        copy_common::CurveSpec {
            complete: true,
            ..copy_common::CurveSpec::fresh()
        },
    );
    // The Jupiter fee destination must be an initialized, unfrozen WSOL SPL
    // token account; `prepare_jupiter_fee_request` validates it over RPC.
    let mut data = vec![0u8; 165];
    data[..32].copy_from_slice(solana_kit::consts::WSOL_MINT.as_ref());
    data[108] = 1;
    world
        .node
        .set_account(wsol_fee_account, *solana_kit::consts::TOKEN_PROGRAM, data);
    let jup_url = spawn_mock_jupiter().await;
    (world, jup_url)
}

#[tokio::test]
async fn a_jupiter_entry_projects_the_tenants_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b34-jup-entry-{run}")).await;
    let other = org(&db, &format!("b34-jup-entry-other-{run}")).await;

    let (world, jup_url) = jupiter_fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b34-jup-entry").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    engine
        .bot_mut()
        .set_jupiter(solana_kit::jupiter::Jupiter::with_urls(
            jup_url.clone(),
            jup_url,
        ));

    // The graduated token routes the mirror buy through Jupiter; the fee is
    // assessed inside the quote request and projected under the acting tenant.
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = engine.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");

    let rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        rows.len(),
        1,
        "one Jupiter mirror assesses one fee projection: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.surface, "copy");
    assert_eq!(row.mode, "paper", "paper projections are non-cash");
    assert_eq!(row.asset, "SOL");
    assert_eq!(
        row.venue, "jupiter",
        "the aggregator route projects under its own venue"
    );
    assert!(row.fee_micros > 0, "the assessed fee is positive: {row:?}");
    let intent = row
        .intent_id
        .as_deref()
        .expect("projection links its intent");
    assert_eq!(row.charge_id, format!("copy-fee:{intent}"));

    // The intent-time policy was frozen under the SAME tenant.
    let frozen = sqlx::query(
        "SELECT fee_bps, surface FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen policy read");
    let frozen = frozen.expect("the projection's intent policy must be frozen");
    assert_eq!(frozen.try_get::<i32, _>("fee_bps").unwrap(), 100);
    assert_eq!(frozen.try_get::<String, _>("surface").unwrap(), "copy");

    // Another organization sees none of it.
    assert!(projection_rows(&db, other).await.is_empty());
}

#[tokio::test]
async fn a_jupiter_exit_projects_the_tenants_exit_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b34-jup-exit-{run}")).await;
    let other = org(&db, &format!("b34-jup-exit-other-{run}")).await;

    let (world, jup_url) = jupiter_fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b34-jup-exit").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    engine
        .bot_mut()
        .set_jupiter(solana_kit::jupiter::Jupiter::with_urls(
            jup_url.clone(),
            jup_url,
        ));

    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = engine.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    let entry_rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry projects one fee: {entry_rows:?}"
    );
    let entry_intent = entry_rows[0].intent_id.clone().expect("entry intent");

    // The leader exits: the graduated position sells through `sell_position` ->
    // `sell_via_jupiter`, so the Jupiter exit fee is projected too (batch 34).
    let cfg = world.state.config_snapshot().await;
    let sell = copy_common::leader_sell(copy_common::LEADER, world.mint, 2, 1_000_000.0);
    let outcome = engine.process_trade(&sell, "pg-feed", &cfg).await;
    assert_eq!(
        outcome.stage,
        CopyStage::ExitMirrored,
        "the exit must mirror: {outcome:?}"
    );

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
    assert_eq!(exit.surface, "copy");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert_eq!(exit.venue, "jupiter");
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("copy-fee:{exit_intent}"));

    // The exit's intent-time policy is frozen under the same tenant.
    let frozen = sqlx::query(
        "SELECT fee_bps FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    assert!(
        frozen.is_some(),
        "the exit projection's intent policy must be frozen"
    );

    // Another organization sees none of it.
    assert!(projection_rows(&db, other).await.is_empty());
}

// ---- Batch 35: the background ExitSweeper's TP/SL exit projects the tenant fee ----

/// Force a deterministic stop-loss on the open copy position: any positive mark
/// the sweeper reads is `<= stop`, so `check_exit` fires `StopLoss` regardless of
/// the scripted price. The sweeper still marks the position from RPC first.
async fn arm_stop_loss(state: &bot_core::state::Shared) {
    let mut positions = state.open_positions_for(BotModule::Copy).await;
    assert_eq!(positions.len(), 1, "one mirrored position to sweep");
    let mut pos = positions.remove(0);
    pos.stop_loss = Some(1e9);
    state.upsert_position(pos).await;
}

#[tokio::test]
async fn a_sweeper_stop_loss_exit_projects_the_tenants_curve_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b35-sweep-curve-{run}")).await;
    let other = org(&db, &format!("b35-sweep-curve-other-{run}")).await;

    let world = fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b35-sweep-curve").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    let (_position_id, _sig) = mirror_entry(&mut engine, &world).await;
    let entry_rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry projects one fee: {entry_rows:?}"
    );
    let entry_intent = entry_rows[0].intent_id.clone().expect("entry intent");

    // The background sweeper — built and bound EXACTLY as `CopyBot::run` binds
    // it (journal guard, tenant fee-projection sink, tenant broadcast guard) —
    // fires its own stop-loss and sells through `sell_on_curve`, projecting the
    // exit fee under the acting tenant (batch 33 seam, now driven end to end).
    arm_stop_loss(&world.state).await;
    let mut sweeper = engine.bot().exit_sweeper().await.expect("tenant sweeper");
    sweeper.sweep_once().await.expect("sweep");

    let rows = wait_for_projection(&db, tenant, 2).await;
    assert_eq!(
        rows.len(),
        2,
        "entry and sweeper exit each project one fee: {rows:?}"
    );
    let exit = rows
        .iter()
        .find(|r| r.intent_id.as_deref() != Some(entry_intent.as_str()))
        .unwrap_or_else(|| panic!("a distinct sweeper exit projection must exist: {rows:?}"));
    assert_eq!(exit.surface, "copy");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert_eq!(
        exit.venue, "pump.fun",
        "the curve sweeper exit projects under the curve venue"
    );
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("copy-fee:{exit_intent}"));

    let frozen = sqlx::query(
        "SELECT fee_bps FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    assert!(
        frozen.is_some(),
        "the sweeper exit's intent policy must be frozen"
    );
    assert!(projection_rows(&db, other).await.is_empty());
}

#[tokio::test]
async fn a_sweeper_stop_loss_exit_projects_the_tenants_jupiter_fee() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b35-sweep-jup-{run}")).await;
    let other = org(&db, &format!("b35-sweep-jup-other-{run}")).await;

    let (world, jup_url) = jupiter_fee_world().await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    admit(&db, &store, tenant, runtime, generation, "b35-sweep-jup").await;

    let mut engine = build_on(
        &db,
        world.state.clone(),
        &world,
        tenant,
        runtime,
        generation,
    )
    .await;
    engine
        .bot_mut()
        .set_jupiter(solana_kit::jupiter::Jupiter::with_urls(
            jup_url.clone(),
            jup_url.clone(),
        ));
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = engine.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    let entry_rows = wait_for_projection(&db, tenant, 1).await;
    assert_eq!(
        entry_rows.len(),
        1,
        "the entry projects one fee: {entry_rows:?}"
    );
    let entry_intent = entry_rows[0].intent_id.clone().expect("entry intent");

    // The sweeper marks the graduated position via its OWN Jupiter client and
    // sells through `sell_via_jupiter`, projecting the exit fee (batch 34 seam,
    // now driven end to end by the background sweeper).
    arm_stop_loss(&world.state).await;
    let mut sweeper = engine.bot().exit_sweeper().await.expect("tenant sweeper");
    sweeper.set_jupiter(solana_kit::jupiter::Jupiter::with_urls(
        jup_url.clone(),
        jup_url,
    ));
    sweeper.sweep_once().await.expect("sweep");

    let rows = wait_for_projection(&db, tenant, 2).await;
    assert_eq!(
        rows.len(),
        2,
        "entry and sweeper exit each project one fee: {rows:?}"
    );
    let exit = rows
        .iter()
        .find(|r| r.intent_id.as_deref() != Some(entry_intent.as_str()))
        .unwrap_or_else(|| panic!("a distinct sweeper exit projection must exist: {rows:?}"));
    assert_eq!(exit.surface, "copy");
    assert_eq!(exit.mode, "paper");
    assert_eq!(exit.asset, "SOL");
    assert_eq!(
        exit.venue, "jupiter",
        "the Jupiter sweeper exit projects under the aggregator venue"
    );
    assert!(exit.fee_micros > 0, "the exit fee is positive: {exit:?}");
    let exit_intent = exit.intent_id.as_deref().expect("exit intent");
    assert_eq!(exit.charge_id, format!("copy-fee:{exit_intent}"));

    let frozen = sqlx::query(
        "SELECT fee_bps FROM public.platform_fee_intent_policy \
         WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(exit_intent)
    .fetch_optional(db.pool())
    .await
    .expect("frozen exit policy read");
    assert!(
        frozen.is_some(),
        "the sweeper exit's intent policy must be frozen"
    );
    assert!(projection_rows(&db, other).await.is_empty());
}

//! GAP (Part A A033, "post on confirm") — the DURABLE half of tenant copy
//! fill accounting (batch 27), against REAL PostgreSQL.
//!
//! # What this proves that the module suite cannot
//!
//! `module-copy/tests/tenant_fill_accounting.rs` proves the executor offers
//! its OWN fills to its sink and nobody else's. This suite proves where those
//! offers land: a factory-built tenant copy engine — the object production
//! builds, with the repository sink the factory installs — runs a REAL mirror
//! through the staged pipeline against the offline mock node, and the fill
//! appears in the acting organization's `trades` history: the row its own PnL
//! reconstruction replays.
//!
//! Before this batch that table stayed empty for tenant copy executions. The
//! engine booked the fill into the deployment-scoped operational book and the
//! deployment organization's ledger, and the tenant sink persisted only
//! outcomes and positions — so a tenant's positions carried realized PnL with
//! no fill history behind them.
//!
//! # What is proved
//!
//! 1. END TO END: one mirrored buy ⇒ exactly one `trades` row for tenant A,
//!    carrying the engine's own figures and the mirror's signature; tenant B
//!    sees nothing. The position and copy-event rows are still written.
//! 2. A replayed leader event does not double-book (pipeline dedup), and a
//!    direct re-append of the same fill is idempotent at the repository.
//! 3. A fill naming a position the acting tenant does not own is refused and
//!    books nothing.
//! 4. A trade id another organization already owns is a CONFLICT, never an
//!    overwrite: the other tenant's figures survive untouched.
//! 5. A sink built for another tenant refuses the fill before touching the
//!    database at all.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. Run with
//! `--test-threads=1`. Paper mode against a scripted mock node: no broadcast,
//! no credentials, no live venue. The global accounting ledger remains
//! deployment-scoped — this suite proves the TENANT's own history, not a
//! per-organization global ledger.

#[path = "../../module-copy/tests/common/mod.rs"]
mod copy_common;

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode, PositionSide, Trade, TradeSource, Venue};
use bot_core::tenant::{OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider};
use bot_core::trading_repository::copy::model::TenantLeader;
use bot_core::trading_repository::copy::{TenantCopyEventRepo, TenantCopyRead, TenantCopyWrite};
use bot_core::trading_repository::pagination::TenantPageRequest;
use bot_core::trading_repository::positions::{
    model::TenantTrade, TenantPositionWrite, TenantTradeRepo,
};
use bot_core::trading_repository::query_scope::TradingQueryScope;
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use chrono::Utc;
use copy_common::{copy_config, CopyWorld};
use module_copy::event::CopyStage;
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::TenantCopySink;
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

/// A REAL issued paper context on a SPECIFIC registered runtime.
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

/// A hermetic TENANT-CAPABLE risk oracle: a tenant-bound copy engine refuses
/// entries when its tenant-scoped risk reads are unavailable, so the harness
/// answers per-organization reads and refuses the deployment-wide ones. The
/// risk gates stay ACTIVE.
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

/// A core fill with real-shaped figures, for the sink-level refusals.
fn fill(id: &str, amount_in: f64) -> Trade {
    Trade {
        id: id.to_string(),
        ts: Utc::now(),
        source: TradeSource::Copy,
        venue: Venue::PumpFun,
        mode: ExecutionMode::Paper,
        side: PositionSide::Long,
        symbol: "11111111111111111111111111111111".to_string(),
        symbol_display: "HRN".to_string(),
        amount_in,
        amount_out: 1_000.0,
        quote_symbol: "SOL".to_string(),
        price: amount_in / 1_000.0,
        fee: 0.0,
        slippage_bps: 1_500,
        signature: Some(format!("sig-{id}")),
        position_id: None,
        note: Some("copy mirror".to_string()),
        latency_ms: Some(20),
    }
}

fn tenant_row(organization: OrganizationId, trade: &Trade) -> TenantTrade {
    TenantTrade {
        organization_id: organization,
        id: trade.id.clone(),
        ts: trade.ts,
        source: "copy".to_string(),
        venue: trade.venue.as_str().to_string(),
        mode: "paper".to_string(),
        side: "long".to_string(),
        symbol: trade.symbol.clone(),
        symbol_display: trade.symbol_display.clone(),
        amount_in: trade.amount_in,
        amount_out: trade.amount_out,
        quote_symbol: trade.quote_symbol.clone(),
        price: trade.price,
        fee: trade.fee,
        slippage_bps: trade.slippage_bps as i64,
        signature: trade.signature.clone(),
        position_id: trade.position_id.clone(),
        note: trade.note.clone(),
        latency_ms: trade.latency_ms.map(|v| v as i64),
    }
}

fn sink_for(db: &Arc<Database>, organization: OrganizationId) -> RepoCopySink {
    RepoCopySink::new(
        TenantCopyEventRepo::new(Arc::clone(db)),
        TenantPositionWrite::new(Arc::clone(db)),
        TenantTradeRepo::new(Arc::clone(db)),
        bot_core::trading_repository::copy::TenantCopyPolicyStore::new(Arc::clone(db)),
        TenantWriteScope::new(organization, "pg:test", WriteOrigin::Job).unwrap(),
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

#[tokio::test]
async fn a_tenant_executed_copy_fill_lands_in_the_acting_tenants_trade_history() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b27-fill-a-{run}")).await;
    let tenant_b = org(&db, &format!("b27-fill-b-{run}")).await;

    // The offline world: mock node, tradable pump token, paper config.
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));

    // The runtime and signer binding a production context requires.
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let store: Arc<dyn RuntimeStore> = Arc::new(PgRuntimeStore::new(Arc::clone(&db)));
    store
        .insert(&TenantRuntimeRecord::new_active(
            tenant_a,
            runtime,
            generation,
            "b27-copy-fill",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    // The engine production builds: factory, repository sink, live fence.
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
    assert_eq!(executor.tenant_context().organization_id(), tenant_a);

    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = executor.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(
        outcome.stage,
        CopyStage::Filled,
        "the tenant mirror must fill in paper mode: {outcome:?}"
    );
    let signature = outcome.signature.clone().expect("mirror signature");
    let position_id = outcome.position_id.clone().expect("mirror position");

    // THE ASSERTION THIS BATCH EXISTS FOR: the acting tenant's own history.
    let a_rows = rows(&db, tenant_a).await;
    assert_eq!(
        a_rows.len(),
        1,
        "one mirrored fill ⇒ exactly one tenant accounting row, got {a_rows:?}"
    );
    let row = &a_rows[0];
    assert_eq!(row.organization_id, tenant_a);
    assert_eq!(row.source, "copy");
    assert_eq!(row.side, "long");
    assert_eq!(row.signature.as_deref(), Some(signature.as_str()));
    assert!(
        row.amount_in > 0.0 && row.amount_out > 0.0 && row.price > 0.0,
        "the tenant's row carries the engine's figures: {row:?}"
    );

    // The figures are the operational book's, not a re-computation.
    let shared = world.state.trades(64).await;
    let booked = shared
        .iter()
        .find(|t| t.id == row.id)
        .unwrap_or_else(|| panic!("the tenant row must be the engine's own fill: {shared:?}"));
    assert_eq!(booked.amount_in, row.amount_in);
    assert_eq!(booked.amount_out, row.amount_out);
    assert_eq!(booked.price, row.price);

    // Tenant B sees nothing at all (no existence leak, no shared history).
    assert!(
        rows(&db, tenant_b).await.is_empty(),
        "another organization must not see this fill"
    );

    // The other two projections still happen: the position and the outcome.
    let position =
        bot_core::trading_repository::positions::TenantPositionRead::new(Arc::clone(&db))
            .get(&TradingQueryScope::new(tenant_a), &position_id)
            .await
            .expect("tenant position read");
    assert_eq!(
        position.id, position_id,
        "the mirror's position must be persisted for the acting tenant"
    );
    let events = TenantCopyRead::new(Arc::clone(&db))
        .events_for_leader(&TradingQueryScope::new(tenant_a), copy_common::LEADER, 10)
        .await
        .expect("tenant copy events read");
    assert_eq!(events.len(), 1, "the mirror outcome must be persisted once");

    // A replayed leader event is deduped by the pipeline: no second row.
    let replay = executor.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(
        replay.rejection.as_ref().map(|r| r.reason.as_str()),
        Some("DUPLICATE_EVENT"),
        "the same leader event must not mirror twice: {replay:?}"
    );
    assert_eq!(rows(&db, tenant_a).await.len(), 1);

    // And the repository itself is idempotent on the same fill (a restart or
    // a lagged stream re-offers it).
    let write_a = TenantWriteScope::new(tenant_a, "pg:test", WriteOrigin::Job).unwrap();
    TenantTradeRepo::new(Arc::clone(&db))
        .append(&write_a, row)
        .await
        .expect("re-offering an identical fill must be a no-op");
    assert_eq!(rows(&db, tenant_a).await.len(), 1);
}

#[tokio::test]
async fn a_fill_naming_a_position_the_tenant_does_not_own_books_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("b27-link-{run}")).await;
    let sink = sink_for(&db, tenant);
    let (funding, address) = loaded_wallet_with_address();
    let context = CopyTenantContext::adapt(issued_on(
        tenant,
        &address,
        RuntimeId::new(),
        RuntimeGeneration::first(),
    ))
    .expect("copy context");
    let _ = funding;

    let mut trade = fill(&format!("t-link-{run}"), 0.05);
    trade.position_id = Some(format!("p-not-owned-{run}"));
    let error = sink
        .record_fill(&context, &trade)
        .await
        .expect_err("a fill may only link the acting tenant's own position");
    assert!(
        error.to_string().contains("position"),
        "the refusal must name the missing position link: {error}"
    );
    assert!(rows(&db, tenant).await.is_empty(), "nothing may be booked");
}

#[tokio::test]
async fn a_trade_id_another_organization_owns_is_never_overwritten() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b27-id-a-{run}")).await;
    let tenant_b = org(&db, &format!("b27-id-b-{run}")).await;
    let id = format!("t-shared-id-{run}");

    // Tenant B owns this trade id, with its own figures.
    let owned = fill(&id, 1.0);
    let write_b = TenantWriteScope::new(tenant_b, "pg:test", WriteOrigin::Job).unwrap();
    TenantTradeRepo::new(Arc::clone(&db))
        .append(&write_b, &tenant_row(tenant_b, &owned))
        .await
        .expect("tenant B books its own fill");

    // Tenant A's sink is offered the SAME id with different figures. `trades.id`
    // is a GLOBAL primary key: this must be a conflict, not an overwrite.
    let sink_a = sink_for(&db, tenant_a);
    let (funding, address) = loaded_wallet_with_address();
    let _ = funding;
    let context_a = CopyTenantContext::adapt(issued_on(
        tenant_a,
        &address,
        RuntimeId::new(),
        RuntimeGeneration::first(),
    ))
    .expect("copy context");
    let error = sink_a
        .record_fill(&context_a, &fill(&id, 999.0))
        .await
        .expect_err("a foreign trade id must be refused");
    assert!(
        error.to_string().contains("trade_id") || error.to_string().contains("conflict"),
        "the refusal must be the id conflict: {error}"
    );

    let b_rows = rows(&db, tenant_b).await;
    assert_eq!(b_rows.len(), 1);
    assert_eq!(
        b_rows[0].amount_in, 1.0,
        "tenant B's figures must survive untouched: {:?}",
        b_rows[0]
    );
    assert!(rows(&db, tenant_a).await.is_empty());
}

#[tokio::test]
async fn a_sink_built_for_another_tenant_refuses_the_fill_before_the_database() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b27-scope-a-{run}")).await;
    let tenant_b = org(&db, &format!("b27-scope-b-{run}")).await;
    let sink_b = sink_for(&db, tenant_b);
    let (funding, address) = loaded_wallet_with_address();
    let _ = funding;
    let foreign = CopyTenantContext::adapt(issued_on(
        tenant_a,
        &address,
        RuntimeId::new(),
        RuntimeGeneration::first(),
    ))
    .expect("copy context");

    let error = sink_b
        .record_fill(&foreign, &fill(&format!("t-scope-{run}"), 0.05))
        .await
        .expect_err("a sink must refuse another tenant's context");
    assert!(
        error.to_string().contains("organization mismatch"),
        "the scope check must fire before any write: {error}"
    );
    assert!(rows(&db, tenant_a).await.is_empty());
    assert!(rows(&db, tenant_b).await.is_empty());
}

//! GAP (A033 residual, batch 29) — a RESTARTED tenant copy executor re-books
//! its OWN entry fills into the acting organization's durable trade history,
//! against REAL PostgreSQL.
//!
//! Batch 27 proved the durable fill write; batch 29 closes the restart gap:
//! an ENTRY fill is booked before the position exists (`position_id: None`),
//! owned only by the mirror signature. A restart that claims only positions
//! from the link journal re-projects exits but drops the executor's own entry
//! fills. The projection now re-seeds the mirror signature from the position
//! book, so the reconcile pass re-attributes them.
//!
//! # What is proved
//!
//! 1. END TO END: a factory-built engine mirrors with a no-op sink (the fill
//!    lands in the operational book + global ledger + link journal, but NO
//!    tenant row — the crash window). A second factory-built engine over the
//!    SAME state and journal, with the real repository sink, re-books the
//!    entry fill into the acting tenant's `trades`; another org sees nothing.
//! 2. A DIFFERENT tenant restarting over the same shared state with its own
//!    empty journal books nothing.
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
use module_copy::recovery::MemoryCopyStore;
use module_copy::tenant_executor::{NullCopySink, TenantCopyExecutor};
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

fn sink_for(db: &Arc<Database>, organization: OrganizationId) -> RepoCopySink {
    RepoCopySink::new(
        bot_core::trading_repository::copy::TenantCopyEventRepo::new(Arc::clone(db)),
        bot_core::trading_repository::positions::TenantPositionWrite::new(Arc::clone(db)),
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

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Poll until the tenant's trade history reaches `want` rows (the projection
/// is a spawned task doing real PG writes), or panic after a bounded wait.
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

/// Build a factory engine, then bind the (shared) journal and the given sink.
/// The store is attached BEFORE the sink so the projection seeds from it.
async fn build_with_store(
    db: &Arc<Database>,
    world: &CopyWorld,
    organization: OrganizationId,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
    store: Arc<MemoryCopyStore>,
    sink: Arc<dyn module_copy::tenant_executor::TenantCopySink>,
) -> TenantCopyExecutor {
    let (funding, address) = loaded_wallet_with_address();
    let factory = TenantModuleFactory::new(Arc::clone(db));
    let executor = factory
        .build_copy(
            world.state.clone(),
            copy_common::mock_rpc(&world.url),
            Arc::new(funding),
            None,
            issued_on(organization, &address, runtime, generation),
        )
        .await
        .expect("factory copy engine");
    executor.with_copy_store(store).with_copy_sink(sink)
}

#[tokio::test]
async fn a_restarted_executor_rebooks_its_entry_fill_into_tenant_history() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b29-restart-a-{run}")).await;
    let tenant_b = org(&db, &format!("b29-restart-b-{run}")).await;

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
            "b29-copy-restart",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    let journal = Arc::new(MemoryCopyStore::new());

    // The first engine mirrors with a NO-OP sink: the fill lands in the
    // operational book + global ledger + link journal, but no tenant row is
    // written. This is the crash window between broadcast and tenant write.
    let mut a = build_with_store(
        &db,
        &world,
        tenant_a,
        runtime,
        generation,
        journal.clone(),
        Arc::new(NullCopySink),
    )
    .await;
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = a.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    let entry_signature = outcome.signature.clone().expect("the mirror's signature");
    settle().await;
    assert!(
        rows(&db, tenant_a).await.is_empty(),
        "the crash window must leave the tenant's trade history empty"
    );
    drop(a);

    // The restart: a SECOND factory engine over the SAME state and journal,
    // now with the real repository sink. It must re-book the entry fill.
    let _b = build_with_store(
        &db,
        &world,
        tenant_a,
        runtime,
        generation,
        journal.clone(),
        Arc::new(sink_for(&db, tenant_a)),
    )
    .await;
    let booked = wait_for_rows(&db, tenant_a, 1).await;
    assert_eq!(
        booked.len(),
        1,
        "the restarted engine must re-book its own entry fill: {booked:?}"
    );
    assert_eq!(
        booked[0].signature.as_deref(),
        Some(entry_signature.as_str()),
        "the re-booked row carries the mirror signature that owns it"
    );
    assert!(
        booked[0].amount_in > 0.0 && booked[0].amount_out > 0.0 && booked[0].price > 0.0,
        "the re-booked row carries the engine's figures: {:?}",
        booked[0]
    );
    assert!(
        rows(&db, tenant_b).await.is_empty(),
        "another organization must not see this fill"
    );
}

#[tokio::test]
async fn a_different_tenant_restarting_over_shared_state_books_nothing() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b29-x-a-{run}")).await;
    let tenant_b = org(&db, &format!("b29-x-b-{run}")).await;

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
            "b29-copy-x",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    let journal_a = Arc::new(MemoryCopyStore::new());
    let mut a = build_with_store(
        &db,
        &world,
        tenant_a,
        runtime,
        generation,
        journal_a,
        Arc::new(NullCopySink),
    )
    .await;
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    assert_eq!(
        a.process_trade(&buy, "pg-feed", &cfg).await.stage,
        CopyStage::Filled
    );
    settle().await;
    drop(a);

    // Tenant B restarts over the SAME shared state but with its OWN empty
    // journal: it claims no signature, so A's entry fill is never re-booked
    // under B's organization.
    let runtime_b = RuntimeId::new();
    store
        .insert(&TenantRuntimeRecord::new_active(
            tenant_b,
            runtime_b,
            generation,
            "b29-copy-x-b",
            Utc::now(),
        ))
        .await
        .expect("register B's runtime");
    bind_signer(&db, tenant_b, "pg-key").await;
    let _b = build_with_store(
        &db,
        &world,
        tenant_b,
        runtime_b,
        generation,
        Arc::new(MemoryCopyStore::new()),
        Arc::new(sink_for(&db, tenant_b)),
    )
    .await;
    settle().await;
    assert!(
        rows(&db, tenant_b).await.is_empty(),
        "a different tenant must not re-book A's entry fill"
    );
}

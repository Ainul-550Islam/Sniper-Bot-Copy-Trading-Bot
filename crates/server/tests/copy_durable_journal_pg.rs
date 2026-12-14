//! GAP (copy crash-restart residual, batch 30) — the tenant copy journal is
//! DURABLE in PostgreSQL, bound by the factory itself, so a restarted engine
//! re-seeds ownership from the database rather than from a shared in-process
//! store.
//!
//! Batch 29 proved the entry-fill re-seeding GIVEN a journal, but the factory
//! never attached a durable `CopyStore`: production fell back to the
//! in-process `MemoryCopyStore`, so a real restart lost the link journal and
//! the re-seeding had nothing to read. Batch 30 binds `TenantCopyStore` (the
//! tenant-scoped PostgreSQL journal) in `build_copy`.
//!
//! # What is proved (no shared in-memory store anywhere)
//!
//! 1. a factory-built engine persists its link journal to `copy_links` under
//!    the acting organization (and another organization sees no row);
//! 2. END TO END: a factory engine mirrors with a no-op sink (the crash
//!    window — the link is durable but no tenant trade row exists); a SECOND,
//!    fresh factory engine re-seeds from the PostgreSQL journal and re-books
//!    the entry fill into the acting tenant's `trades`;
//! 3. a DIFFERENT tenant's fresh factory engine re-books nothing from another
//!    tenant's journal.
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
use module_copy::tenant_executor::NullCopySink;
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

/// Build a factory engine. The factory itself binds the durable PostgreSQL
/// journal AND the repository sink — NO in-memory store is shared or passed.
async fn build(
    db: &Arc<Database>,
    world: &CopyWorld,
    organization: OrganizationId,
    runtime: RuntimeId,
    generation: RuntimeGeneration,
) -> module_copy::tenant_executor::TenantCopyExecutor {
    let (funding, address) = loaded_wallet_with_address();
    let factory = TenantModuleFactory::new(Arc::clone(db));
    factory
        .build_copy(
            world.state.clone(),
            copy_common::mock_rpc(&world.url),
            Arc::new(funding),
            None,
            issued_on(organization, &address, runtime, generation),
        )
        .await
        .expect("factory copy engine")
}

#[tokio::test]
async fn a_factory_engine_persists_its_link_journal_to_postgres() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b30-durable-a-{run}")).await;
    let tenant_b = org(&db, &format!("b30-durable-b-{run}")).await;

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
            "b30-copy-durable",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    // Swap the factory's sink for a no-op so the mirror writes the journal
    // but no tenant trade row: this isolates the JOURNAL durability proof.
    let mut a = build(&db, &world, tenant_a, runtime, generation)
        .await
        .with_copy_sink(Arc::new(NullCopySink));
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    let outcome = a.process_trade(&buy, "pg-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    settle().await;

    // The link is durable in PostgreSQL under the acting organization.
    let links = link_rows(&db, tenant_a).await;
    assert_eq!(
        links.len(),
        1,
        "the factory engine must persist its link journal to PostgreSQL: {links:?}"
    );
    assert_eq!(links[0].organization_id, tenant_a);
    assert_eq!(
        links[0].entry_signature, buy.signature,
        "the link records the LEADER's entry signature"
    );
    assert!(
        link_rows(&db, tenant_b).await.is_empty(),
        "another organization must not see this link"
    );
    assert!(
        rows(&db, tenant_a).await.is_empty(),
        "the no-op sink means no tenant trade row yet (the crash window)"
    );
}

#[tokio::test]
async fn a_restarted_factory_engine_rebooks_its_entry_fill_from_the_durable_journal() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b30-restart-a-{run}")).await;
    let tenant_b = org(&db, &format!("b30-restart-b-{run}")).await;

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
            "b30-copy-restart",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    // The first engine mirrors with a NO-OP sink: the fill lands in the
    // operational book + global ledger + the DURABLE PostgreSQL link journal,
    // but no tenant trade row is written. This is the crash window.
    let mut a = build(&db, &world, tenant_a, runtime, generation)
        .await
        .with_copy_sink(Arc::new(NullCopySink));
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

    // The restart: a SECOND, fresh factory engine. NO in-memory store is
    // shared — the factory binds the same PostgreSQL journal, and the
    // projection re-seeds ownership from it and re-books the entry fill.
    let _b = build(&db, &world, tenant_a, runtime, generation).await;
    let booked = wait_for_rows(&db, tenant_a, 1).await;
    assert_eq!(
        booked.len(),
        1,
        "the restarted engine must re-book its entry fill from the durable journal: {booked:?}"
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
async fn a_different_tenants_factory_engine_rebooks_nothing_from_another_tenants_journal() {
    let Some(db) = setup().await else {
        println!("NOT_RUN: POSTGRES_URL is not set");
        return;
    };
    let run = run_id();
    let tenant_a = org(&db, &format!("b30-x-a-{run}")).await;
    let tenant_b = org(&db, &format!("b30-x-b-{run}")).await;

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
            "b30-copy-x",
            Utc::now(),
        ))
        .await
        .expect("register the live runtime");
    bind_signer(&db, tenant_a, "pg-key").await;
    seed_leader(&db, tenant_a, copy_common::LEADER).await;

    let mut a = build(&db, &world, tenant_a, runtime, generation)
        .await
        .with_copy_sink(Arc::new(NullCopySink));
    let cfg = world.state.config_snapshot().await;
    let buy = copy_common::leader_buy(copy_common::LEADER, world.mint, 1, 0.5);
    assert_eq!(
        a.process_trade(&buy, "pg-feed", &cfg).await.stage,
        CopyStage::Filled
    );
    settle().await;
    drop(a);

    // Tenant B's fresh factory engine reads its OWN PostgreSQL journal
    // (empty): it claims no signature, so A's entry fill is never re-booked
    // under B's organization.
    let runtime_b = RuntimeId::new();
    store
        .insert(&TenantRuntimeRecord::new_active(
            tenant_b,
            runtime_b,
            generation,
            "b30-copy-x-b",
            Utc::now(),
        ))
        .await
        .expect("register B's runtime");
    bind_signer(&db, tenant_b, "pg-key").await;
    let _b = build(&db, &world, tenant_b, runtime_b, generation).await;
    settle().await;
    assert!(
        rows(&db, tenant_b).await.is_empty(),
        "a different tenant must not re-book A's entry fill from A's journal"
    );
    assert!(
        link_rows(&db, tenant_b).await.is_empty(),
        "a different tenant's journal stays empty"
    );
}

//! GAP (A033 residual, batch 29) — a RESTARTED tenant copy executor re-books
//! its OWN entry fills, and only its own.
//!
//! # The defect this closes
//!
//! Batch 27 made the tenant sink owe an accounting row per owned fill and
//! seeded position ownership from the tenant-scoped link journal at startup.
//! But an ENTRY fill is booked BEFORE the position exists: its trade row
//! carries `position_id: None` and is owned only by the mirror signature.
//! Claiming the position alone let a restart re-project exits while silently
//! dropping the executor's own entry fills — precisely the fills most likely
//! to be in flight when the process stopped between the broadcast and the
//! tenant write. The tenant's entry-fill accounting was lost on restart.
//!
//! # What is proved here
//!
//! Real issued tenant contexts, the real staged pipeline against the scripted
//! mock node, paper mode. A first executor mirrors with a no-op sink (the fill
//! lands in the operational book and the link journal, but no tenant row is
//! written — the crash window). A SECOND, fresh executor over the SAME state
//! and journal is the restart:
//!
//! 1. it re-books its own entry fill, attributed to the bound organization and
//!    carrying the mirror signature;
//! 2. a DIFFERENT tenant restarting over the same shared state books nothing
//!    (its own journal is empty, so it claims no signature);
//! 3. re-attaching a sink does not re-offer an already-booked fill.
//!
//! Hermetic: mock node, paper mode, no credentials, no database, no broadcast.
//! The durable write itself is proved by batch 27's PostgreSQL suite; the
//! restart re-attribution is also proved end to end against real PostgreSQL in
//! `crates/server/tests/copy_entry_fill_restart_pg.rs`.

mod common;

use std::sync::{Arc, Mutex};

use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode, Trade};
use bot_core::tenant::{
    OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider, TenantSignerRef, TenantWalletRef,
};
use chrono::Utc;
use common::{copy_config, CopyWorld};
use module_copy::event::{CopyOutcome, CopyStage, LeaderTradeEvent};
use module_copy::policy_snapshot::CopyPolicySnapshot;
use module_copy::recovery::{CopyStore, MemoryCopyStore};
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::{NullCopySink, TenantCopyExecutor, TenantCopySink};
use solana_kit::tokens::Wallet;

/// A sink that records the fills it is offered (org, trade id, signature).
#[derive(Default)]
struct RestartSink {
    fills: Mutex<Vec<(OrganizationId, String, Option<String>)>>,
}

impl RestartSink {
    fn fills(&self) -> Vec<(OrganizationId, String, Option<String>)> {
        self.fills.lock().expect("sink lock").clone()
    }
}

#[async_trait::async_trait]
impl TenantCopySink for RestartSink {
    async fn record_outcome(
        &self,
        _context: &CopyTenantContext,
        _event: &LeaderTradeEvent,
        _outcome: &CopyOutcome,
    ) -> bot_core::BotResult<()> {
        Ok(())
    }

    async fn record_fill(
        &self,
        context: &CopyTenantContext,
        trade: &Trade,
    ) -> bot_core::BotResult<()> {
        self.fills.lock().expect("sink lock").push((
            context.organization_id(),
            trade.id.clone(),
            trade.signature.clone(),
        ));
        Ok(())
    }

    async fn record_policy(
        &self,
        _context: &CopyTenantContext,
        _event_id: &str,
        _snapshot: &CopyPolicySnapshot,
    ) -> bot_core::BotResult<()> {
        Ok(())
    }
}

/// A hermetic TENANT-CAPABLE risk oracle (a tenant-bound engine refuses
/// entries when its tenant-scoped reads are unavailable).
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

fn loaded_wallet() -> Wallet {
    let kp = solana_sdk::signature::Keypair::new();
    let b58 = bs58::encode(kp.to_bytes()).into_string();
    Wallet::load(&b58).expect("wallet must load from a fresh keypair")
}

fn issued(org: OrganizationId, address: &str) -> TenantExecutionContext {
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let scope = bot_core::execution::ExecutionScope::new(
        org,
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
        org,
        runtime,
        generation,
        BotModule::Copy,
        ExecutionMode::Paper,
        authority,
        TenantWalletRef::new(org, address).expect("wallet ref"),
        TenantSignerRef::new(org, SignerProvider::Local, "copy-key").expect("signer ref"),
        ExecutionTrace::for_request(),
    )
    .expect("issued context")
}

/// Build a tenant executor bound to a (shared) journal and sink. The store is
/// attached BEFORE the sink so the projection pump seeds from it.
async fn tenant_with_store(
    world: &CopyWorld,
    org: OrganizationId,
    sink: Arc<dyn TenantCopySink>,
    store: Arc<MemoryCopyStore>,
) -> TenantCopyExecutor {
    let wallet = Arc::new(loaded_wallet());
    let address = wallet.pubkey.to_string();
    let executor = TenantCopyExecutor::new(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet,
        None,
        issued(org, &address),
    )
    .await
    .expect("tenant executor");
    executor.with_copy_store(store).with_copy_sink(sink)
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_restarted_executor_rebooks_its_own_entry_fill() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let store = Arc::new(MemoryCopyStore::new());

    // The first executor mirrors, but its sink is a no-op: the fill lands in
    // the operational book and the link journal, yet no tenant row is written.
    // This is the crash window between the broadcast and the tenant write.
    let mut a = tenant_with_store(&world, org, Arc::new(NullCopySink), store.clone()).await;
    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    let outcome = a.process_trade(&buy, "test-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    let entry_signature = outcome.signature.clone().expect("the mirror's signature");
    settle().await;
    assert_eq!(
        store.open_links().await.expect("journal readable").len(),
        1,
        "the entry link is journaled before the crash"
    );
    drop(a);

    // The restart: a FRESH executor (fresh ownership book) over the SAME state
    // and journal, now with a sink that records what it is offered.
    let sink = Arc::new(RestartSink::default());
    let _b = tenant_with_store(&world, org, sink.clone(), store.clone()).await;
    settle().await;

    let fills = sink.fills();
    assert_eq!(
        fills.len(),
        1,
        "the restarted executor must re-book its own entry fill: {fills:?}"
    );
    assert_eq!(fills[0].0, org, "re-booked FOR the bound organization");
    assert_eq!(
        fills[0].2.as_deref(),
        Some(entry_signature.as_str()),
        "the re-booked fill carries the mirror signature that owns it"
    );
}

#[tokio::test]
async fn a_different_tenant_restarting_over_shared_state_books_nothing() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let store_a = Arc::new(MemoryCopyStore::new());

    let mut a = tenant_with_store(&world, org_a, Arc::new(NullCopySink), store_a.clone()).await;
    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    assert_eq!(
        a.process_trade(&buy, "test-feed", &cfg).await.stage,
        CopyStage::Filled
    );
    settle().await;
    drop(a);

    // Tenant B restarts over the SAME shared state but with its OWN (empty)
    // journal: it claims no position and no signature, so A's entry fill —
    // still in the shared operational book — is never offered to B's sink.
    let store_b = Arc::new(MemoryCopyStore::new());
    let sink_b = Arc::new(RestartSink::default());
    let _b = tenant_with_store(&world, org_b, sink_b.clone(), store_b).await;
    settle().await;
    assert!(
        sink_b.fills().is_empty(),
        "a different tenant must not re-book A's entry fill: {:?}",
        sink_b.fills()
    );
}

#[tokio::test]
async fn reattaching_a_sink_does_not_reoffer_an_already_booked_fill() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let store = Arc::new(MemoryCopyStore::new());

    let mut a = tenant_with_store(&world, org, Arc::new(NullCopySink), store.clone()).await;
    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    assert_eq!(
        a.process_trade(&buy, "test-feed", &cfg).await.stage,
        CopyStage::Filled
    );
    settle().await;
    drop(a);

    let sink = Arc::new(RestartSink::default());
    let b = tenant_with_store(&world, org, sink.clone(), store.clone()).await;
    settle().await;
    assert_eq!(
        sink.fills().len(),
        1,
        "the restart books the entry fill once"
    );

    // Re-attach a fresh sink to the SAME executor: the ownership book already
    // marked the fill projected, so the reconcile pass does not offer it again.
    let sink_again = Arc::new(RestartSink::default());
    let _b = b.with_copy_sink(sink_again.clone());
    settle().await;
    assert!(
        sink_again.fills().is_empty(),
        "an already-booked fill is not re-offered: {:?}",
        sink_again.fills()
    );
}

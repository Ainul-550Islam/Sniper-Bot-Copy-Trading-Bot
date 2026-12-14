//! A045 — two tenants sharing ONE position-bearing `AppState`: each copy
//! executor may project only the positions IT opened (gap #22).
//!
//! # The hazard
//!
//! The core `Position` carries no tenant identity. A tenant copy executor's
//! projection pump used to forward EVERY `source == Copy` position it saw on
//! the shared state to its own sink, and the production sink checks the
//! supplied CONTEXT against its own write scope — which says nothing about
//! where the position came from. Two tenants on one state therefore projected
//! one book under both organizations: a position opened by tenant A appeared
//! in tenant B's durable book, and B's risk/accounting read it as its own.
//!
//! # What is proved here
//!
//! Both executors run against the SAME `AppState` and the SAME mock node, with
//! real issued tenant contexts and real funding wallets:
//!
//! 1. A's mirror reaches A's sink and NEVER B's.
//! 2. B's mirror reaches B's sink and never A's — including for the SAME mint,
//!    where a source-only filter cannot tell the two apart.
//! 3. A background position update (the exit sweeper path, which does not go
//!    through `process_trade`) is still attributed correctly.
//! 4. A position that neither executor opened is projected by NEITHER, even
//!    though it is a `Copy` position sitting in the shared book.
//! 5. The reconcile snapshot taken when a sink is attached obeys the same
//!    rule: attaching B's sink to a state that already holds A's book does not
//!    copy A's book into B.
//!
//! # What is still shared (and is asserted as such)
//!
//! The OPERATIONAL position book is shared too, so B's entry policy sees A's
//! open position in the same mint and refuses to mirror it again
//! (`AlreadyMirroring`). That coupling is a separate limitation and is pinned
//! down here rather than hidden: fixing projection ownership does not make a
//! shared position-bearing state a supported deployment shape.
//!
//! Hermetic: mock node, paper mode, no credentials, no database, no broadcast.
//! This is ownership proof at the projection boundary, not a demonstration
//! that a shared state is a recommended deployment shape.

mod common;

use std::sync::{Arc, Mutex};

use bot_core::events::AppEvent;
use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode, Position, TradeSource, Venue};
use bot_core::tenant::{
    OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider, TenantSignerRef, TenantWalletRef,
};
use chrono::Utc;
use common::{copy_config, CopyWorld};
use module_copy::event::{CopyOutcome, LeaderTradeEvent};
use module_copy::recovery::CopyStore;
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::{TenantCopyExecutor, TenantCopySink};
use solana_kit::tokens::Wallet;

/// A sink that records `(organization, position id)` for every projection it
/// is offered, so cross-attribution is visible rather than inferred.
#[derive(Default)]
struct RecordingSink {
    positions: Mutex<Vec<(OrganizationId, String)>>,
    outcomes: Mutex<Vec<OrganizationId>>,
}

impl RecordingSink {
    fn ids(&self) -> Vec<String> {
        self.positions
            .lock()
            .expect("sink lock")
            .iter()
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn orgs(&self) -> Vec<OrganizationId> {
        self.positions
            .lock()
            .expect("sink lock")
            .iter()
            .map(|(org, _)| *org)
            .collect()
    }
}

#[async_trait::async_trait]
impl TenantCopySink for RecordingSink {
    async fn record_outcome(
        &self,
        context: &CopyTenantContext,
        _event: &LeaderTradeEvent,
        _outcome: &CopyOutcome,
    ) -> bot_core::BotResult<()> {
        self.outcomes
            .lock()
            .expect("sink lock")
            .push(context.organization_id());
        Ok(())
    }

    async fn record_fill(
        &self,
        _context: &CopyTenantContext,
        _trade: &bot_core::models::Trade,
    ) -> bot_core::BotResult<()> {
        Ok(())
    }

    async fn record_policy(
        &self,
        _context: &CopyTenantContext,
        _event_id: &str,
        _snapshot: &module_copy::policy_snapshot::CopyPolicySnapshot,
    ) -> bot_core::BotResult<()> {
        Ok(())
    }

    async fn record_position(
        &self,
        context: &CopyTenantContext,
        position: &Position,
    ) -> bot_core::BotResult<()> {
        self.positions
            .lock()
            .expect("sink lock")
            .push((context.organization_id(), position.id.clone()));
        Ok(())
    }
}

/// A hermetic TENANT-CAPABLE risk oracle.
///
/// A tenant-bound risk engine refuses entries when its tenant-scoped reads
/// are unavailable — correctly, and it is why a naive harness cannot mirror
/// at all. This oracle answers per-tenant reads with an empty book and
/// refuses the deployment-wide ones, so the daily-loss and capacity gates
/// stay ACTIVE and every answer is scoped to the asking organization.
#[derive(Debug, Default)]
struct TenantOracle {
    asked: Mutex<Vec<OrganizationId>>,
}

#[async_trait::async_trait]
impl bot_core::risk::GlobalRiskOracle for TenantOracle {
    async fn count_open(&self, _module: BotModule) -> Option<usize> {
        None // a tenant-bound engine must never use the deployment read
    }

    async fn realized_today(&self) -> Option<f64> {
        None
    }

    async fn count_open_for(
        &self,
        organization: Option<OrganizationId>,
        _module: BotModule,
    ) -> Option<usize> {
        let org = organization?;
        self.asked.lock().expect("oracle lock").push(org);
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

/// A REAL issued paper context for `org`, bound to `address`.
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

/// One tenant's executor over the SHARED state and node.
async fn tenant_on(
    world: &CopyWorld,
    org: OrganizationId,
    sink: Arc<RecordingSink>,
    store: Option<Arc<dyn module_copy::recovery::CopyStore>>,
) -> TenantCopyExecutor {
    let wallet = Arc::new(loaded_wallet());
    let address = wallet.pubkey.to_string();
    let mut executor = TenantCopyExecutor::new(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet,
        None,
        issued(org, &address),
    )
    .await
    .expect("tenant executor");
    if let Some(store) = store {
        executor = executor.with_copy_store(store);
    }
    executor.with_copy_sink(sink)
}

/// Wait until `sink` has been offered at least `n` projections, or fail with
/// what it actually holds. The pump is a spawned task, so the assertion has
/// to wait for it rather than race it.
async fn wait_for_projections(sink: &RecordingSink, n: usize) {
    for _ in 0..400 {
        if sink.ids().len() >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "expected at least {n} projections, sink holds {:?}",
        sink.ids()
    );
}

/// Give the pumps a chance to (wrongly) project something, then assert they
/// did not. A short settle is the only way to observe an ABSENCE.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// A leader buy for `leader` in `mint`, built through the shared helpers so
/// the trade identity is the production one. `process_trade` takes the raw
/// wallet trade and lifts it into an event itself.
fn buy_for(
    leader: &str,
    mint: solana_sdk::pubkey::Pubkey,
    tag: u8,
) -> bot_core::models::WalletTrade {
    common::leader_buy(leader, mint, tag, 0.5)
}

#[tokio::test]
async fn a_tenants_mirror_is_never_projected_into_anothers_book() {
    let mut world = CopyWorld::new(copy_config()).await;
    let oracle = Arc::new(TenantOracle::default());
    world.state.attach_risk_oracle(oracle.clone());
    // Both tenants follow the same leader and the same mint: only ownership
    // can separate their books.
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let sink_a = Arc::new(RecordingSink::default());
    let sink_b = Arc::new(RecordingSink::default());
    let mut a = tenant_on(&world, org_a, sink_a.clone(), None).await;
    let mut b = tenant_on(&world, org_b, sink_b.clone(), None).await;

    let cfg = world.state.config_snapshot().await;
    let event = buy_for(common::LEADER, world.mint, 1);
    let outcome_a = a.process_trade(&event, "test-feed", &cfg).await;
    let pos_a = outcome_a
        .position_id
        .clone()
        .unwrap_or_else(|| panic!("A's mirror must open a position, got {outcome_a:?}"));

    wait_for_projections(&sink_a, 1).await;
    settle().await;
    assert!(
        sink_a.ids().contains(&pos_a),
        "A's own position must reach A's sink: {:?}",
        sink_a.ids()
    );
    assert!(
        sink_a.orgs().iter().all(|org| *org == org_a),
        "A's sink must only ever be asked to write for A"
    );
    assert!(
        sink_b.ids().is_empty(),
        "A's position must NOT be projected into B's book, got {:?}",
        sink_b.ids()
    );

    // The OPERATIONAL book is still shared, and that is a separate, documented
    // coupling: B's entry policy sees A's open position in the same mint and
    // refuses to mirror it again. This harness pins that behaviour down
    // rather than pretending it is isolated — the projection fix does not
    // make a shared position book a supported deployment shape.
    let same_mint = buy_for(common::LEADER, world.mint, 2);
    let refused = b.process_trade(&same_mint, "test-feed", &cfg).await;
    assert!(
        refused.position_id.is_none(),
        "the shared operational book still refuses a second mirror of the same \
         mint; if this ever changes, the coupling has been fixed and this \
         assertion should be updated: {refused:?}"
    );
    assert!(
        sink_b.ids().is_empty(),
        "a refused mirror must project nothing at all"
    );

    // B mirrors a DIFFERENT mint. Its position is its own row, and only its
    // own sink may see it.
    let mint_b = world.new_token();
    let event_b = buy_for(common::LEADER, mint_b, 3);
    let outcome_b = b.process_trade(&event_b, "test-feed", &cfg).await;
    let pos_b = outcome_b
        .position_id
        .clone()
        .unwrap_or_else(|| panic!("B's mirror must open its own position, got {outcome_b:?}"));
    assert_ne!(pos_a, pos_b, "the two tenants own distinct positions");

    wait_for_projections(&sink_b, 1).await;
    settle().await;
    assert!(sink_b.ids().contains(&pos_b));
    assert!(
        sink_b.orgs().iter().all(|org| *org == org_b),
        "B's sink must only ever be asked to write for B"
    );
    assert!(
        !sink_b.ids().contains(&pos_a),
        "A's position must still be absent from B's book: {:?}",
        sink_b.ids()
    );
    assert!(
        !sink_a.ids().contains(&pos_b),
        "B's position must be absent from A's book: {:?}",
        sink_a.ids()
    );

    // The shared state really does hold BOTH positions — the isolation is
    // ownership, not an accidentally empty book.
    let all = world.state.all_positions().await;
    assert!(all.iter().any(|p| p.id == pos_a));
    assert!(all.iter().any(|p| p.id == pos_b));

    // A background update to A's position (the exit sweeper path, which does
    // not go through process_trade) is still attributed to A alone.
    let mut updated = world
        .state
        .position(&pos_a)
        .await
        .expect("A's position in shared state");
    updated.last_mark *= 2.0;
    world.state.upsert_position(updated.clone()).await;
    world.state.events.publish(AppEvent::PositionUpdate {
        ts: Utc::now(),
        position: Box::new(updated),
    });
    let before = sink_a.ids().len();
    wait_for_projections(&sink_a, before + 1).await;
    settle().await;
    assert!(
        !sink_b.ids().contains(&pos_a),
        "a background update must not leak A's position into B either"
    );
    let _ = &mut world;
}

#[tokio::test]
async fn a_position_neither_executor_opened_is_projected_by_neither() {
    let world = CopyWorld::new(copy_config()).await;
    let oracle = Arc::new(TenantOracle::default());
    world.state.attach_risk_oracle(oracle.clone());
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let sink_a = Arc::new(RecordingSink::default());
    let sink_b = Arc::new(RecordingSink::default());

    // A foreign Copy position already sits in the shared book BEFORE either
    // sink is attached: this is the reconcile-snapshot path, which used to
    // hand every Copy position to whichever tenant attached a sink first.
    let foreign = Position::new(
        "foreign-copy-position".into(),
        TradeSource::Copy,
        Venue::Paper,
        ExecutionMode::Paper,
        world.mint.to_string(),
        "TOKEN".into(),
        "SOL".into(),
    );
    world.state.upsert_position(foreign.clone()).await;

    let _a = tenant_on(&world, org_a, sink_a.clone(), None).await;
    let _b = tenant_on(&world, org_b, sink_b.clone(), None).await;
    settle().await;
    assert!(
        sink_a.ids().is_empty(),
        "the reconcile snapshot must not adopt an unowned position: {:?}",
        sink_a.ids()
    );
    assert!(
        sink_b.ids().is_empty(),
        "the reconcile snapshot must not adopt an unowned position: {:?}",
        sink_b.ids()
    );

    // Nor does a live update of it.
    world.state.upsert_position(foreign.clone()).await;
    world.state.events.publish(AppEvent::PositionUpdate {
        ts: Utc::now(),
        position: Box::new(foreign.clone()),
    });
    world.state.events.publish(AppEvent::PositionClosed {
        ts: Utc::now(),
        position: Box::new(foreign),
        pnl: 0.0,
        pnl_pct: 0.0,
        reason: "test".into(),
    });
    settle().await;
    assert!(sink_a.ids().is_empty(), "{:?}", sink_a.ids());
    assert!(sink_b.ids().is_empty(), "{:?}", sink_b.ids());
}

#[tokio::test]
async fn attaching_a_second_tenant_sink_does_not_adopt_the_first_tenants_book() {
    let mut world = CopyWorld::new(copy_config()).await;
    let oracle = Arc::new(TenantOracle::default());
    world.state.attach_risk_oracle(oracle.clone());
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let sink_a = Arc::new(RecordingSink::default());
    let mut a = tenant_on(&world, org_a, sink_a.clone(), None).await;

    let cfg = world.state.config_snapshot().await;
    let event = buy_for(common::LEADER, world.mint, 7);
    let outcome = a.process_trade(&event, "test-feed", &cfg).await;
    let pos_a = outcome.position_id.expect("A's position");
    wait_for_projections(&sink_a, 1).await;

    // B joins LATER, when A's book is already in the shared state. Its
    // reconcile snapshot must not adopt A's position.
    let sink_b = Arc::new(RecordingSink::default());
    let _b = tenant_on(&world, org_b, sink_b.clone(), None).await;
    settle().await;
    assert!(
        sink_b.ids().is_empty(),
        "a late-joining tenant must not inherit the resident book: {:?}",
        sink_b.ids()
    );
    assert!(sink_a.ids().contains(&pos_a));

    // A further update to A's position still goes only to A.
    let updated = world.state.position(&pos_a).await.expect("position");
    world.state.upsert_position(updated.clone()).await;
    world.state.events.publish(AppEvent::PositionUpdate {
        ts: Utc::now(),
        position: Box::new(updated),
    });
    let before = sink_a.ids().len();
    wait_for_projections(&sink_a, before + 1).await;
    settle().await;
    assert!(sink_b.ids().is_empty(), "{:?}", sink_b.ids());
    let _ = &mut world;
}

/// A restart must still be able to re-project the positions THIS bot opened:
/// ownership is seeded from the tenant-scoped link journal, not guessed from
/// the shared book. The seed is deliberately narrow — another tenant's links
/// live in another store.
#[tokio::test]
async fn ownership_survives_a_restart_through_the_tenant_link_journal() {
    let mut world = CopyWorld::new(copy_config()).await;
    let oracle = Arc::new(TenantOracle::default());
    world.state.attach_risk_oracle(oracle.clone());
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let store = Arc::new(module_copy::recovery::MemoryCopyStore::default());

    let sink_a = Arc::new(RecordingSink::default());
    let mut a = tenant_on(&world, org_a, sink_a.clone(), Some(store.clone())).await;
    let cfg = world.state.config_snapshot().await;
    let event = buy_for(common::LEADER, world.mint, 11);
    let outcome = a.process_trade(&event, "test-feed", &cfg).await;
    let pos_a = outcome.position_id.expect("A's position");
    wait_for_projections(&sink_a, 1).await;

    // The mirror journaled a link for its own position in A's store.
    let links = store.open_links().await.expect("links readable");
    assert!(
        links.iter().any(|l| l.position_id == pos_a),
        "the tenant-scoped journal must record the position this bot opened"
    );

    // B's store is a DIFFERENT store and holds nothing of A's.
    let b_store = Arc::new(module_copy::recovery::MemoryCopyStore::default());
    assert!(b_store.open_links().await.expect("links").is_empty());

    // A "restarted" A executor: a fresh executor over the same state, whose
    // ownership is seeded from A's journal. It re-projects its own position.
    let restarted_sink = Arc::new(RecordingSink::default());
    let wallet = Arc::new(loaded_wallet());
    let address = wallet.pubkey.to_string();
    let _restarted = TenantCopyExecutor::new(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet,
        None,
        issued(org_a, &address),
    )
    .await
    .expect("restarted executor")
    .with_copy_store(store.clone())
    .with_copy_sink(restarted_sink.clone());
    wait_for_projections(&restarted_sink, 1).await;
    assert!(
        restarted_sink.ids().contains(&pos_a),
        "a restart must still own the position its journal names: {:?}",
        restarted_sink.ids()
    );

    // B, seeded from its OWN (empty) journal, adopts nothing.
    let sink_b = Arc::new(RecordingSink::default());
    let wallet_b = Arc::new(loaded_wallet());
    let address_b = wallet_b.pubkey.to_string();
    let _b = TenantCopyExecutor::new(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet_b,
        None,
        issued(org_b, &address_b),
    )
    .await
    .expect("B executor")
    .with_copy_store(b_store)
    .with_copy_sink(sink_b.clone());
    settle().await;
    assert!(
        sink_b.ids().is_empty(),
        "B's empty journal must not let it adopt A's book: {:?}",
        sink_b.ids()
    );
    let _ = &mut world;
}

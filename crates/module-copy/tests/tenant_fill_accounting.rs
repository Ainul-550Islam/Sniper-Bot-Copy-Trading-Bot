//! GAP (Part A A033, "post on confirm") — a tenant-executed copy FILL must
//! reach the acting organization's own accounting history, and only that
//! organization's (batch 27).
//!
//! # The defect this closes
//!
//! The copy engine books a mirrored fill ONCE, into the deployment-scoped
//! operational book (`AppState::record_trade`) and the deployment
//! organization's global ledger. The tenant executor projected its mirror
//! OUTCOMES (`copy_events`) and its POSITIONS (`positions`) through the
//! tenant sink, but never the fill itself. A tenant's `trades` table — the
//! history its own PnL reconstruction replays, and the only per-organization
//! record of what was bought and sold — therefore stayed EMPTY while its
//! positions carried realized PnL. Nothing failed; the accounting was simply
//! absent.
//!
//! # What is proved here
//!
//! Real issued tenant contexts, real funding wallets, the real staged copy
//! pipeline against the scripted mock node, paper mode:
//!
//! 1. A mirror's fill is offered to the tenant's own sink with the bound
//!    context, synchronously — the entry trade is published BEFORE the mirror
//!    returns, so an event-pump-only projection would see it before ownership
//!    is claimed and silently drop it.
//! 2. Two tenants sharing ONE `AppState`: each sink is offered only its own
//!    fills. Neither the shared operational book nor a `source == Copy` filter
//!    can separate them — only ownership can.
//! 3. A background exit fill (the sweeper path, which never goes through
//!    `process_trade`) is attributed through the owned POSITION, and the same
//!    fill is not offered twice.
//! 4. A fill belonging to another module, or to a position this executor never
//!    opened, is offered to nobody.
//! 5. A sink that REFUSES the fill stops the module and fails the event's
//!    terminal outcome instead of reporting a cleanly booked mirror.
//!
//! Hermetic: mock node, paper mode, no credentials, no database, no broadcast.
//! The durable, organization-bound half of the proof (the `trades` row itself,
//! idempotency, cross-tenant refusal) lives in
//! `crates/server/tests/copy_tenant_fill_accounting_pg.rs` against real
//! PostgreSQL.

mod common;

use std::sync::{Arc, Mutex};

use bot_core::events::AppEvent;
use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{
    BotModule, ExecutionMode, Position, PositionSide, Trade, TradeSource, Venue,
};
use bot_core::tenant::{
    OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider, TenantSignerRef, TenantWalletRef,
};
use chrono::Utc;
use common::{copy_config, CopyWorld};
use module_copy::event::{CopyOutcome, CopyStage, LeaderTradeEvent};
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::{TenantCopyExecutor, TenantCopySink};
use solana_kit::tokens::Wallet;

/// One offered accounting row: the organization it was offered FOR, and the
/// fill itself. Recording the context organization (not the sink's own) is
/// what makes cross-attribution visible rather than inferred.
#[derive(Clone)]
struct OfferedFill {
    organization: OrganizationId,
    trade: Trade,
}

#[derive(Default)]
struct AccountingSink {
    fills: Mutex<Vec<OfferedFill>>,
    positions: Mutex<Vec<(OrganizationId, String)>>,
    /// When set, every fill write is refused with this message.
    refuse: Option<String>,
}

impl AccountingSink {
    fn offered(&self) -> Vec<OfferedFill> {
        self.fills.lock().expect("sink lock").clone()
    }

    fn signatures(&self) -> Vec<String> {
        self.offered()
            .iter()
            .filter_map(|f| f.trade.signature.clone())
            .collect()
    }

    fn ids(&self) -> Vec<String> {
        self.offered().iter().map(|f| f.trade.id.clone()).collect()
    }

    fn position_ids(&self) -> Vec<String> {
        self.positions
            .lock()
            .expect("sink lock")
            .iter()
            .map(|(_, id)| id.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl TenantCopySink for AccountingSink {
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
        if let Some(message) = &self.refuse {
            return Err(bot_core::BotError::db(message.clone()));
        }
        self.fills.lock().expect("sink lock").push(OfferedFill {
            organization: context.organization_id(),
            trade: trade.clone(),
        });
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

/// A hermetic TENANT-CAPABLE risk oracle: a tenant-bound engine refuses
/// entries when its tenant-scoped reads are unavailable, so the harness must
/// answer per-organization reads (and refuse the deployment-wide ones) for
/// the risk gates to stay ACTIVE.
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
    sink: Arc<AccountingSink>,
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
    executor.with_copy_sink(sink)
}

/// Give the pump a chance to (wrongly) project something, then assert it did
/// not. A short settle is the only way to observe an ABSENCE.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Wait for the pump to offer at least `n` fills (it is a spawned task).
async fn wait_for_fills(sink: &AccountingSink, n: usize) {
    for _ in 0..400 {
        if sink.offered().len() >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "expected at least {n} accounting rows, sink holds {:?}",
        sink.ids()
    );
}

#[tokio::test]
async fn a_tenants_own_mirror_fill_is_booked_into_its_own_accounting() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(AccountingSink::default());
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    let outcome = executor.process_trade(&buy, "test-feed", &cfg).await;
    assert_eq!(
        outcome.stage,
        CopyStage::Filled,
        "the mirror must fill in paper mode: {outcome:?}"
    );
    let signature = outcome.signature.clone().expect("a fill has a signature");

    // SYNCHRONOUS: no settle, no wait. The entry trade was published before
    // `process_trade` returned, so the projection has to happen in the call.
    let offered = sink.offered();
    assert_eq!(
        offered.len(),
        1,
        "exactly one accounting row for one mirrored fill, got {:?}",
        sink.ids()
    );
    let row = &offered[0];
    assert_eq!(
        row.organization, org,
        "the fill must be offered FOR the bound organization"
    );
    assert_eq!(row.trade.source, TradeSource::Copy);
    assert_eq!(row.trade.side, PositionSide::Long);
    assert_eq!(row.trade.signature.as_deref(), Some(signature.as_str()));
    assert!(
        row.trade.amount_in > 0.0 && row.trade.amount_out > 0.0,
        "the tenant's row carries the engine's figures, not zeroes: {:?}",
        row.trade
    );

    // It is the SAME fill the shared operational book holds — an attribution,
    // not a second, invented trade.
    let shared = world.state.trades(64).await;
    let booked = shared
        .iter()
        .find(|t| t.id == row.trade.id)
        .unwrap_or_else(|| {
            panic!(
                "the offered fill must exist in the shared book: {:?}",
                shared
            )
        });
    assert_eq!(booked.amount_in, row.trade.amount_in);
    assert_eq!(booked.amount_out, row.trade.amount_out);
    assert_eq!(booked.price, row.trade.price);

    // The position projection still works alongside it.
    settle().await;
    let position_id = outcome
        .position_id
        .clone()
        .expect("a fill opens a position");
    assert!(
        sink.position_ids().contains(&position_id),
        "the position projection must be unaffected: {:?}",
        sink.position_ids()
    );
}

#[tokio::test]
async fn a_fill_booked_by_another_tenant_is_never_offered_to_this_tenants_sink() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let sink_a = Arc::new(AccountingSink::default());
    let sink_b = Arc::new(AccountingSink::default());
    let mut a = tenant_on(&world, org_a, sink_a.clone()).await;
    let mut b = tenant_on(&world, org_b, sink_b.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let out_a = a
        .process_trade(
            &common::leader_buy(common::LEADER, world.mint, 1, 0.5),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(out_a.stage, CopyStage::Filled, "{out_a:?}");
    let sig_a = out_a.signature.clone().expect("A's fill signature");

    settle().await;
    assert_eq!(sink_a.signatures(), vec![sig_a.clone()]);
    assert!(
        sink_a.offered().iter().all(|f| f.organization == org_a),
        "A's sink must only ever be asked to write for A"
    );
    assert!(
        sink_b.offered().is_empty(),
        "A's fill must NOT be booked into B's accounting, got {:?}",
        sink_b.ids()
    );

    // B mirrors a DIFFERENT mint (the shared operational book refuses a
    // second mirror of the same mint — a separate, documented coupling).
    let mint_b = world.new_token();
    let out_b = b
        .process_trade(
            &common::leader_buy(common::LEADER, mint_b, 2, 0.5),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(out_b.stage, CopyStage::Filled, "{out_b:?}");
    let sig_b = out_b.signature.clone().expect("B's fill signature");
    assert_ne!(sig_a, sig_b, "the two tenants' fills are distinct");

    settle().await;
    assert_eq!(sink_b.signatures(), vec![sig_b.clone()]);
    assert!(
        sink_b.offered().iter().all(|f| f.organization == org_b),
        "B's sink must only ever be asked to write for B"
    );
    assert!(
        !sink_a.signatures().contains(&sig_b),
        "B's fill must be absent from A's accounting: {:?}",
        sink_a.signatures()
    );
    assert!(
        !sink_b.signatures().contains(&sig_a),
        "A's fill must still be absent from B's accounting: {:?}",
        sink_b.signatures()
    );

    // The shared book really holds BOTH fills: the isolation is ownership,
    // not an accidentally empty book.
    let shared = world.state.trades(64).await;
    assert!(shared
        .iter()
        .any(|t| t.signature.as_deref() == Some(sig_a.as_str())));
    assert!(shared
        .iter()
        .any(|t| t.signature.as_deref() == Some(sig_b.as_str())));
}

#[tokio::test]
async fn a_background_exit_fill_of_an_owned_position_is_booked_once() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(AccountingSink::default());
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let entry = executor
        .process_trade(
            &common::leader_buy(common::LEADER, world.mint, 1, 0.5),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(entry.stage, CopyStage::Filled, "{entry:?}");
    let position_id = entry.position_id.clone().expect("entry position");
    assert_eq!(sink.offered().len(), 1);

    // A leader exit mirrored onto that position: the exit trade names the
    // OWNED position, which is how the pump recognizes it.
    let exit = executor
        .process_trade(
            &common::leader_sell(common::LEADER, world.mint, 2, 500_000.0),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(exit.stage, CopyStage::ExitMirrored, "{exit:?}");
    wait_for_fills(&sink, 2).await;
    settle().await;

    let offered = sink.offered();
    let sells: Vec<&OfferedFill> = offered
        .iter()
        .filter(|f| f.trade.side == PositionSide::Short)
        .collect();
    assert_eq!(
        sells.len(),
        1,
        "exactly one exit accounting row, got {:?}",
        sink.ids()
    );
    assert_eq!(
        sells[0].trade.position_id.as_deref(),
        Some(position_id.as_str())
    );
    assert_eq!(sells[0].organization, org);

    // The engine publishes a fill twice and a lagged stream replays the book:
    // re-publishing the SAME trade must not produce a second row.
    let exit_trade = sells[0].trade.clone();
    world.state.events.publish(AppEvent::Fill {
        ts: Utc::now(),
        trade: Box::new(exit_trade.clone()),
    });
    settle().await;
    assert_eq!(
        sink.offered()
            .iter()
            .filter(|f| f.trade.id == exit_trade.id)
            .count(),
        1,
        "the same fill must be offered once per process: {:?}",
        sink.ids()
    );
}

#[tokio::test]
async fn a_fill_this_executor_does_not_own_is_offered_to_nobody() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(AccountingSink::default());
    let _executor = tenant_on(&world, org, sink.clone()).await;
    settle().await;

    // A copy fill for a position this executor never opened, with a signature
    // it never broadcast: exactly what another tenant's mirror looks like on
    // a shared state.
    let foreign = Trade {
        id: "t-foreign-copy".into(),
        ts: Utc::now(),
        source: TradeSource::Copy,
        venue: Venue::PumpFun,
        mode: ExecutionMode::Paper,
        side: PositionSide::Long,
        symbol: world.mint.to_string(),
        symbol_display: "HRN".into(),
        amount_in: 0.05,
        amount_out: 1_000.0,
        quote_symbol: "SOL".into(),
        price: 0.000_05,
        fee: 0.0,
        slippage_bps: 1_500,
        signature: Some("foreign-signature".into()),
        position_id: Some("p-foreign".into()),
        note: None,
        latency_ms: Some(12),
    };
    world.state.record_trade(foreign.clone()).await;

    // A sniper fill on the same shared state: another module's accounting.
    let mut sniper_fill = foreign.clone();
    sniper_fill.id = "t-foreign-sniper".into();
    sniper_fill.source = TradeSource::Sniper;
    sniper_fill.signature = Some("foreign-sniper-signature".into());
    world.state.record_trade(sniper_fill).await;

    settle().await;
    assert!(
        sink.offered().is_empty(),
        "neither a foreign copy fill nor another module's fill may be booked \
         into this tenant's accounting: {:?}",
        sink.ids()
    );
}

#[tokio::test]
async fn a_fill_the_sink_refuses_stops_the_module_and_fails_the_outcome() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(AccountingSink {
        refuse: Some("tenant trades write unavailable".into()),
        ..Default::default()
    });
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let outcome = executor
        .process_trade(
            &common::leader_buy(common::LEADER, world.mint, 1, 0.5),
            "test-feed",
            &cfg,
        )
        .await;

    // The mirror itself filled — money-wise nothing is undone — but the
    // tenant's own accounting is incomplete, so the event may not report a
    // clean fill and the module must not keep trading.
    let rejection = outcome
        .rejection
        .as_ref()
        .unwrap_or_else(|| panic!("an unbooked tenant fill must fail the outcome: {outcome:?}"));
    assert!(
        rejection.detail.contains("tenant fill accounting"),
        "the terminal detail must name the accounting failure: {rejection:?}"
    );
    let status = world.state.module_status(BotModule::Copy).await;
    assert!(
        !status.running,
        "a tenant with an incomplete book must be stopped: {status:?}"
    );
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("tenant fill accounting")),
        "the failure must be observable: {status:?}"
    );
    assert!(sink.offered().is_empty(), "a refused write books nothing");
}

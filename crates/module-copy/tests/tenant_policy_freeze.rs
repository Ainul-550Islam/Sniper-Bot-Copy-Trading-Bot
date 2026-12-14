//! GAP (Part A A033, "freeze policy") — the mirror policy is captured and
//! frozen BEFORE the pipeline decides, and a mirror that cannot be explained
//! afterwards is never executed (batch 28).
//!
//! # The defect this closes
//!
//! A mirrored buy is a decision made under a policy: the leader's wallet rule
//! (fixed size / fraction / caps / slippage / pause), the copy config, the risk
//! envelope, the execution mode. The pipeline already takes config as a
//! per-call snapshot, so a decision cannot drift mid-call — but nothing
//! recorded WHICH policy produced it. `copy_events` stores the outcome and the
//! LEADER's raw figures, never the follower's policy. After a hot reload the
//! decision was unexplainable, and a replay of the same leader event under a
//! changed policy was indistinguishable from the original.
//!
//! # What is proved here
//!
//! Real issued tenant contexts, real funding wallets, the real staged pipeline
//! against the scripted mock node, paper mode:
//!
//! 1. the policy is offered to the tenant's sink BEFORE any position or fill,
//!    with the bound organization and the content address of the config the
//!    pipeline is about to receive;
//! 2. a config change between two events produces a DIFFERENT artifact, and
//!    the first event's artifact is untouched;
//! 3. a sink that refuses the freeze prevents the mirror ENTIRELY — no
//!    position, no trade, no fill — and the local sighting is released so a
//!    later retry can succeed;
//! 4. an unfollowed leader has no policy to freeze (the pipeline refuses it);
//! 5. two tenants freeze their OWN policies, from their OWN config snapshots,
//!    even when the shared operational book later refuses the second mirror.
//!
//! Hermetic: mock node, paper mode, no credentials, no database, no broadcast.
//! The durable half (immutable artifact, idempotent replay, conflict on a
//! changed policy, cross-tenant refusal) is proved against real PostgreSQL in
//! `crates/server/tests/copy_policy_snapshot_pg.rs`.

mod common;

use std::sync::{Arc, Mutex};

use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode, Position, Trade};
use bot_core::tenant::{
    OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider, TenantSignerRef, TenantWalletRef,
};
use chrono::Utc;
use common::{copy_config, CopyWorld};
use module_copy::event::{CopyOutcome, CopyStage, LeaderTradeEvent};
use module_copy::policy_snapshot::CopyPolicySnapshot;
use module_copy::tenant_context::CopyTenantContext;
use module_copy::tenant_executor::{TenantCopyExecutor, TenantCopySink};
use solana_kit::tokens::Wallet;

/// What the sink was asked to persist, in ORDER — the ordering is the point:
/// the policy must arrive before the position or the fill it explains.
#[derive(Clone, Debug)]
enum Call {
    Policy {
        organization: OrganizationId,
        event_id: String,
        snapshot: CopyPolicySnapshot,
    },
    Position {
        organization: OrganizationId,
        id: String,
    },
    Fill {
        organization: OrganizationId,
        id: String,
    },
}

#[derive(Default)]
struct FreezeSink {
    calls: Mutex<Vec<Call>>,
    /// When set, every policy freeze is refused with this message.
    refuse: Mutex<Option<String>>,
}

impl FreezeSink {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("sink lock").clone()
    }

    fn policies(&self) -> Vec<(OrganizationId, String, CopyPolicySnapshot)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Policy {
                    organization,
                    event_id,
                    snapshot,
                } => Some((organization, event_id, snapshot)),
                _ => None,
            })
            .collect()
    }

    fn has_position_or_fill(&self) -> bool {
        self.calls()
            .iter()
            .any(|call| matches!(call, Call::Position { .. } | Call::Fill { .. }))
    }

    fn refuse(&self, message: Option<&str>) {
        *self.refuse.lock().expect("refuse lock") = message.map(str::to_string);
    }
}

#[async_trait::async_trait]
impl TenantCopySink for FreezeSink {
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
        self.calls.lock().expect("sink lock").push(Call::Fill {
            organization: context.organization_id(),
            id: trade.id.clone(),
        });
        Ok(())
    }

    async fn record_policy(
        &self,
        context: &CopyTenantContext,
        event_id: &str,
        snapshot: &CopyPolicySnapshot,
    ) -> bot_core::BotResult<()> {
        if let Some(message) = self.refuse.lock().expect("refuse lock").clone() {
            return Err(bot_core::BotError::db(message));
        }
        self.calls.lock().expect("sink lock").push(Call::Policy {
            organization: context.organization_id(),
            event_id: event_id.to_string(),
            snapshot: snapshot.clone(),
        });
        Ok(())
    }

    async fn record_position(
        &self,
        context: &CopyTenantContext,
        position: &Position,
    ) -> bot_core::BotResult<()> {
        self.calls.lock().expect("sink lock").push(Call::Position {
            organization: context.organization_id(),
            id: position.id.clone(),
        });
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

async fn tenant_on(
    world: &CopyWorld,
    org: OrganizationId,
    sink: Arc<FreezeSink>,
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

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn the_policy_is_frozen_before_the_pipeline_decides() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(FreezeSink::default());
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    let outcome = executor.process_trade(&buy, "test-feed", &cfg).await;
    assert_eq!(outcome.stage, CopyStage::Filled, "{outcome:?}");
    settle().await;

    let policies = sink.policies();
    assert_eq!(policies.len(), 1, "one event ⇒ one frozen policy");
    let (offered_org, event_id, snapshot) = &policies[0];
    assert_eq!(*offered_org, org, "frozen FOR the bound organization");
    assert!(!event_id.is_empty());
    assert_eq!(snapshot.leader, common::LEADER);
    assert_eq!(snapshot.mode, cfg.execution.mode);

    // The address is the digest of the config the pipeline received.
    let expected = CopyPolicySnapshot::capture(&cfg, common::LEADER).expect("capture");
    assert_eq!(snapshot.policy_id, expected.policy_id);
    assert_eq!(
        snapshot.policy["leader_rule"]["fixed_sol"],
        serde_json::json!(0.05),
        "the artifact carries the sizing rule that produced the mirror"
    );
    assert_eq!(snapshot.slippage_pct(), Some(15.0));

    // ORDERING: the policy call precedes every position and fill call.
    let calls = sink.calls();
    let policy_index = calls
        .iter()
        .position(|call| matches!(call, Call::Policy { .. }))
        .expect("a policy call");
    let first_book = calls
        .iter()
        .position(|call| matches!(call, Call::Position { .. } | Call::Fill { .. }))
        .expect("the mirror booked a position and a fill");
    assert!(
        policy_index < first_book,
        "the policy must be frozen BEFORE anything is booked: {calls:?}"
    );

    // Everything booked after the freeze is attributed to the same tenant.
    for call in &calls {
        let booked_for = match call {
            Call::Position { organization, id } | Call::Fill { organization, id } => {
                assert!(!id.is_empty(), "a booked row carries its identity");
                Some(organization)
            }
            Call::Policy { .. } => None,
        };
        if let Some(organization) = booked_for {
            assert_eq!(*organization, org);
        }
    }
}

#[tokio::test]
async fn a_policy_change_between_events_freezes_a_different_artifact() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(FreezeSink::default());
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let first = executor
        .process_trade(
            &common::leader_buy(common::LEADER, world.mint, 1, 0.5),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(first.stage, CopyStage::Filled, "{first:?}");

    // The operator doubles the fixed mirror size and reloads.
    let mut changed = cfg.clone();
    changed.copy.wallets[0].fixed_sol = Some(0.10);
    let mint_b = world.new_token();
    let second = executor
        .process_trade(
            &common::leader_buy(common::LEADER, mint_b, 2, 0.5),
            "test-feed",
            &changed,
        )
        .await;
    assert_eq!(second.stage, CopyStage::Filled, "{second:?}");
    settle().await;

    let policies = sink.policies();
    assert_eq!(policies.len(), 2);
    assert_ne!(
        policies[0].1, policies[1].1,
        "two leader events are two bindings"
    );
    assert_ne!(
        policies[0].2.policy_id, policies[1].2.policy_id,
        "a changed policy is a different artifact"
    );
    // The FIRST artifact still describes the first decision.
    assert_eq!(
        policies[0].2.policy["leader_rule"]["fixed_sol"],
        serde_json::json!(0.05)
    );
    assert_eq!(
        policies[1].2.policy["leader_rule"]["fixed_sol"],
        serde_json::json!(0.10)
    );
}

#[tokio::test]
async fn a_sink_that_refuses_the_freeze_prevents_the_mirror_entirely() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(FreezeSink::default());
    sink.refuse(Some("policy store unavailable"));
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    let refused = executor.process_trade(&buy, "test-feed", &cfg).await;

    let rejection = refused
        .rejection
        .as_ref()
        .unwrap_or_else(|| panic!("an unfrozen policy must refuse the event: {refused:?}"));
    assert_eq!(rejection.reason.as_str(), "POLICY_UNAVAILABLE");
    assert_eq!(refused.stage, CopyStage::Failed);
    assert!(refused.position_id.is_none());
    assert!(refused.signature.is_none(), "nothing may be broadcast");
    settle().await;
    assert!(
        !sink.has_position_or_fill(),
        "no position and no fill may be booked without a frozen policy: {:?}",
        sink.calls()
    );
    assert!(
        world.state.all_positions().await.is_empty(),
        "the shared operational book must be untouched"
    );
    assert!(
        world.state.trades(64).await.is_empty(),
        "no trade may exist for an unexplained decision"
    );
    let status = world.state.module_status(BotModule::Copy).await;
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("policy freeze")),
        "the refusal must be observable: {status:?}"
    );

    // The local sighting was released: once the store recovers, the SAME
    // event can be mirrored (the freeze is idempotent).
    sink.refuse(None);
    let retried = executor.process_trade(&buy, "test-feed", &cfg).await;
    assert_eq!(
        retried.stage,
        CopyStage::Filled,
        "a transient freeze failure must not poison the event forever: {retried:?}"
    );
    settle().await;
    assert_eq!(
        sink.policies().len(),
        1,
        "the successful freeze is recorded"
    );
    assert!(sink.has_position_or_fill());
}

#[tokio::test]
async fn an_unfollowed_leader_freezes_nothing() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let sink = Arc::new(FreezeSink::default());
    let mut executor = tenant_on(&world, org, sink.clone()).await;

    let cfg = world.state.config_snapshot().await;
    let outcome = executor
        .process_trade(
            &common::leader_buy(common::LEADER_B, world.mint, 1, 0.5),
            "test-feed",
            &cfg,
        )
        .await;
    assert_eq!(
        outcome.rejection.as_ref().map(|r| r.reason.as_str()),
        Some("LEADER_UNKNOWN"),
        "{outcome:?}"
    );
    settle().await;
    assert!(
        sink.policies().is_empty(),
        "an unfollowed leader has no mirror policy to freeze"
    );
}

#[tokio::test]
async fn each_tenant_freezes_its_own_policy_from_its_own_config() {
    let world = CopyWorld::new(copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org_a = OrganizationId::new();
    let org_b = OrganizationId::new();
    let sink_a = Arc::new(FreezeSink::default());
    let sink_b = Arc::new(FreezeSink::default());
    let mut a = tenant_on(&world, org_a, sink_a.clone()).await;
    let mut b = tenant_on(&world, org_b, sink_b.clone()).await;

    let cfg_a = world.state.config_snapshot().await;
    let mut cfg_b = cfg_a.clone();
    cfg_b.copy.wallets[0].fixed_sol = Some(0.20);

    let buy = common::leader_buy(common::LEADER, world.mint, 1, 0.5);
    let out_a = a.process_trade(&buy, "test-feed", &cfg_a).await;
    assert_eq!(out_a.stage, CopyStage::Filled, "{out_a:?}");
    // The shared operational book refuses a second mirror of the same mint —
    // a documented coupling. The FREEZE still happens first, and it is B's own.
    let out_b = b.process_trade(&buy, "test-feed", &cfg_b).await;
    assert!(out_b.position_id.is_none(), "{out_b:?}");
    settle().await;

    let a_policies = sink_a.policies();
    let b_policies = sink_b.policies();
    assert_eq!(a_policies.len(), 1);
    assert_eq!(b_policies.len(), 1);
    assert_eq!(a_policies[0].0, org_a);
    assert_eq!(b_policies[0].0, org_b);
    assert_eq!(
        a_policies[0].1, b_policies[0].1,
        "the same leader event id for both tenants"
    );
    assert_ne!(
        a_policies[0].2.policy_id, b_policies[0].2.policy_id,
        "each tenant's own policy snapshot is its own artifact"
    );
    assert_eq!(
        b_policies[0].2.policy["leader_rule"]["fixed_sol"],
        serde_json::json!(0.20),
        "B's artifact records B's config, not the deployment's"
    );
    assert!(
        !sink_b.has_position_or_fill(),
        "a refused mirror books nothing"
    );
}

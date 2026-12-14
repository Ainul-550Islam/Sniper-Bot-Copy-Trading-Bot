//! A046 — a copy BUY can never be broadcast LIVE unless every pre-broadcast
//! gate agreed to LIVE, and the tenant fence is re-checked at the last moment.
//!
//! # The hazard
//!
//! The copy pipeline makes its decisions from a config SNAPSHOT, while the
//! executor's mode comes from the live `AppState`. A config reload (or a kill
//! switch, or a runtime rotation) can land between the two. If the pipeline
//! sized and risk-checked a PAPER attempt and the executor then broadcast it
//! LIVE, real money would move under checks that were never applied to a live
//! order. The mirror therefore freezes a `guarded_mode` at entry and refuses
//! the broadcast unless `guarded_mode`, `pipeline_mode` AND the executor's own
//! mode are all LIVE.
//!
//! # How the disagreement is produced deterministically
//!
//! `process_event` takes the pipeline's config snapshot as an ARGUMENT, so a
//! harness can hand it a paper snapshot while the state is live — exactly the
//! predicate a mid-flight reload produces, with no sleep and no race. Both
//! directions are proved, plus a live positive control so the refusals mean
//! something.
//!
//! The tenant fence is proved with a LIVE probe whose answer changes after the
//! executor was constructed: the captured context said the runtime and signer
//! were valid, and the probe then reports a rotation/revocation. The guard must
//! refuse at the last gate, before anything leaves the process.
//!
//! Hermetic: scripted mock node, real wallet, real tenant contexts, no network
//! beyond the local mock, no credentials.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bot_core::execution::{
    AuthorityChecklist, ExecutionTrace, TenantExecutionContext, AUTHORITY_CHECK_ORDER,
};
use bot_core::models::{BotModule, ExecutionMode};
use bot_core::tenant::{
    OrganizationId, RuntimeGeneration, RuntimeId, SignerProvider, TenantSignerRef, TenantWalletRef,
};
use chrono::Utc;
use common::{live_copy_config, CopyWorld};
use module_copy::tenant_executor::TenantCopyExecutor;
use solana_kit::tenant_broadcast_guard::{LivenessProbes, RuntimeFenceProbe, SignerBindingProbe};
use solana_kit::tokens::Wallet;

/// A tenant-bound risk engine refuses entries when its tenant-scoped reads
/// are unavailable. This oracle answers per-tenant reads with an empty book
/// and refuses the deployment-wide ones, so the daily-loss and capacity gates
/// stay ACTIVE while the fixture remains able to mirror.
#[derive(Debug, Default)]
struct TenantOracle;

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
    Wallet::load(&b58).expect("wallet from a fresh keypair")
}

fn issued(org: OrganizationId, address: &str) -> TenantExecutionContext {
    let runtime = RuntimeId::new();
    let generation = RuntimeGeneration::first();
    let scope = bot_core::execution::ExecutionScope::new(
        org,
        runtime,
        generation,
        BotModule::Copy,
        ExecutionMode::Live,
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
        ExecutionMode::Live,
        authority,
        TenantWalletRef::new(org, address).expect("wallet ref"),
        TenantSignerRef::new(org, SignerProvider::Local, "copy-key").expect("signer ref"),
        ExecutionTrace::for_request(),
    )
    .expect("issued context")
}

/// A runtime-fence probe whose answer the test controls.
#[derive(Debug)]
struct FenceProbe {
    current: AtomicBool,
}

#[async_trait::async_trait]
impl RuntimeFenceProbe for FenceProbe {
    async fn fence_is_current(
        &self,
        _organization: OrganizationId,
        _runtime: RuntimeId,
        _generation: RuntimeGeneration,
    ) -> Result<(), String> {
        if self.current.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("runtime generation was rotated".into())
        }
    }

    fn probe_name(&self) -> &'static str {
        "test_runtime_registry"
    }
}

/// A signer-binding probe whose answer the test controls.
#[derive(Debug)]
struct SignerProbe {
    active: AtomicBool,
}

#[async_trait::async_trait]
impl SignerBindingProbe for SignerProbe {
    async fn signer_is_active(
        &self,
        _organization: OrganizationId,
        _provider: SignerProvider,
        _key_ref: &str,
    ) -> Result<(), String> {
        if self.active.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("signer binding was revoked".into())
        }
    }

    fn probe_name(&self) -> &'static str {
        "test_binding_registry"
    }
}

/// How many transactions the node was actually asked to broadcast.
fn sends(world: &CopyWorld) -> usize {
    world.node.sends.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Mode agreement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_live_world_really_does_broadcast_so_the_refusals_mean_something() {
    let mut world = CopyWorld::new(live_copy_config()).await;
    let before = sends(&world);
    let event = world.buy(1);
    let outcome = world.process(&event).await;
    assert!(
        outcome.position_id.is_some(),
        "the live positive control must open a position: {outcome:?}"
    );
    assert!(
        sends(&world) > before,
        "a genuinely live mirror must reach the node"
    );
}

#[tokio::test]
async fn a_paper_pipeline_cannot_broadcast_through_a_live_executor() {
    let mut world = CopyWorld::new(live_copy_config()).await;
    // The STATE stays live; the pipeline is handed a PAPER snapshot. This is
    // the exact disagreement a config reload produces between the pipeline's
    // snapshot and the executor's mode.
    let mut paper_cfg = world.cfg.clone();
    paper_cfg.execution.mode = ExecutionMode::Paper;
    paper_cfg.execution.allow_live_trading = false;

    let before = sends(&world);
    let event = world.buy(2);
    let outcome = world.bot.process_event(&event, &paper_cfg).await;

    assert_eq!(
        sends(&world),
        before,
        "NOTHING may be broadcast when the pipeline ran non-live: {outcome:?}"
    );
    assert!(
        outcome.signature.is_none(),
        "a refused upgrade must carry no signature: {outcome:?}"
    );
    // The refusal is explicit about the mode, not an incidental failure.
    let detail = outcome
        .rejection
        .as_ref()
        .map(|r| r.detail.clone())
        .unwrap_or_default();
    assert!(
        detail.contains("mode changed to live") || detail.contains("broadcasting is disabled"),
        "the refusal must name the mode fence: {detail}"
    );
    // The state is STILL live: the attempt did not silently downgrade the
    // deployment either.
    assert_eq!(world.state.execution_mode().await, ExecutionMode::Live);
}

#[tokio::test]
async fn a_live_config_snapshot_cannot_upgrade_a_paper_deployment() {
    // The reverse direction: the operator's state is PAPER. A stale or hostile
    // live snapshot must not be able to move money.
    let mut world = CopyWorld::new(common::copy_config()).await;
    let mut live_cfg = world.cfg.clone();
    live_cfg.execution.mode = ExecutionMode::Live;
    live_cfg.execution.allow_live_trading = true;

    let before = sends(&world);
    let event = world.buy(3);
    let outcome = world.bot.process_event(&event, &live_cfg).await;
    assert_eq!(
        sends(&world),
        before,
        "a paper deployment must never broadcast because a snapshot said live: {outcome:?}"
    );
    assert_eq!(world.state.execution_mode().await, ExecutionMode::Paper);
}

#[tokio::test]
async fn an_engaged_kill_switch_refuses_the_broadcast() {
    let mut world = CopyWorld::new(live_copy_config()).await;
    world.state.set_kill_switch(true, "incident").await;
    let before = sends(&world);
    let event = world.buy(4);
    let outcome = world.process(&event).await;
    assert_eq!(
        sends(&world),
        before,
        "a killed deployment must not broadcast"
    );
    assert!(outcome.signature.is_none(), "{outcome:?}");
}

#[tokio::test]
async fn live_mode_without_live_permission_refuses_the_broadcast() {
    let mut world = CopyWorld::new(live_copy_config()).await;
    // mode = live but the operator's explicit permission is withdrawn. Both
    // are required; either alone is not authority to move money.
    world
        .state
        .update_config(|c| c.execution.allow_live_trading = false)
        .await;
    world.bot.refresh_policy().await;
    let before = sends(&world);
    let event = world.buy(5);
    let outcome = world.process(&event).await;
    assert_eq!(
        sends(&world),
        before,
        "withdrawing live permission must stop the broadcast: {outcome:?}"
    );
    // The executor downgrades to SIMULATE, so a simulated outcome is allowed
    // — but it must never be booked as LIVE exposure.
    if let Some(id) = outcome.position_id.as_deref() {
        let position = world.state.position(id).await.expect("booked position");
        assert_ne!(
            position.mode,
            ExecutionMode::Live,
            "a simulation must not be booked as live exposure: {position:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The last gate: live tenant fencing
// ---------------------------------------------------------------------------

/// A live tenant executor over the world's state and node, with live probes.
async fn fenced_executor(
    world: &CopyWorld,
    org: OrganizationId,
    fence: Arc<FenceProbe>,
    signer: Arc<SignerProbe>,
) -> TenantCopyExecutor {
    let wallet = world.wallet.clone();
    let address = wallet.pubkey.to_string();
    TenantCopyExecutor::new_with_fence(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet,
        None,
        issued(org, &address),
        LivenessProbes::default()
            .with_fence(fence)
            .with_signer(signer),
    )
    .await
    .expect("fenced tenant executor")
}

#[tokio::test]
async fn a_runtime_rotated_after_construction_is_refused_before_broadcast() {
    let world = CopyWorld::new(live_copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let fence = Arc::new(FenceProbe {
        current: AtomicBool::new(true),
    });
    let signer = Arc::new(SignerProbe {
        active: AtomicBool::new(true),
    });
    let mut executor = fenced_executor(&world, org, fence.clone(), signer.clone()).await;
    let cfg = world.state.config_snapshot().await;

    // Positive control: with both probes green the mirror broadcasts.
    let before = sends(&world);
    let trade = common::leader_buy(common::LEADER, world.mint, 6, 0.5);
    let ok = executor.process_trade(&trade, "test-feed", &cfg).await;
    assert!(
        ok.position_id.is_some(),
        "the fenced positive control must mirror: {ok:?}"
    );
    assert!(sends(&world) > before);

    // The runtime is rotated AFTER the executor was built. Its captured
    // context still says the old generation is current; only the live probe
    // knows otherwise. The next mirror must be refused before broadcast.
    fence.current.store(false, Ordering::SeqCst);
    let before = sends(&world);
    let mint_b = world.new_token();
    let trade = common::leader_buy(common::LEADER, mint_b, 7, 0.5);
    let refused = executor.process_trade(&trade, "test-feed", &cfg).await;
    assert_eq!(
        sends(&world),
        before,
        "a fenced runtime must not broadcast: {refused:?}"
    );
    assert!(refused.signature.is_none(), "{refused:?}");
    assert!(refused.position_id.is_none(), "{refused:?}");
    let detail = refused
        .rejection
        .as_ref()
        .map(|r| r.detail.clone())
        .unwrap_or_default();
    assert!(
        solana_kit::tenant_broadcast_guard::is_tenant_broadcast_denial(&detail),
        "the refusal must be a tenant guard veto, not an incidental failure: {detail}"
    );
    assert!(
        detail.contains("runtime_fenced"),
        "the veto must name the runtime fence: {detail}"
    );
    assert!(
        executor.tenant_state().counters().guard_denied > 0,
        "a guard denial must be counted, not hidden among ordinary rejections; detail={detail}, counters={:?}",
        executor.tenant_state().counters()
    );
}

#[tokio::test]
async fn a_signer_binding_revoked_after_construction_is_refused_before_broadcast() {
    let world = CopyWorld::new(live_copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let fence = Arc::new(FenceProbe {
        current: AtomicBool::new(true),
    });
    let signer = Arc::new(SignerProbe {
        active: AtomicBool::new(true),
    });
    let mut executor = fenced_executor(&world, org, fence.clone(), signer.clone()).await;
    let cfg = world.state.config_snapshot().await;

    // Revoke the binding: the captured context still says it was active at
    // issuance, so only the live probe can stop this broadcast.
    signer.active.store(false, Ordering::SeqCst);
    let before = sends(&world);
    let trade = common::leader_buy(common::LEADER, world.mint, 8, 0.5);
    let refused = executor.process_trade(&trade, "test-feed", &cfg).await;
    assert_eq!(
        sends(&world),
        before,
        "a revoked signer must not broadcast: {refused:?}"
    );
    assert!(refused.signature.is_none(), "{refused:?}");
    let detail = refused
        .rejection
        .as_ref()
        .map(|r| r.detail.clone())
        .unwrap_or_default();
    assert!(
        solana_kit::tenant_broadcast_guard::is_tenant_broadcast_denial(&detail),
        "the refusal must be a tenant guard veto: {detail}"
    );
    assert!(
        detail.contains("signer_inactive"),
        "the veto must name the live signer binding: {detail}"
    );
    assert!(
        executor.tenant_state().counters().guard_denied > 0,
        "a revoked signer is a guard veto, not an ordinary rejection"
    );

    // Restoring the binding lets the next mirror through: the refusal was the
    // fence, not a broken fixture.
    signer.active.store(true, Ordering::SeqCst);
    let before = sends(&world);
    let trade = common::leader_buy(common::LEADER, world.mint, 9, 0.5);
    let ok = executor.process_trade(&trade, "test-feed", &cfg).await;
    assert!(ok.position_id.is_some(), "{ok:?}");
    assert!(sends(&world) > before);
}

#[tokio::test]
async fn an_unverifiable_fence_is_a_refusal_not_a_pass() {
    // A probe that cannot answer must refuse. "Unknown" is never authority to
    // broadcast, which is the whole point of a fail-closed fence.
    #[derive(Debug)]
    struct Unreachable;
    #[async_trait::async_trait]
    impl RuntimeFenceProbe for Unreachable {
        async fn fence_is_current(
            &self,
            _organization: OrganizationId,
            _runtime: RuntimeId,
            _generation: RuntimeGeneration,
        ) -> Result<(), String> {
            Err("runtime registry unreachable".into())
        }
    }

    let world = CopyWorld::new(live_copy_config()).await;
    world.state.attach_risk_oracle(Arc::new(TenantOracle));
    let org = OrganizationId::new();
    let wallet = Arc::new(loaded_wallet());
    let address = wallet.pubkey.to_string();
    let mut executor = TenantCopyExecutor::new_with_fence(
        world.state.clone(),
        common::mock_rpc(&world.url),
        wallet,
        None,
        issued(org, &address),
        LivenessProbes::default().with_fence(Arc::new(Unreachable)),
    )
    .await
    .expect("executor");
    let cfg = world.state.config_snapshot().await;
    let before = sends(&world);
    let trade = common::leader_buy(common::LEADER, world.mint, 10, 0.5);
    let refused = executor.process_trade(&trade, "test-feed", &cfg).await;
    assert_eq!(sends(&world), before, "{refused:?}");
    assert!(refused.signature.is_none(), "{refused:?}");
}

//! OPEN item 107 / ledger A067 — the fate of an entry the chain reconciled as
//! FAILED. `Reconciled` is a verdict, not an outcome: its content is the failure
//! class. The sweeper used to read only the state, so a proven-absent entry
//! stayed in the book, was marked to market and was offered for sale.
//!
//! These are the real sweeper against the mock node, driven through the real
//! `reconcile_signature` path — no hand-edited ledger rows.

mod common;

use std::sync::atomic::Ordering;

use bot_core::execution::ExecutionState;
use bot_core::models::PositionStatus;

use module_sniper::pipeline::SniperStage;

use common::*;

/// Open a paper position through the real pipeline and return its id.
async fn open_position(w: &mut World, tag: u8) -> String {
    let o = w.sniper.consider_event(w.event(tag)).await;
    assert_eq!(o.stage, SniperStage::Confirmed, "{:?}", o.rejection);
    o.position_id.unwrap()
}

/// The chain was asked about an entry and answered "it never landed". The
/// position the pipeline had booked is a phantom: the sweeper must retire it,
/// not mark it to market and offer tokens that were never received for sale.
///
/// `Reconciled` is a VERDICT — its content is the failure class. Reading only
/// the state used to classify every reconciled row as a holding.
#[tokio::test]
async fn an_entry_reconciled_as_not_landed_is_retired_and_never_sold() {
    let mut w = World::new(base_config()).await;
    let id = open_position(&mut w, 41).await;
    let pos = w.state.position(&id).await.unwrap();
    let sig = pos.entry_signature.clone().expect("booked entry signature");
    // A stop that would fire on any positive mark: if the sweeper treats this
    // phantom as a holding, it WILL try to sell it.
    w.state
        .with_position(&id, |p| p.stop_loss = Some(1.0))
        .await;
    let sells_before = w.node.sends.load(Ordering::SeqCst);

    // The production reconciliation path, not a hand-edited record.
    let rec = bot_core::execution::ledger()
        .reconcile_signature(&sig, false, "chain has no such transaction")
        .await
        .expect("the signature is known and reconcilable");
    assert_eq!(rec.state, ExecutionState::Reconciled);
    assert!(
        rec.failure.is_some(),
        "a not-landed verdict must carry a failure class: {rec:?}"
    );

    w.sniper.sweep_once().await.unwrap();

    let after = w.state.position(&id).await.unwrap();
    assert_eq!(
        after.status,
        PositionStatus::Failed,
        "a proven-absent entry must be retired, not managed: {after:?}"
    );
    assert_eq!(after.qty, 0.0, "no tokens were ever received");
    assert_eq!(
        w.node.sends.load(Ordering::SeqCst),
        sells_before,
        "nothing may be broadcast for an entry that never landed"
    );
}

/// The other half of the verdict: a reconciliation that confirms the entry
/// leaves the position alone. Without this control the test above would also
/// pass if the sweeper retired everything reconciled.
#[tokio::test]
async fn an_entry_reconciled_as_landed_stays_a_managed_holding() {
    let mut w = World::new(base_config()).await;
    let id = open_position(&mut w, 42).await;
    let pos = w.state.position(&id).await.unwrap();
    let sig = pos.entry_signature.clone().expect("booked entry signature");

    let rec = bot_core::execution::ledger()
        .reconcile_signature(&sig, true, "chain confirmed the entry")
        .await
        .expect("reconcilable");
    assert_eq!(rec.state, ExecutionState::Reconciled);
    assert!(rec.failure.is_none(), "{rec:?}");

    w.sniper.sweep_once().await.unwrap();

    let after = w.state.position(&id).await.unwrap();
    assert_eq!(
        after.status,
        PositionStatus::Open,
        "a confirmed holding must survive the sweep: {after:?}"
    );
    assert!(after.qty > 0.0);
}

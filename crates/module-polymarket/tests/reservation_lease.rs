//! GAP — global-risk entry reservations: a Polymarket order placement must keep
//! its aggregate-capacity lease for as long as the placement is in flight.
//!
//! The guard lives until `process_signal` returns; it does not span settlement.
//! A slow CLOB `POST /order` can still outlive the reservation window, and
//! without a renewal the lease expired mid-post and another replica was
//! admitted against capacity that was still committed.

mod common;

use std::sync::Arc;

use bot_core::models::{BotModule, ExecutionMode};
use common::*;
use module_polymarket::store::MemoryPolyStore;

fn reserved(state: &bot_core::state::Shared) -> usize {
    state
        .global_risk()
        .reserved_entry_usage(BotModule::Polymarket, None, "USDC", "", None)
        .0
}

#[tokio::test]
async fn an_in_flight_order_placement_keeps_its_reservation_past_the_ttl() {
    let venue = mock_venue().await;
    // The CLOB takes far longer to answer than the reservation window.
    venue.script.lock().unwrap().post_delay_ms = 3_000;
    let (state, _oms) = state_with_oms(live_config(&venue));
    state
        .update_config(|c| {
            c.global_risk.entry_reservation_ttl_secs = 1;
            c.global_risk.max_open_positions = 8;
        })
        .await;
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let sig = signal(decision(), ExecutionMode::Live);
    let market = market();
    let quotes = quotes();
    let probe = state.clone();
    let flight =
        tokio::spawn(async move { bot.process_signal(&sig, &market, &quotes, &cfg).await });

    let mut reserved_once = false;
    for _ in 0..400 {
        if reserved(&probe) >= 1 {
            reserved_once = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(reserved_once, "the accepted order must reserve capacity");

    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
    assert!(
        !flight.is_finished(),
        "the placement must still be in flight for this assertion to mean anything"
    );
    assert!(
        reserved(&probe) >= 1,
        "an in-flight placement must still hold its reservation past the original TTL"
    );

    let _ = flight.await;
    for _ in 0..200 {
        if reserved(&probe) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        reserved(&probe),
        0,
        "a finished placement must not keep reserving capacity"
    );
}

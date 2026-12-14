//! GAP — global-risk entry reservations: an in-flight entry must keep its
//! aggregate-capacity lease for as long as it is in flight.
//!
//! The reservation window (`global_risk.entry_reservation_ttl_secs`, default
//! 300s) used to be a fixed expiry with no renewal. The sniper holds the guard
//! across approval, preparation, send AND the confirmation wait, and
//! `send_retries` (up to 5) × `confirm_timeout_ms` (default 60s, no upper
//! bound) can reach or exceed that window. When it did, the lease expired,
//! `reserved_entry_usage` stopped counting the entry, and another replica was
//! admitted against capacity that was still committed.
//!
//! These tests drive the REAL entry path against the mock node with a 1-second
//! window and a slow send, and observe the engine's own accounting.

mod common;

use common::*;

use std::sync::atomic::Ordering;

use bot_core::models::BotModule;

/// How many in-flight entries the global engine currently counts for a module.
fn reserved(state: &bot_core::state::Shared, module: BotModule) -> usize {
    state
        .global_risk()
        .reserved_entry_usage(module, None, "SOL", "", None)
        .0
}

#[tokio::test]
async fn an_in_flight_sniper_entry_keeps_its_reservation_past_the_ttl() {
    let w = World::new(live_config()).await;
    w.state
        .update_config(|c| {
            // The shortest legal window, so the test does not wait five minutes.
            c.global_risk.entry_reservation_ttl_secs = 1;
            c.global_risk.max_open_positions = 8;
            // A bounded confirmation wait, so the test does not sit for the
            // 60s default while still outliving the 1s reservation window.
            c.execution.confirm_timeout_ms = 5_000;
        })
        .await;
    // The send lands but is never confirmed: the entry stays in flight for the
    // whole confirmation wait, which is the window that used to outlive the lease.
    w.node.confirm.store(false, Ordering::SeqCst);
    let event = w.event(240);
    let state = w.state.clone();
    let mut flyer = w.sniper;
    let flight = tokio::spawn(async move { flyer.consider_event(event).await });

    // Wait for the entry to actually reserve capacity.
    let mut reserved_once = false;
    for _ in 0..400 {
        if reserved(&state, BotModule::Sniper) >= 1 {
            reserved_once = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(reserved_once, "the accepted entry must reserve capacity");

    // Now sit past the ORIGINAL expiry while the entry is still in flight.
    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
    assert!(
        !flight.is_finished(),
        "the entry must still be in flight for this assertion to mean anything"
    );
    assert!(
        reserved(&state, BotModule::Sniper) >= 1,
        "an in-flight entry must still hold its reservation past the original TTL; \
         without a renewal its capacity is handed to another replica"
    );

    let _ = flight.await;
    // Completion releases the lease: no capacity is stranded.
    for _ in 0..200 {
        if reserved(&state, BotModule::Sniper) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        reserved(&state, BotModule::Sniper),
        0,
        "a finished entry must not keep reserving capacity"
    );
}

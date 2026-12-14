//! GAP — global-risk entry reservations: a mirrored copy entry must keep its
//! aggregate-capacity lease for as long as it is in flight.
//!
//! Same defect as the sniper path: the reservation window had no renewal, and
//! the copy entry holds the guard across the send AND the confirmation wait.
//! See `crates/module-sniper/tests/reservation_lease.rs` for the full rationale.

mod common;

use common::*;

use std::sync::atomic::Ordering;

use bot_core::models::BotModule;

fn reserved(state: &bot_core::state::Shared, module: BotModule) -> usize {
    state
        .global_risk()
        .reserved_entry_usage(module, None, "SOL", "", None)
        .0
}

#[tokio::test]
async fn an_in_flight_copy_entry_keeps_its_reservation_past_the_ttl() {
    let w = CopyWorld::new(live_copy_config()).await;
    w.state
        .update_config(|c| {
            c.global_risk.entry_reservation_ttl_secs = 1;
            c.global_risk.max_open_positions = 8;
            c.execution.confirm_timeout_ms = 5_000;
        })
        .await;
    // Broadcast lands, confirmation never arrives: the mirror stays in flight.
    w.node.confirm.store(false, Ordering::SeqCst);
    let event = w.buy(240);
    let cfg = w.state.config_snapshot().await;
    let state = w.state.clone();
    let mut flyer = w.bot;
    let flight = tokio::spawn(async move { flyer.process_event(&event, &cfg).await });

    let mut reserved_once = false;
    for _ in 0..400 {
        if reserved(&state, BotModule::Copy) >= 1 {
            reserved_once = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(reserved_once, "the accepted mirror must reserve capacity");

    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
    assert!(
        !flight.is_finished(),
        "the mirror must still be in flight for this assertion to mean anything"
    );
    assert!(
        reserved(&state, BotModule::Copy) >= 1,
        "an in-flight mirror must still hold its reservation past the original TTL"
    );

    let _ = flight.await;
    for _ in 0..200 {
        if reserved(&state, BotModule::Copy) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        reserved(&state, BotModule::Copy),
        0,
        "a finished mirror must not keep reserving capacity"
    );
}

//! A125 — a journal append failure SURFACES and the record survives, proved
//! through the real spawned `JournalPump` and the real event bus.
//!
//! # What the in-source tests cannot prove
//!
//! `persist.rs` has unit tests for the private `write`/`declare_gap` helpers.
//! They prove the retry budget and the dead-letter shape, but they call the
//! helpers directly. This suite drives the PUBLIC `JournalPump::spawn` through
//! `AppState`'s broadcast bus, which is what production runs, and proves the
//! properties that only exist at that level:
//!
//! 1. A published event whose journal is unwritable ends up in the dead-letter
//!    journal with its payload intact — the record is replayable, not lost.
//! 2. **Money rows are journaled separately.** A `Fill` whose `trades.jsonl`
//!    cannot be written is parked as `journal: "trades"` while the event log
//!    still receives the event. A money-row failure must not silently take the
//!    audit trail down with it (and must not be reported as a mere log line).
//! 3. A position row behaves the same way.
//! 4. **The pump survives a failure.** After a parked record, a later writable
//!    event is journaled normally: one bad file does not poison the pump.
//! 5. **A consumer-lag hole is declared, not papered over.** Overflowing the
//!    broadcast buffer produces a `gap` dead letter carrying the number of
//!    skipped events. No rows are invented to fill the hole.
//! 6. **Shutdown drains.** An event published just before shutdown is still
//!    written (or parked) rather than dropped on the floor.
//! 7. Even a dead-letter journal that cannot be written does not panic the
//!    pump; the following good event is still journaled.
//!
//! Hermetic: a temporary directory per test, no database, no network. The
//! unwritable file is a DIRECTORY at the journal's path, so every append fails
//! for a real OS reason rather than a mock's opinion.

use std::sync::Arc;

use bot_core::config::AppConfig;
use bot_core::events::AppEvent;
use bot_core::lifecycle::Shutdown;
use bot_core::models::{ExecutionMode, Position, PositionSide, Trade, TradeSource, Venue};
use bot_core::state::{AppState, Shared};
use bot_core::storage::{DeadLetter, Store};
use chrono::Utc;
use sniper_suite::persist::JournalPump;

/// A fresh journal directory plus the state whose bus feeds the pump.
async fn world(blocked: &[&str]) -> (Store, Shared, Arc<Shutdown>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("a125-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&dir).await.expect("journal dir");
    for name in blocked {
        tokio::fs::create_dir_all(dir.join(name))
            .await
            .expect("block journal path");
    }
    let store = Store::from_dir(&dir);
    let state = AppState::new(AppConfig::from_defaults());
    (store, state, Shutdown::new(), dir)
}

/// Let the spawned pump reach `events.subscribe()` before anything is
/// published. The subscription happens INSIDE the task, so an event published
/// in the same tick as `spawn` would never be received at all — that would
/// make this suite test nothing.
async fn subscribed() {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

async fn cleanup(dir: &std::path::Path) {
    let _ = tokio::fs::remove_dir_all(dir).await;
}

fn info(message: &str) -> AppEvent {
    AppEvent::Info {
        ts: Utc::now(),
        module: None,
        message: message.into(),
    }
}

fn trade(id: &str) -> Trade {
    Trade {
        id: id.into(),
        ts: Utc::now(),
        source: TradeSource::Copy,
        venue: Venue::Paper,
        mode: ExecutionMode::Paper,
        side: PositionSide::Long,
        symbol: "MINT".into(),
        symbol_display: "TOKEN".into(),
        amount_in: 1.0,
        amount_out: 100.0,
        quote_symbol: "SOL".into(),
        price: 0.01,
        fee: 0.000_005,
        slippage_bps: 50,
        signature: Some(format!("sig-{id}")),
        position_id: Some(format!("pos-{id}")),
        note: Some("a125".into()),
        latency_ms: Some(12),
    }
}

/// The `Info` messages in a loaded event journal.
fn messages(events: &[AppEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AppEvent::Info { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn position(id: &str) -> Position {
    Position::new(
        id.into(),
        TradeSource::Copy,
        Venue::Paper,
        ExecutionMode::Paper,
        "MINT".into(),
        "TOKEN".into(),
        "SOL".into(),
    )
}

/// Wait for at least `n` dead letters, or fail with what is actually parked.
async fn wait_dead_letters(store: &Store, n: usize) -> Vec<DeadLetter> {
    for _ in 0..400 {
        let parked = store.load_dead_letters().await.unwrap_or_default();
        if parked.len() >= n {
            return parked;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "expected at least {n} dead letters, got {:?}",
        store.load_dead_letters().await.unwrap_or_default()
    );
}

#[tokio::test]
async fn a_published_event_that_cannot_be_appended_is_parked_with_its_payload() {
    let (store, state, shutdown, dir) = world(&["events.jsonl"]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    state.events.publish(info("must survive the bus"));
    let parked = wait_dead_letters(&store, 1).await;
    assert_eq!(parked[0].journal, "events");
    assert_eq!(parked[0].reason, "append_failed");
    assert_eq!(
        parked[0].attempts, 3,
        "the retry budget must be exhausted first"
    );
    assert!(parked[0].error.is_some(), "the OS reason must be recorded");
    assert_eq!(
        parked[0].payload["message"], "must survive the bus",
        "the payload must be replayable, not a placeholder"
    );

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), pump).await;
    cleanup(&dir).await;
}

#[tokio::test]
async fn a_money_row_failure_parks_the_trade_without_losing_the_event_log() {
    // Only trades.jsonl is unwritable: the event log is healthy.
    let (store, state, shutdown, dir) = world(&["trades.jsonl"]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    state.events.publish(AppEvent::Fill {
        ts: Utc::now(),
        trade: Box::new(trade("fill-1")),
    });

    let parked = wait_dead_letters(&store, 1).await;
    assert_eq!(
        parked[0].journal, "trades",
        "the MONEY journal must be named, not the generic event log"
    );
    assert_eq!(parked[0].reason, "append_failed");
    assert_eq!(parked[0].payload["id"], "fill-1");
    assert_eq!(parked[0].payload["signature"], "sig-fill-1");
    assert_eq!(parked[0].payload["position_id"], "pos-fill-1");

    // The event log still received the fill: an operator can still see that
    // the trade happened even though its typed row could not be written.
    let mut events = Vec::new();
    for _ in 0..200 {
        events = store.load_events().await.unwrap_or_default();
        if !events.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        events.len(),
        1,
        "the event log must not be lost with the trade row"
    );

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), pump).await;
    cleanup(&dir).await;
}

#[tokio::test]
async fn a_position_row_failure_parks_the_position() {
    let (store, state, shutdown, dir) = world(&["positions.jsonl"]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    state.events.publish(AppEvent::PositionUpdate {
        ts: Utc::now(),
        position: Box::new(position("pos-1")),
    });

    let parked = wait_dead_letters(&store, 1).await;
    assert_eq!(parked[0].journal, "positions");
    assert_eq!(parked[0].payload["id"], "pos-1");
    assert!(store.load_events().await.unwrap_or_default().len() == 1);

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), pump).await;
    cleanup(&dir).await;
}

#[tokio::test]
async fn the_pump_keeps_working_after_a_parked_record() {
    let (store, state, shutdown, dir) = world(&["trades.jsonl"]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    // A failing money row, then a healthy event.
    state.events.publish(AppEvent::Fill {
        ts: Utc::now(),
        trade: Box::new(trade("bad")),
    });
    let _ = wait_dead_letters(&store, 1).await;
    state.events.publish(info("after the failure"));

    let mut events = Vec::new();
    for _ in 0..200 {
        events = store.load_events().await.unwrap_or_default();
        if events.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        events.len(),
        2,
        "one unwritable journal must not poison the pump for every later record"
    );
    // Exactly one record was parked: the healthy one was not.
    assert_eq!(store.load_dead_letters().await.unwrap_or_default().len(), 1);

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), pump).await;
    cleanup(&dir).await;
}

#[tokio::test]
async fn a_consumer_lag_hole_is_declared_with_the_number_of_skipped_events() {
    let (store, state, shutdown, dir) = world(&[]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    // AppState's bus is EventBus::new(2_000), whose broadcast capacity is
    // max(2_000, 64) * 4 = 8_000. Publishing more than that in a tight loop
    // WITHOUT awaiting means the single-threaded runtime cannot schedule the
    // pump at all, so the receiver must overflow. This is a deterministic
    // overflow, not a sleep-and-hope race.
    let overflow = 8_000 + 512;
    for index in 0..overflow {
        state.events.publish(info(&format!("flood-{index}")));
    }
    // Now let the pump run: it observes Lagged(n) and declares the hole.
    let parked = wait_dead_letters(&store, 1).await;
    let gap = parked
        .iter()
        .find(|d| d.reason == "consumer_lagged")
        .unwrap_or_else(|| panic!("a lag hole must be declared, got {parked:?}"));
    assert_eq!(gap.journal, "gap");
    let skipped = gap.payload["skipped_events"]
        .as_u64()
        .expect("skipped_events must be a number");
    assert!(skipped > 0, "the hole must say how much was lost");
    assert!(
        skipped <= overflow as u64,
        "it must not claim more loss than was published"
    );
    // No rows are invented to fill the hole: the journal holds only what was
    // actually received.
    let events = store.load_events().await.unwrap_or_default();
    assert!(
        events.len() < overflow,
        "the gap must remain a gap, not be filled with fabricated rows"
    );

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), pump).await;
    cleanup(&dir).await;
}

#[tokio::test]
async fn shutdown_drains_a_just_published_event() {
    let (store, state, shutdown, dir) = world(&[]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    // Let the pump subscribe before publishing, so the event is really in its
    // receiver rather than published before it existed.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    state.events.publish(info("last words"));
    shutdown.signal("graceful");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), pump).await;

    let events = store.load_events().await.unwrap_or_default();
    let parked = store.load_dead_letters().await.unwrap_or_default();
    assert!(
        messages(&events).iter().any(|m| m == "last words")
            || parked.iter().any(|d| d.payload["message"] == "last words"),
        "an event published before shutdown must be written or parked, never dropped"
    );
    cleanup(&dir).await;
}

#[tokio::test]
async fn an_unwritable_dead_letter_journal_does_not_kill_the_pump() {
    // BOTH the event journal and the dead-letter journal are unwritable. The
    // record is genuinely lost — the pump cannot invent storage — but it must
    // not panic, and it must keep serving later records.
    let (store, state, shutdown, dir) =
        world(&["events.jsonl", bot_core::storage::DEAD_LETTER_FILE]).await;
    let pump = JournalPump::spawn(store.clone(), state.clone(), shutdown.clone());
    subscribed().await;

    state.events.publish(info("lost, but loudly"));
    // Give the pump time to exhaust its retries and fail the dead-letter write.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !pump.is_finished(),
        "the pump must survive a dead-letter failure"
    );

    // Repair the event journal: the pump must still be able to use it.
    tokio::fs::remove_dir_all(dir.join("events.jsonl"))
        .await
        .expect("unblock events");
    state.events.publish(info("recovered"));
    let mut events = Vec::new();
    for _ in 0..200 {
        events = store.load_events().await.unwrap_or_default();
        if !events.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        messages(&events).iter().any(|m| m == "recovered"),
        "the pump must still journal after an unrecoverable record"
    );

    shutdown.signal("test complete");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), pump).await;
    cleanup(&dir).await;
}

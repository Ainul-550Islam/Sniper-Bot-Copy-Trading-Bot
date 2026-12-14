use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Mutex;

use tokio::sync::broadcast;

use crate::models::{BotModule, Position, TokenLaunch, Trade, TradeSource, WalletTrade};

/// Everything that flows through the process.
///
/// One `EventBus` is created at startup and cloned into every module. Modules
/// publish; the Telegram alerter, the WebSocket status feed and the JSONL
/// journal all subscribe.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AppEvent {
    /// Process started / stopped.
    Lifecycle { ts: DateTime<Utc>, message: String },

    /// A module changed state (enabled/disabled/connected…).
    ModuleStatus {
        ts: DateTime<Utc>,
        module: BotModule,
        enabled: bool,
        running: bool,
        connected: bool,
        detail: Option<String>,
    },

    /// Module 1 saw a new token launch.
    Launch {
        ts: DateTime<Utc>,
        launch: Box<TokenLaunch>,
        /// true when the filters let it through to execution.
        accepted: bool,
        reason: Option<String>,
    },

    /// A strategy wants to trade.
    Signal {
        ts: DateTime<Utc>,
        module: BotModule,
        symbol: String,
        side: String,
        reason: String,
        strength: f64,
    },

    /// The risk engine refused a signal.
    RiskRejected {
        ts: DateTime<Utc>,
        module: BotModule,
        symbol: String,
        reason: String,
    },

    /// An order was submitted (or paper-filled).
    OrderSent {
        ts: DateTime<Utc>,
        module: BotModule,
        symbol: String,
        venue: String,
        mode: String,
        quote_amount: f64,
        signature: Option<String>,
        /// Public identity of the signing wallet (never key material). Lets
        /// the persisted transaction claim carry signer attribution for
        /// reconciliation without trusting anything but local config.
        #[serde(default)]
        signer: Option<String>,
        /// Broadcast attempts that led to this submission (executor retry
        /// count; `None` for venues without a broadcast loop).
        #[serde(default)]
        attempts: Option<u8>,
        latency_ms: Option<u64>,
    },

    /// A fill landed.
    Fill {
        ts: DateTime<Utc>,
        trade: Box<Trade>,
    },

    /// A position was opened or updated.
    PositionUpdate {
        ts: DateTime<Utc>,
        position: Box<Position>,
    },

    /// A position was closed.
    PositionClosed {
        ts: DateTime<Utc>,
        position: Box<Position>,
        pnl: f64,
        pnl_pct: f64,
        reason: String,
    },

    /// Module 2 decoded a whale trade.
    WalletTrade {
        ts: DateTime<Utc>,
        trade: Box<WalletTrade>,
    },

    /// Module 3 market snapshot / orderbook tick worth surfacing.
    Polymarket {
        ts: DateTime<Utc>,
        message: String,
        market: Option<String>,
        price: Option<f64>,
    },

    /// Telegram command received.
    Command {
        ts: DateTime<Utc>,
        chat_id: i64,
        user_id: Option<i64>,
        text: String,
        accepted: bool,
        response: Option<String>,
    },

    Error {
        ts: DateTime<Utc>,
        module: Option<BotModule>,
        message: String,
        fatal: bool,
    },

    Info {
        ts: DateTime<Utc>,
        module: Option<BotModule>,
        message: String,
    },

    /// A control-plane / system action for the audit trail (kill switch,
    /// mode change, key rotation, config reload, recovery verdicts…).
    Audit {
        ts: DateTime<Utc>,
        actor: String,
        action: String,
        target: Option<String>,
        outcome: String,
    },
}

impl AppEvent {
    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            AppEvent::Lifecycle { ts, .. }
            | AppEvent::ModuleStatus { ts, .. }
            | AppEvent::Launch { ts, .. }
            | AppEvent::Signal { ts, .. }
            | AppEvent::RiskRejected { ts, .. }
            | AppEvent::OrderSent { ts, .. }
            | AppEvent::Fill { ts, .. }
            | AppEvent::PositionUpdate { ts, .. }
            | AppEvent::PositionClosed { ts, .. }
            | AppEvent::WalletTrade { ts, .. }
            | AppEvent::Polymarket { ts, .. }
            | AppEvent::Command { ts, .. }
            | AppEvent::Error { ts, .. }
            | AppEvent::Info { ts, .. }
            | AppEvent::Audit { ts, .. } => *ts,
        }
    }

    pub fn module(&self) -> Option<BotModule> {
        match self {
            AppEvent::ModuleStatus { module, .. }
            | AppEvent::Signal { module, .. }
            | AppEvent::RiskRejected { module, .. }
            | AppEvent::OrderSent { module, .. } => Some(*module),
            AppEvent::Launch { .. } => Some(BotModule::Sniper),
            AppEvent::Fill { trade, .. } => module_for_source(trade.source),
            AppEvent::PositionUpdate { position, .. }
            | AppEvent::PositionClosed { position, .. } => module_for_source(position.source),
            AppEvent::WalletTrade { .. } => Some(BotModule::Copy),
            AppEvent::Polymarket { .. } => Some(BotModule::Polymarket),
            AppEvent::Command { .. } => Some(BotModule::Telegram),
            AppEvent::Error { module, .. } | AppEvent::Info { module, .. } => *module,
            AppEvent::Lifecycle { .. } | AppEvent::Audit { .. } => None,
        }
    }

    /// Short human-readable line, used by the dashboard feed and logs.
    pub fn summary(&self) -> String {
        match self {
            AppEvent::Lifecycle { message, .. } => format!("lifecycle: {message}"),
            AppEvent::ModuleStatus {
                module,
                running,
                connected,
                ..
            } => {
                format!("module {module}: running={running} connected={connected}")
            }
            AppEvent::Launch {
                launch,
                accepted,
                reason,
                ..
            } => {
                let r = reason.clone().unwrap_or_default();
                format!(
                    "launch {} ({}) accepted={accepted} {r}",
                    launch.symbol, launch.mint
                )
            }
            AppEvent::Signal {
                module,
                symbol,
                side,
                reason,
                ..
            } => {
                format!("signal {module} {side} {symbol}: {reason}")
            }
            AppEvent::RiskRejected {
                module,
                symbol,
                reason,
                ..
            } => {
                format!("risk rejected {module} {symbol}: {reason}")
            }
            AppEvent::OrderSent {
                module,
                symbol,
                venue,
                mode,
                quote_amount,
                signature,
                latency_ms,
                ..
            } => {
                let sig = signature.clone().unwrap_or_else(|| "n/a".into());
                let lat = latency_ms.map(|l| format!(" in {l}ms")).unwrap_or_default();
                format!(
                    "order {module} {symbol} {quote_amount} via {venue} [{mode}]{lat} sig={sig}"
                )
            }
            AppEvent::Fill { trade, .. } => format!(
                "fill {} {} {} in={} out={} price={}",
                trade.source,
                trade.side_str(),
                trade.symbol_display,
                trade.amount_in,
                trade.amount_out,
                trade.price
            ),
            AppEvent::PositionUpdate { position, .. } => format!(
                "position {} qty={} entry={} mark={} upnl={:.4}",
                position.symbol_display,
                position.qty,
                position.avg_entry,
                position.last_mark,
                position.unrealised()
            ),
            AppEvent::PositionClosed {
                position,
                pnl,
                pnl_pct,
                reason,
                ..
            } => format!(
                "closed {} pnl={pnl:.4} ({pnl_pct:.1}%) reason={reason}",
                position.symbol_display
            ),
            AppEvent::WalletTrade { trade, .. } => format!(
                "whale {} {} {} sol={} mint={}",
                trade.wallet,
                trade.side_str(),
                trade.symbol.clone().unwrap_or_default(),
                trade.sol_amount,
                trade.mint
            ),
            AppEvent::Polymarket {
                message,
                market,
                price,
                ..
            } => {
                let m = market.clone().unwrap_or_default();
                let p = price.map(|p| format!(" price={p}")).unwrap_or_default();
                format!("polymarket {m}{p}: {message}")
            }
            AppEvent::Command {
                chat_id,
                text,
                accepted,
                ..
            } => {
                format!("telegram chat={chat_id} accepted={accepted} cmd={text}")
            }
            AppEvent::Error {
                module,
                message,
                fatal,
                ..
            } => {
                let m = module
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "core".into());
                format!("ERROR [{m}] fatal={fatal}: {message}")
            }
            AppEvent::Info {
                module, message, ..
            } => {
                let m = module
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "core".into());
                format!("info [{m}]: {message}")
            }
            AppEvent::Audit {
                actor,
                action,
                target,
                outcome,
                ..
            } => {
                let t = target.as_deref().unwrap_or("-");
                format!("audit [{outcome}] {actor} {action} {t}")
            }
        }
    }

    pub fn is_alert(&self) -> bool {
        matches!(
            self,
            AppEvent::Fill { .. }
                | AppEvent::PositionClosed { .. }
                | AppEvent::RiskRejected { .. }
                | AppEvent::Error { .. }
        )
    }
}

fn module_for_source(source: TradeSource) -> Option<BotModule> {
    match source {
        TradeSource::Sniper => Some(BotModule::Sniper),
        TradeSource::Copy => Some(BotModule::Copy),
        TradeSource::Polymarket => Some(BotModule::Polymarket),
        TradeSource::Manual | TradeSource::Risk => None,
    }
}

/// Convenience accessors used by `summary()`.
pub trait SideStr {
    fn side_str(&self) -> String;
}

impl SideStr for Trade {
    fn side_str(&self) -> String {
        match self.side {
            crate::models::PositionSide::Long => "BUY".into(),
            crate::models::PositionSide::Short => "SELL".into(),
        }
    }
}

impl SideStr for WalletTrade {
    fn side_str(&self) -> String {
        match self.side {
            crate::models::PositionSide::Long => "BUY".into(),
            crate::models::PositionSide::Short => "SELL".into(),
        }
    }
}

/// A clonable fan-out channel plus a bounded ring buffer of recent events.
///
/// Ordering contract: the ring buffer is appended in the SAME order the
/// events are handed to subscribers, and `recent()` returns that order
/// (oldest first, newest last). Both the append and the fan-out happen inside
/// one short synchronous critical section, so two concurrent publishers can
/// never interleave "subscribers saw A then B" with "the ring recorded B then
/// A". The lock is a `std` mutex on purpose: it is never held across an await
/// and `publish` must stay callable from non-async contexts.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Arc<AppEvent>>,
    recent: Arc<Mutex<Vec<Arc<AppEvent>>>>,
    capacity: usize,
    /// Monotonic count of events accepted by this bus (every publish, whether
    /// or not anybody was subscribed). Consumers compare their own observed
    /// count against this to detect that they missed events.
    published: Arc<AtomicU64>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        // The channel capacity is deliberately larger than the ring buffer:
        // slow subscribers should lag, not wedge the publishers.
        let (tx, _rx) = broadcast::channel(capacity.max(64) * 4);
        EventBus {
            tx,
            recent: Arc::new(Mutex::new(Vec::with_capacity(capacity.max(64)))),
            capacity: capacity.max(64),
            published: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<AppEvent>> {
        self.tx.subscribe()
    }

    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Total events this bus has accepted, across every publisher.
    pub fn published_total(&self) -> u64 {
        self.published.load(AtomicOrdering::SeqCst)
    }

    /// Publish an event. Returns the number of receivers it reached.
    /// A publish never fails: if nobody is listening the event is still
    /// recorded in the ring buffer (the durable consumers read the journal,
    /// the dashboard reads the ring).
    pub fn publish(&self, event: AppEvent) -> usize {
        self.record_and_send(event)
    }

    /// Synchronous publish for use inside async contexts that must not spawn.
    ///
    /// Identical to [`EventBus::publish`], including the ring append: an event
    /// published here is visible to `recent()` exactly like any other. It used
    /// to skip the ring, which made the dashboard's "recent events" view
    /// silently incomplete for every caller on this path.
    pub fn publish_now(&self, event: AppEvent) -> usize {
        self.record_and_send(event)
    }

    /// The one publish path: append to the ring and fan out under one lock so
    /// the two orders can never diverge.
    fn record_and_send(&self, event: AppEvent) -> usize {
        let arc = Arc::new(event);
        let mut buf = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        buf.push(arc.clone());
        if buf.len() > self.capacity {
            let overflow = buf.len() - self.capacity;
            buf.drain(0..overflow);
        }
        self.published.fetch_add(1, AtomicOrdering::SeqCst);
        // `broadcast::send` is synchronous and non-blocking: it copies the
        // Arc into each receiver's slot. Holding the ring lock across it is
        // what makes ring order == delivery order.
        let n = self.tx.send(arc).unwrap_or(0);
        drop(buf);
        n
    }

    /// Most recent events, newest last. `limit` caps the returned slice.
    pub async fn recent(&self, limit: usize) -> Vec<AppEvent> {
        let buf = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let start = buf.len().saturating_sub(limit.max(1));
        buf[start..].iter().map(|e| (**e).clone()).collect()
    }

    /// How many events the ring currently holds (bounded by the capacity).
    pub fn recent_len(&self) -> usize {
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub async fn clear_recent(&self) {
        self.recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl Default for EventBus {
    fn default() -> Self {
        EventBus::new(2_000)
    }
}

#[cfg(test)]
mod source_attribution_tests {
    use super::*;
    use crate::models::{ExecutionMode, PositionSide, TradeSource, Venue};

    #[test]
    fn fill_and_position_module_follow_their_actual_source() {
        for (source, expected) in [
            (TradeSource::Sniper, Some(BotModule::Sniper)),
            (TradeSource::Copy, Some(BotModule::Copy)),
            (TradeSource::Polymarket, Some(BotModule::Polymarket)),
            (TradeSource::Manual, None),
            (TradeSource::Risk, None),
        ] {
            let trade = Trade {
                id: "t".into(),
                ts: Utc::now(),
                source,
                venue: Venue::Paper,
                mode: ExecutionMode::Paper,
                side: PositionSide::Long,
                symbol: "mint".into(),
                symbol_display: "mint".into(),
                amount_in: 1.0,
                amount_out: 1.0,
                quote_symbol: "SOL".into(),
                price: 1.0,
                fee: 0.0,
                slippage_bps: 0,
                signature: None,
                position_id: None,
                note: None,
                latency_ms: None,
            };
            let fill = AppEvent::Fill {
                ts: Utc::now(),
                trade: Box::new(trade),
            };
            let p = Position::new(
                "p".into(),
                source,
                Venue::Paper,
                ExecutionMode::Paper,
                "mint".into(),
                "mint".into(),
                "SOL".into(),
            );
            let update = AppEvent::PositionUpdate {
                ts: Utc::now(),
                position: Box::new(p.clone()),
            };
            let close = AppEvent::PositionClosed {
                ts: Utc::now(),
                position: Box::new(p),
                pnl: 0.0,
                pnl_pct: 0.0,
                reason: "test".into(),
            };
            assert_eq!(fill.module(), expected, "fill source {source:?}");
            assert_eq!(
                update.module(),
                expected,
                "position update source {source:?}"
            );
            assert_eq!(close.module(), expected, "position close source {source:?}");
        }
    }
}

#[cfg(test)]
mod ring_ordering_tests {
    use super::*;

    fn info(message: &str) -> AppEvent {
        AppEvent::Info {
            ts: Utc::now(),
            module: None,
            message: message.into(),
        }
    }

    fn message_of(e: &AppEvent) -> String {
        match e {
            AppEvent::Info { message, .. } => message.clone(),
            other => panic!("expected Info, got {other:?}"),
        }
    }

    /// `publish_now` used to skip the ring entirely, so every event on that
    /// path was invisible to the dashboard's recent-events view.
    #[tokio::test]
    async fn publish_now_is_recorded_in_the_ring_like_publish() {
        let bus = EventBus::new(64);
        bus.publish(info("a"));
        bus.publish_now(info("b"));
        bus.publish(info("c"));
        let recent: Vec<String> = bus.recent(10).await.iter().map(message_of).collect();
        assert_eq!(recent, vec!["a", "b", "c"]);
        assert_eq!(bus.recent_len(), 3);
        assert_eq!(bus.published_total(), 3);
    }

    /// The ring append used to be `tokio::spawn`ed, so the recorded order was
    /// scheduler-dependent. Sequential publishes must be recorded in order.
    #[tokio::test]
    async fn sequential_publishes_keep_their_order_without_yielding() {
        let bus = EventBus::new(64);
        for i in 0..32 {
            bus.publish(info(&format!("e{i}")));
        }
        // No yield / no await between publish and read: a spawned append would
        // still be pending here and the ring would be empty.
        let recent: Vec<String> = bus.recent(64).await.iter().map(message_of).collect();
        let expected: Vec<String> = (0..32).map(|i| format!("e{i}")).collect();
        assert_eq!(recent, expected);
    }

    /// Under concurrent publishers, subscribers and the ring must agree on
    /// ONE order. 4 threads × 16 events = 64, which fits both the ring (64)
    /// and the channel (64 × 4), so nothing lags and the comparison is exact.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_publishers_agree_between_ring_and_subscribers() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut producers = Vec::new();
        for t in 0..4 {
            let bus2 = bus.clone();
            let b = barrier.clone();
            producers.push(tokio::task::spawn_blocking(move || {
                b.wait();
                for i in 0..16 {
                    bus2.publish(info(&format!("t{t}-{i}")));
                }
            }));
        }
        for p in producers {
            p.await.unwrap();
        }
        let mut delivered = Vec::new();
        while let Ok(e) = rx.try_recv() {
            delivered.push(message_of(&e));
        }
        let ring: Vec<String> = bus.recent(64).await.iter().map(message_of).collect();
        assert_eq!(delivered.len(), 64, "no event may be lost or lagged here");
        assert_eq!(
            ring, delivered,
            "ring order must equal subscriber delivery order"
        );
        // Each producer's own events stay in its own publication order.
        for t in 0..4 {
            let own: Vec<&String> = ring
                .iter()
                .filter(|m| m.starts_with(&format!("t{t}-")))
                .collect();
            let expected: Vec<String> = (0..16).map(|i| format!("t{t}-{i}")).collect();
            assert_eq!(own.into_iter().cloned().collect::<Vec<String>>(), expected);
        }
        assert_eq!(bus.published_total(), 64);
    }

    #[tokio::test]
    async fn ring_is_bounded_and_keeps_the_newest() {
        let bus = EventBus::new(64);
        for i in 0..200 {
            bus.publish(info(&format!("e{i}")));
        }
        assert_eq!(bus.recent_len(), 64);
        let recent: Vec<String> = bus.recent(200).await.iter().map(message_of).collect();
        assert_eq!(recent.len(), 64);
        assert_eq!(recent.first().map(String::as_str), Some("e136"));
        assert_eq!(recent.last().map(String::as_str), Some("e199"));
        assert_eq!(bus.published_total(), 200);
    }

    /// Publishing with no subscribers still records history and never panics.
    #[tokio::test]
    async fn publish_without_subscribers_still_records() {
        let bus = EventBus::new(64);
        assert_eq!(bus.receiver_count(), 0);
        assert_eq!(bus.publish(info("nobody listening")), 0);
        assert_eq!(bus.recent_len(), 1);
        bus.clear_recent().await;
        assert_eq!(bus.recent_len(), 0);
        // The monotonic counter is not reset by clearing the view.
        assert_eq!(bus.published_total(), 1);
    }
}

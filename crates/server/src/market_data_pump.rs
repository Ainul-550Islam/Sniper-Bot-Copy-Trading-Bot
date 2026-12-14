//! Candle persistence pump — the WRITER half of public market data
//! (Part A batch 12).
//!
//! Batch 11 added the read side (`CandlePanelSource` over `market_candles`,
//! 0083). This is the loop that actually fills that table:
//!
//! ```text
//! verified tape adapter --TradeTick--> OhlcAggregator --take_dirty--> market_candles
//! ```
//!
//! Honesty rules enforced here, not left to the caller:
//!
//! * **No tick source ships in this build.** The ingress is a bounded channel;
//!   until a verified tape/chain adapter sends ticks, nothing is aggregated and
//!   nothing is written. The pump never synthesizes a trade, a price, or a
//!   bucket, and it never gap-fills on its own authority (the aggregator's
//!   `gap_fill` flag governs that, and such buckets stay marked `is_gap_fill`).
//! * **A failed write is not a success.** `take_dirty` clears the dirty marks,
//!   so drained candles are held in a bounded retry set until a write is
//!   confirmed. A partial write is treated as unconfirmed and retried (the
//!   repo upsert is idempotent on `(mint, timeframe, bucket_start_ms)`).
//! * **Dropping is always counted.** Retry-set overflow evicts the oldest
//!   buckets and reports how many were dropped; it never silently truncates.
//! * **Not money.** This path only writes public market observations. It never
//!   signs, submits, or touches a tenant balance.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bot_core::config::MarketDataConfig;
use bot_core::db::market_candles::MarketCandleRepo;
use bot_core::lifecycle::Shutdown;
use bot_core::market_data::ohlc::{Candle, OhlcAggregator, OhlcError, Timeframe, TradeTick};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Hard bound on the unconfirmed retry set. Overflow evicts oldest buckets and
/// is reported, never silent.
pub const MAX_PENDING_CANDLES: usize = 50_000;

/// A storage failure. The message is the backend's own text — never a guess
/// about whether the write landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandleWriteError(pub String);

impl std::fmt::Display for CandleWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "candle store unavailable: {}", self.0)
    }
}

impl std::error::Error for CandleWriteError {}

/// Where confirmed candles go. Implemented by the real repo below and by fakes
/// in tests, so write-failure behaviour is provable without PostgreSQL.
#[async_trait]
pub trait CandleSink: Send + Sync {
    /// Upsert a batch. `Ok(n)` must be the number of rows actually written;
    /// anything else is treated as unconfirmed by the pump.
    async fn write(&self, candles: &[Candle]) -> Result<usize, CandleWriteError>;
    /// Delete buckets that ended before `cutoff_ms`.
    async fn prune_before(&self, cutoff_ms: i64) -> Result<u64, CandleWriteError>;
}

#[async_trait]
impl CandleSink for MarketCandleRepo {
    async fn write(&self, candles: &[Candle]) -> Result<usize, CandleWriteError> {
        self.upsert_batch(candles)
            .await
            .map_err(|e| CandleWriteError(e.to_string()))
    }

    async fn prune_before(&self, cutoff_ms: i64) -> Result<u64, CandleWriteError> {
        MarketCandleRepo::prune_before(self, cutoff_ms)
            .await
            .map_err(|e| CandleWriteError(e.to_string()))
    }
}

/// Why a tick could not be handed to the pump. A caller MUST NOT report the
/// trade as persisted when this is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestError {
    /// The pump is gone (shut down). Nothing will be written.
    Closed,
    /// The bounded queue is full. The tick was NOT accepted.
    Backpressure,
}

impl std::fmt::Display for IngestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IngestError::Closed => write!(f, "candle pump closed"),
            IngestError::Backpressure => write!(f, "candle pump queue full"),
        }
    }
}

impl std::error::Error for IngestError {}

/// Clone-able ingress for a verified tape adapter. Non-blocking on purpose: a
/// feed must never be stalled by storage, and a refused tick is reported.
#[derive(Clone)]
pub struct TickIngest {
    tx: mpsc::Sender<TradeTick>,
}

impl TickIngest {
    /// Offer one observed trade. Never blocks, never retries silently.
    pub fn offer(&self, tick: TradeTick) -> Result<(), IngestError> {
        self.tx.try_send(tick).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => IngestError::Backpressure,
            mpsc::error::TrySendError::Closed(_) => IngestError::Closed,
        })
    }
}

/// Cumulative counters. Every refusal and every drop is visible here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PumpStats {
    pub ticks_accepted: usize,
    pub ticks_applied: usize,
    pub ticks_corrected: usize,
    pub ticks_refused: usize,
    pub ticks_invalid: usize,
    pub gap_filled: usize,
    pub gaps_skipped: usize,
    pub candles_written: usize,
    pub candles_invalid: usize,
    pub write_failures: usize,
    pub write_unconfirmed: usize,
    pub not_persisted: usize,
    pub pending_dropped: usize,
    pub pruned_memory: usize,
    pub pruned_store: u64,
    pub prune_failures: usize,
}

/// What one flush pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushOutcome {
    pub written: usize,
    pub retained: usize,
    pub invalid: usize,
    pub not_persisted: usize,
    pub dropped: usize,
    pub failed: bool,
}

type CandleKey = (String, Timeframe, i64);

/// Aggregates observed trades and persists confirmed buckets.
pub struct CandlePump {
    aggregator: OhlcAggregator,
    sink: Option<Arc<dyn CandleSink>>,
    rx: mpsc::Receiver<TradeTick>,
    flush_interval: Duration,
    retention_ms: i64,
    pending: BTreeMap<CandleKey, Candle>,
    stats: PumpStats,
}

impl CandlePump {
    /// Build a pump. `sink = None` means in-memory ring only (config
    /// `market_data.persist = false`); drained candles are then counted as
    /// `not_persisted` rather than buffered forever.
    pub fn new(
        cfg: &MarketDataConfig,
        sink: Option<Arc<dyn CandleSink>>,
        rx: mpsc::Receiver<TradeTick>,
    ) -> Result<Self, OhlcError> {
        let flush_secs = cfg.flush_interval_secs.max(1);
        Ok(CandlePump {
            aggregator: OhlcAggregator::new(cfg)?,
            sink,
            rx,
            flush_interval: Duration::from_secs(flush_secs),
            retention_ms: i64::try_from(cfg.retention_days)
                .unwrap_or(i64::MAX)
                .saturating_mul(86_400_000),
            pending: BTreeMap::new(),
            stats: PumpStats::default(),
        })
    }

    /// Bounded ingress channel. The returned handle is what a tape adapter
    /// sends to; dropping every handle closes the pump after a final flush.
    pub fn channel(capacity: usize) -> (TickIngest, mpsc::Receiver<TradeTick>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (TickIngest { tx }, rx)
    }

    /// Spawn the pump and hand back its ingress.
    pub fn spawn(
        cfg: &MarketDataConfig,
        sink: Option<Arc<dyn CandleSink>>,
        shutdown: Arc<Shutdown>,
    ) -> Result<(TickIngest, tokio::task::JoinHandle<()>), OhlcError> {
        let (ingest, rx) = Self::channel(4096);
        let pump = Self::new(cfg, sink, rx)?;
        let handle = tokio::spawn(async move { pump.run(shutdown).await });
        Ok((ingest, handle))
    }

    pub fn stats(&self) -> &PumpStats {
        &self.stats
    }

    /// Unconfirmed buckets held for retry.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Fold one observed trade into the in-memory buckets.
    pub fn ingest(&mut self, tick: TradeTick) {
        self.stats.ticks_accepted += 1;
        match self.aggregator.apply(&tick) {
            Ok(report) => {
                self.stats.ticks_applied += report.applied();
                self.stats.ticks_corrected += report.corrections();
                self.stats.ticks_refused += report.refused();
                self.stats.gap_filled += report.gap_filled;
                self.stats.gaps_skipped += report.gaps_skipped;
            }
            Err(e) => {
                // An invalid tick is refused, never coerced into a bucket.
                self.stats.ticks_invalid += 1;
                debug!(error = %e, mint = %tick.mint, "trade tick refused");
            }
        }
    }

    /// Drain changed buckets and write them. On failure the batch is retained
    /// for the next pass; nothing is reported as written unless the sink
    /// confirmed the whole batch.
    pub async fn flush_once(&mut self) -> FlushOutcome {
        let dirty = self.aggregator.take_dirty();
        for candle in dirty {
            let key = (
                candle.mint.clone(),
                candle.timeframe,
                candle.bucket_start_ms,
            );
            // Newest observation of a bucket wins.
            self.pending.insert(key, candle);
        }

        let mut outcome = FlushOutcome::default();
        if self.pending.is_empty() {
            return outcome;
        }

        // Validate before writing: an invalid bucket is never persisted.
        let mut batch: Vec<Candle> = Vec::with_capacity(self.pending.len());
        let mut invalid_keys: Vec<CandleKey> = Vec::new();
        for (key, candle) in &self.pending {
            match candle.validate() {
                Ok(()) => batch.push(candle.clone()),
                Err(e) => {
                    debug!(error = %e, mint = %key.0, "invalid candle refused");
                    invalid_keys.push(key.clone());
                }
            }
        }
        for key in &invalid_keys {
            self.pending.remove(key);
        }
        outcome.invalid = invalid_keys.len();
        self.stats.candles_invalid += invalid_keys.len();

        if batch.is_empty() {
            return outcome;
        }

        let Some(sink) = self.sink.clone() else {
            // In-memory-only mode: the ring is the product. Count it honestly.
            outcome.not_persisted = batch.len();
            self.stats.not_persisted += batch.len();
            self.pending.clear();
            return outcome;
        };

        let expected = batch.len();
        match sink.write(&batch).await {
            Ok(n) if n == expected => {
                outcome.written = n;
                self.stats.candles_written += n;
                self.pending.clear();
            }
            Ok(n) => {
                // Fewer rows than sent: which ones landed is unknown. Keep the
                // whole batch; the upsert is idempotent.
                outcome.retained = self.pending.len();
                outcome.failed = true;
                self.stats.write_unconfirmed += 1;
                warn!(
                    expected,
                    confirmed = n,
                    "candle write unconfirmed; batch retained for retry"
                );
            }
            Err(e) => {
                outcome.retained = self.pending.len();
                outcome.failed = true;
                self.stats.write_failures += 1;
                warn!(error = %e, "candle write failed; batch retained for retry");
            }
        }

        outcome.dropped = self.bound_pending();
        outcome
    }

    /// Bound the retry set, evicting oldest buckets first and counting them.
    fn bound_pending(&mut self) -> usize {
        if self.pending.len() <= MAX_PENDING_CANDLES {
            return 0;
        }
        let excess = self.pending.len() - MAX_PENDING_CANDLES;
        let keys: Vec<CandleKey> = self.pending.keys().take(excess).cloned().collect();
        for key in keys {
            self.pending.remove(&key);
        }
        self.stats.pending_dropped += excess;
        warn!(
            dropped = excess,
            "candle retry set overflowed; oldest buckets dropped"
        );
        excess
    }

    /// Drop expired buckets from memory and (when attached) from the store.
    pub async fn prune_once(&mut self, now_ms: i64) {
        let report = self.aggregator.prune(now_ms);
        self.stats.pruned_memory += report.expired;
        if self.retention_ms <= 0 {
            return;
        }
        let Some(sink) = self.sink.clone() else {
            return;
        };
        let cutoff = now_ms.saturating_sub(self.retention_ms);
        match sink.prune_before(cutoff).await {
            Ok(n) => self.stats.pruned_store += n,
            Err(e) => {
                self.stats.prune_failures += 1;
                warn!(error = %e, "candle retention prune failed");
            }
        }
    }

    /// Run until shutdown or until every ingress handle is dropped. A final
    /// flush is attempted either way.
    pub async fn run(mut self, shutdown: Arc<Shutdown>) {
        let mut flush = tokio::time::interval(self.flush_interval);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut prune = tokio::time::interval(Duration::from_secs(300));
        prune.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        info!(
            persisted = self.sink.is_some(),
            timeframes = ?self.aggregator.timeframes(),
            "candle pump started (no tape source ships in this build; it writes \
             only what a verified adapter sends)"
        );

        loop {
            tokio::select! {
                _ = shutdown.wait() => {
                    let outcome = self.flush_once().await;
                    info!(?outcome, "candle pump shutting down");
                    break;
                }
                tick = self.rx.recv() => {
                    match tick {
                        Some(tick) => self.ingest(tick),
                        None => {
                            let outcome = self.flush_once().await;
                            info!(?outcome, "candle ingress closed; pump exiting");
                            break;
                        }
                    }
                }
                _ = flush.tick() => {
                    let outcome = self.flush_once().await;
                    if outcome.written > 0 || outcome.failed {
                        debug!(?outcome, "candle flush");
                    }
                }
                _ = prune.tick() => {
                    self.prune_once(chrono::Utc::now().timestamp_millis()).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn cfg() -> MarketDataConfig {
        MarketDataConfig {
            candles_enabled: true,
            timeframes: vec!["1m".into()],
            gap_fill: false,
            ..MarketDataConfig::default()
        }
    }

    fn tick(id: &str, ts_ms: i64, quote_raw: i64) -> TradeTick {
        TradeTick {
            mint: "Mint1111111111111111111111111111111111111111".into(),
            trade_id: id.into(),
            ts_ms,
            base_raw: 1_000_000_000,
            quote_raw,
            base_decimals: 9,
            quote_decimals: 9,
            source: "test-tape".into(),
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        batches: Mutex<Vec<Vec<Candle>>>,
        pruned: Mutex<Vec<i64>>,
    }

    #[async_trait]
    impl CandleSink for RecordingSink {
        async fn write(&self, candles: &[Candle]) -> Result<usize, CandleWriteError> {
            self.batches.lock().unwrap().push(candles.to_vec());
            Ok(candles.len())
        }
        async fn prune_before(&self, cutoff_ms: i64) -> Result<u64, CandleWriteError> {
            self.pruned.lock().unwrap().push(cutoff_ms);
            Ok(3)
        }
    }

    /// Fails the first `fail_first` writes, then confirms — proves retry.
    struct FlakySink {
        calls: Mutex<usize>,
        fail_first: usize,
        written: Mutex<Vec<Candle>>,
    }

    #[async_trait]
    impl CandleSink for FlakySink {
        async fn write(&self, candles: &[Candle]) -> Result<usize, CandleWriteError> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            if *calls <= self.fail_first {
                return Err(CandleWriteError("pool timed out".into()));
            }
            self.written.lock().unwrap().extend_from_slice(candles);
            Ok(candles.len())
        }
        async fn prune_before(&self, _cutoff_ms: i64) -> Result<u64, CandleWriteError> {
            Ok(0)
        }
    }

    #[tokio::test]
    async fn flush_writes_observed_candles_with_provenance() {
        let sink = Arc::new(RecordingSink::default());
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump =
            CandlePump::new(&cfg(), Some(sink.clone() as Arc<dyn CandleSink>), rx).unwrap();

        pump.ingest(tick("a", 1_700_000_000_000, 2_000_000_000));
        pump.ingest(tick("b", 1_700_000_010_000, 3_000_000_000));
        let outcome = pump.flush_once().await;

        assert_eq!(outcome.written, 1, "both trades land in one 1m bucket");
        assert!(!outcome.failed);
        assert_eq!(pump.pending_len(), 0);
        let batches = sink.batches.lock().unwrap();
        let candle = &batches[0][0];
        assert_eq!(candle.trade_count, 2);
        assert_eq!(candle.source, "test-tape");
        assert!(!candle.is_gap_fill);
        assert_eq!(candle.last_trade_ts_ms, Some(1_700_000_010_000));
        assert_eq!(pump.stats().candles_written, 1);
    }

    #[tokio::test]
    async fn write_failure_retains_batch_and_next_pass_confirms_it() {
        let sink = Arc::new(FlakySink {
            calls: Mutex::new(0),
            fail_first: 1,
            written: Mutex::new(Vec::new()),
        });
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump =
            CandlePump::new(&cfg(), Some(sink.clone() as Arc<dyn CandleSink>), rx).unwrap();

        pump.ingest(tick("a", 1_700_000_000_000, 2_000_000_000));
        let first = pump.flush_once().await;
        assert!(first.failed, "a failed write is never a success");
        assert_eq!(first.written, 0);
        assert_eq!(pump.pending_len(), 1, "batch kept for retry");
        assert_eq!(pump.stats().write_failures, 1);
        assert_eq!(pump.stats().candles_written, 0);

        let second = pump.flush_once().await;
        assert_eq!(second.written, 1);
        assert_eq!(pump.pending_len(), 0);
        assert_eq!(sink.written.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn partial_write_is_unconfirmed_not_success() {
        struct PartialSink;
        #[async_trait]
        impl CandleSink for PartialSink {
            async fn write(&self, _candles: &[Candle]) -> Result<usize, CandleWriteError> {
                Ok(0)
            }
            async fn prune_before(&self, _c: i64) -> Result<u64, CandleWriteError> {
                Ok(0)
            }
        }
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump = CandlePump::new(
            &cfg(),
            Some(Arc::new(PartialSink) as Arc<dyn CandleSink>),
            rx,
        )
        .unwrap();
        pump.ingest(tick("a", 1_700_000_000_000, 2_000_000_000));
        let outcome = pump.flush_once().await;
        assert!(outcome.failed);
        assert_eq!(outcome.written, 0);
        assert_eq!(pump.stats().write_unconfirmed, 1);
        assert_eq!(pump.pending_len(), 1);
    }

    #[tokio::test]
    async fn without_a_sink_nothing_is_claimed_as_persisted() {
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump = CandlePump::new(&cfg(), None, rx).unwrap();
        pump.ingest(tick("a", 1_700_000_000_000, 2_000_000_000));
        let outcome = pump.flush_once().await;
        assert_eq!(outcome.written, 0);
        assert_eq!(outcome.not_persisted, 1);
        assert_eq!(pump.stats().candles_written, 0);
        assert_eq!(pump.stats().not_persisted, 1);
        assert_eq!(pump.pending_len(), 0);
    }

    #[tokio::test]
    async fn duplicate_trade_id_does_not_inflate_the_bucket() {
        let sink = Arc::new(RecordingSink::default());
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump =
            CandlePump::new(&cfg(), Some(sink.clone() as Arc<dyn CandleSink>), rx).unwrap();
        pump.ingest(tick("same", 1_700_000_000_000, 2_000_000_000));
        pump.ingest(tick("same", 1_700_000_000_000, 2_000_000_000));
        pump.flush_once().await;
        let batches = sink.batches.lock().unwrap();
        assert_eq!(batches[0][0].trade_count, 1);
    }

    #[tokio::test]
    async fn invalid_tick_is_refused_and_counted() {
        let (_ingest, rx) = CandlePump::channel(8);
        let mut pump = CandlePump::new(&cfg(), None, rx).unwrap();
        let mut bad = tick("bad", 1_700_000_000_000, 2_000_000_000);
        bad.base_raw = 0;
        pump.ingest(bad);
        assert_eq!(pump.stats().ticks_invalid, 1);
        assert_eq!(pump.stats().ticks_applied, 0);
        let outcome = pump.flush_once().await;
        assert_eq!(outcome.written, 0);
        assert_eq!(outcome.not_persisted, 0);
    }

    #[tokio::test]
    async fn retention_prunes_memory_and_store() {
        let sink = Arc::new(RecordingSink::default());
        let (_ingest, rx) = CandlePump::channel(8);
        let mut cfg = cfg();
        cfg.retention_days = 1;
        let mut pump =
            CandlePump::new(&cfg, Some(sink.clone() as Arc<dyn CandleSink>), rx).unwrap();
        let now = 1_700_000_000_000i64;
        pump.prune_once(now).await;
        assert_eq!(pump.stats().pruned_store, 3);
        assert_eq!(
            sink.pruned.lock().unwrap()[0],
            now - 86_400_000,
            "cutoff is exactly retention_days back"
        );
    }

    #[tokio::test]
    async fn closed_pump_refuses_ticks_instead_of_claiming_persistence() {
        let (ingest, rx) = CandlePump::channel(1);
        drop(rx);
        assert_eq!(
            ingest.offer(tick("a", 1_700_000_000_000, 1)),
            Err(IngestError::Closed)
        );
    }

    #[tokio::test]
    async fn full_queue_reports_backpressure() {
        let (ingest, _rx) = CandlePump::channel(1);
        assert!(ingest.offer(tick("a", 1_700_000_000_000, 1)).is_ok());
        assert_eq!(
            ingest.offer(tick("b", 1_700_000_000_000, 1)),
            Err(IngestError::Backpressure)
        );
    }
}

//! Integer OHLC candles built from the observed trade tape.
//!
//! Contract (mirrors `migrations/0083_market_candles.sql` column for column):
//!
//! * **Integer only.** Prices are MICROS of quote per one whole base token,
//!   volumes are raw base units and quote micros. No `f64` participates in
//!   any arithmetic here; the single float boundary in the codebase stays
//!   `billing::platform_fee::micros_to_units`, for display.
//! * **Nothing is invented.** A bucket with no trades is either absent or an
//!   explicitly flat `is_gap_fill` candle carried forward from the previous
//!   close, with `trade_count = 0` and zero volume. A gap candle is a
//!   rendering convenience, never evidence of activity.
//! * **A late trade corrects history, it does not rewrite it silently.** A
//!   trade that arrives out of order is folded into its own bucket and
//!   increments `correction_count`, so a chart can explain why a historical
//!   candle changed. Corrections are bounded by `late_correction_ms`.
//! * **Refuse rather than guess.** Malformed input, an out-of-range decimal
//!   count, an overflowing price, a trade older than the correction window,
//!   or a bucket that has already been evicted are all reported, never
//!   silently dropped or approximated.
//!
//! The input is the RAW tape. The `models::Trade` struct carries `f64`
//! amounts for display and PnL; it is deliberately NOT a candle source,
//! because converting a float back into raw units would invent precision the
//! venue never reported.
//!
//! Ordering inside one millisecond is arrival order: the first trade seen at
//! the earliest timestamp is the open, the last trade seen at the latest
//! timestamp is the close. Same tape + same arrival order ⇒ same candles.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::MarketDataConfig;

/// Micros per whole unit. Prices and quote volumes are expressed in these.
pub const MICROS: i128 = 1_000_000;

/// Largest decimal count the price math accepts. This is a bound on the
/// arithmetic (i128 intermediates), not a claim about what a chain allows;
/// anything above it is refused instead of silently overflowing.
pub const MAX_DECIMALS: u8 = 18;

/// Why a tick or a configuration was refused. Labels are stable and closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OhlcError {
    /// `mint` was empty or whitespace.
    EmptyMint,
    /// `trade_id` was empty — without an identity a replay cannot be deduped.
    EmptyTradeId,
    /// `source` was empty — every candle must name the tape it came from.
    EmptySource,
    /// Base size must be strictly positive.
    NonPositiveBase,
    /// Quote size must not be negative.
    NegativeQuote,
    /// Timestamps are Unix milliseconds and must not be negative.
    NegativeTimestamp,
    /// Decimal count above [`MAX_DECIMALS`].
    DecimalsOutOfRange,
    /// The price does not fit in `bigint` micros.
    PriceOverflow,
    /// A volume does not fit in `bigint`.
    VolumeOverflow,
    /// More trades in one bucket than `integer` can count.
    TradeCountOverflow,
    /// No timeframe configured, or an unknown timeframe label.
    InvalidTimeframe,
    /// `max_buckets_per_series` was zero.
    InvalidCapacity,
    /// A candle contradicts the storage contract (low > high, open/close
    /// outside the range, or a gap bucket claiming activity).
    InconsistentCandle,
}

impl OhlcError {
    /// Stable label (metrics, API payloads, logs).
    pub fn as_str(&self) -> &'static str {
        match self {
            OhlcError::EmptyMint => "empty_mint",
            OhlcError::EmptyTradeId => "empty_trade_id",
            OhlcError::EmptySource => "empty_source",
            OhlcError::NonPositiveBase => "non_positive_base",
            OhlcError::NegativeQuote => "negative_quote",
            OhlcError::NegativeTimestamp => "negative_timestamp",
            OhlcError::DecimalsOutOfRange => "decimals_out_of_range",
            OhlcError::PriceOverflow => "price_overflow",
            OhlcError::VolumeOverflow => "volume_overflow",
            OhlcError::TradeCountOverflow => "trade_count_overflow",
            OhlcError::InvalidTimeframe => "invalid_timeframe",
            OhlcError::InvalidCapacity => "invalid_capacity",
            OhlcError::InconsistentCandle => "inconsistent_candle",
        }
    }
}

impl std::fmt::Display for OhlcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for OhlcError {}

/// The four supported bucket widths. Closed vocabulary, same labels as the
/// `market_candles.timeframe` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Timeframe {
    #[serde(rename = "1s")]
    Sec1,
    #[serde(rename = "1m")]
    Min1,
    #[serde(rename = "5m")]
    Min5,
    #[serde(rename = "1h")]
    Hour1,
}

impl Timeframe {
    /// Every timeframe, stable order (config validation, docs, tests).
    pub const ALL: [Timeframe; 4] = [
        Timeframe::Sec1,
        Timeframe::Min1,
        Timeframe::Min5,
        Timeframe::Hour1,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Timeframe::Sec1 => "1s",
            Timeframe::Min1 => "1m",
            Timeframe::Min5 => "5m",
            Timeframe::Hour1 => "1h",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "1s" => Some(Timeframe::Sec1),
            "1m" => Some(Timeframe::Min1),
            "5m" => Some(Timeframe::Min5),
            "1h" => Some(Timeframe::Hour1),
            _ => None,
        }
    }

    /// Bucket width in milliseconds.
    pub fn width_ms(&self) -> i64 {
        match self {
            Timeframe::Sec1 => 1_000,
            Timeframe::Min1 => 60_000,
            Timeframe::Min5 => 300_000,
            Timeframe::Hour1 => 3_600_000,
        }
    }

    /// Start of the bucket a timestamp belongs to (floor, never round).
    pub fn bucket_start(&self, ts_ms: i64) -> i64 {
        let w = self.width_ms();
        ts_ms - ts_ms.rem_euclid(w)
    }
}

/// One observed trade, in raw integer units.
///
/// `base_raw` / `quote_raw` are the amounts as the venue reported them, with
/// their decimal counts. The caller does NOT pre-convert to a float price.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeTick {
    pub mint: String,
    /// Venue trade identity (signature, fill id…). Required: it is what makes
    /// a re-delivered trade a duplicate instead of a second candle input.
    pub trade_id: String,
    pub ts_ms: i64,
    pub base_raw: i64,
    pub quote_raw: i64,
    pub base_decimals: u8,
    pub quote_decimals: u8,
    /// The tape this trade was read from. Never defaulted.
    pub source: String,
}

impl TradeTick {
    /// Price in micros of quote per one whole base token:
    /// `quote_raw × 1e6 × 10^base_decimals / (base_raw × 10^quote_decimals)`,
    /// computed in i128 and rounded HALF-UP. Refuses on overflow.
    pub fn price_micros(&self) -> Result<i64, OhlcError> {
        self.validate()?;
        let base_scale = pow10(self.base_decimals)?;
        let quote_scale = pow10(self.quote_decimals)?;
        let numerator = i128::from(self.quote_raw)
            .checked_mul(MICROS)
            .and_then(|v| v.checked_mul(base_scale))
            .ok_or(OhlcError::PriceOverflow)?;
        let denominator = i128::from(self.base_raw)
            .checked_mul(quote_scale)
            .ok_or(OhlcError::PriceOverflow)?;
        if denominator <= 0 {
            return Err(OhlcError::NonPositiveBase);
        }
        // HALF-UP on non-negative values.
        let rounded = (numerator + denominator / 2) / denominator;
        i64::try_from(rounded).map_err(|_| OhlcError::PriceOverflow)
    }

    /// Quote volume in micros: `quote_raw × 1e6 / 10^quote_decimals`.
    pub fn quote_micros(&self) -> Result<i64, OhlcError> {
        self.validate()?;
        let quote_scale = pow10(self.quote_decimals)?;
        let scaled = i128::from(self.quote_raw)
            .checked_mul(MICROS)
            .ok_or(OhlcError::VolumeOverflow)?;
        let rounded = (scaled + quote_scale / 2) / quote_scale;
        i64::try_from(rounded).map_err(|_| OhlcError::VolumeOverflow)
    }

    fn validate(&self) -> Result<(), OhlcError> {
        if self.mint.trim().is_empty() {
            return Err(OhlcError::EmptyMint);
        }
        if self.trade_id.trim().is_empty() {
            return Err(OhlcError::EmptyTradeId);
        }
        if self.source.trim().is_empty() {
            return Err(OhlcError::EmptySource);
        }
        if self.base_raw <= 0 {
            return Err(OhlcError::NonPositiveBase);
        }
        if self.quote_raw < 0 {
            return Err(OhlcError::NegativeQuote);
        }
        if self.ts_ms < 0 {
            return Err(OhlcError::NegativeTimestamp);
        }
        if self.base_decimals > MAX_DECIMALS || self.quote_decimals > MAX_DECIMALS {
            return Err(OhlcError::DecimalsOutOfRange);
        }
        Ok(())
    }
}

fn pow10(decimals: u8) -> Result<i128, OhlcError> {
    if decimals > MAX_DECIMALS {
        return Err(OhlcError::DecimalsOutOfRange);
    }
    Ok(10i128.pow(u32::from(decimals)))
}

/// One bucket, shaped exactly like a `market_candles` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    pub mint: String,
    pub timeframe: Timeframe,
    pub bucket_start_ms: i64,
    pub open_micros: i64,
    pub high_micros: i64,
    pub low_micros: i64,
    pub close_micros: i64,
    pub volume_base_raw: i64,
    pub volume_quote_micros: i64,
    pub trade_count: i32,
    pub is_gap_fill: bool,
    pub source: String,
    pub first_trade_ts_ms: Option<i64>,
    pub last_trade_ts_ms: Option<i64>,
    pub correction_count: i32,
    pub updated_at_ms: i64,
}

impl Candle {
    /// True when the bucket carries real activity (never true for a gap).
    pub fn has_trades(&self) -> bool {
        self.trade_count > 0
    }

    /// Display helper — the ONLY float conversion, and it is the existing
    /// boundary helper, not new arithmetic.
    pub fn close_units(&self) -> f64 {
        crate::billing::platform_fee::micros_to_units(self.close_micros)
    }

    /// Check the row against the `market_candles` CHECK constraints BEFORE it
    /// reaches SQL, so a bad candle is refused with a stable label instead of
    /// a database error (and a gap candle can never claim activity).
    pub fn validate(&self) -> Result<(), OhlcError> {
        if self.mint.trim().is_empty() {
            return Err(OhlcError::EmptyMint);
        }
        if self.source.trim().is_empty() {
            return Err(OhlcError::EmptySource);
        }
        if self.bucket_start_ms < 0
            || self.open_micros < 0
            || self.high_micros < 0
            || self.low_micros < 0
            || self.close_micros < 0
            || self.volume_base_raw < 0
            || self.volume_quote_micros < 0
            || self.trade_count < 0
            || self.correction_count < 0
        {
            return Err(OhlcError::InconsistentCandle);
        }
        if self.low_micros > self.high_micros
            || self.open_micros < self.low_micros
            || self.open_micros > self.high_micros
            || self.close_micros < self.low_micros
            || self.close_micros > self.high_micros
        {
            return Err(OhlcError::InconsistentCandle);
        }
        if self.trade_count == 0 && (self.volume_base_raw != 0 || self.volume_quote_micros != 0) {
            return Err(OhlcError::InconsistentCandle);
        }
        if self.is_gap_fill
            && (self.trade_count != 0
                || self.open_micros != self.close_micros
                || self.high_micros != self.close_micros
                || self.low_micros != self.close_micros)
        {
            return Err(OhlcError::InconsistentCandle);
        }
        Ok(())
    }
}

/// What one timeframe did with a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOutcome {
    /// A bucket was created or updated from this trade.
    Applied { bucket_start_ms: i64 },
    /// An out-of-order trade was folded into an existing bucket.
    Corrected { bucket_start_ms: i64 },
    /// This trade id was already in that bucket.
    Duplicate,
    /// Older than `late_correction_ms`: history is frozen that far back.
    TooLate,
    /// The bucket is no longer held, so folding the trade in would publish a
    /// partial candle as if it were the whole bucket.
    BucketEvicted,
}

/// Per-timeframe result of one tick, plus what the gap filler did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickReport {
    pub frames: Vec<(Timeframe, FrameOutcome)>,
    /// Flat buckets emitted to cover a period with no trades.
    pub gap_filled: usize,
    /// Buckets NOT emitted because the hole was wider than the ring holds.
    /// Reported, never silently truncated.
    pub gaps_skipped: usize,
}

impl TickReport {
    pub fn applied(&self) -> usize {
        self.frames
            .iter()
            .filter(|(_, o)| matches!(o, FrameOutcome::Applied { .. }))
            .count()
    }

    pub fn corrections(&self) -> usize {
        self.frames
            .iter()
            .filter(|(_, o)| matches!(o, FrameOutcome::Corrected { .. }))
            .count()
    }

    pub fn refused(&self) -> usize {
        self.frames
            .iter()
            .filter(|(_, o)| matches!(o, FrameOutcome::TooLate | FrameOutcome::BucketEvicted))
            .count()
    }
}

#[derive(Debug, Clone)]
struct Bucket {
    candle: Candle,
    /// Timestamps that decided open / close, so a late trade can be placed
    /// correctly instead of overwriting whichever arrived last.
    open_ts_ms: i64,
    close_ts_ms: i64,
    /// Newest trade timestamp seen (arrival-independent). A trade older than
    /// this is a correction.
    newest_trade_ts_ms: i64,
    ids: HashSet<String>,
    dirty: bool,
}

#[derive(Debug, Default)]
struct Series {
    /// Ordered by bucket start; the ring holds at most `capacity` buckets.
    buckets: BTreeMap<i64, Bucket>,
    /// Newest trade timestamp folded into this series.
    watermark_ms: i64,
    /// Bucket starts ever evicted or pruned, so a late trade for a vanished
    /// bucket is refused instead of recreating a partial candle.
    evicted_before_ms: i64,
}

/// In-memory integer candle builder. One instance per process; the server
/// feeds it the trade tape and drains [`OhlcAggregator::take_dirty`] for
/// persistence.
#[derive(Debug)]
pub struct OhlcAggregator {
    frames: Vec<Timeframe>,
    capacity: usize,
    gap_fill: bool,
    late_correction_ms: i64,
    retention_ms: i64,
    series: HashMap<(String, Timeframe), Series>,
}

/// What pruning removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub expired: usize,
    pub over_capacity: usize,
}

impl OhlcAggregator {
    /// Build from the validated `[market_data]` section. An unknown timeframe
    /// label or a zero capacity is refused, never ignored.
    pub fn new(cfg: &MarketDataConfig) -> Result<Self, OhlcError> {
        let mut frames = Vec::with_capacity(cfg.timeframes.len());
        for label in &cfg.timeframes {
            let tf = Timeframe::parse(label).ok_or(OhlcError::InvalidTimeframe)?;
            if !frames.contains(&tf) {
                frames.push(tf);
            }
        }
        if frames.is_empty() {
            return Err(OhlcError::InvalidTimeframe);
        }
        if cfg.max_buckets_per_series == 0 {
            return Err(OhlcError::InvalidCapacity);
        }
        frames.sort();
        Ok(OhlcAggregator {
            frames,
            capacity: cfg.max_buckets_per_series,
            gap_fill: cfg.gap_fill,
            late_correction_ms: i64::try_from(cfg.late_correction_ms).unwrap_or(i64::MAX),
            retention_ms: i64::try_from(cfg.retention_days)
                .unwrap_or(i64::MAX)
                .saturating_mul(86_400_000),
            series: HashMap::new(),
        })
    }

    /// Timeframes this aggregator maintains, in stable order.
    pub fn timeframes(&self) -> &[Timeframe] {
        &self.frames
    }

    /// Fold one observed trade into every configured timeframe.
    pub fn apply(&mut self, tick: &TradeTick) -> Result<TickReport, OhlcError> {
        let price = tick.price_micros()?;
        let quote_micros = tick.quote_micros()?;
        let mut report = TickReport {
            frames: Vec::with_capacity(self.frames.len()),
            gap_filled: 0,
            gaps_skipped: 0,
        };
        for tf in self.frames.clone() {
            let start = tf.bucket_start(tick.ts_ms);
            let key = (tick.mint.clone(), tf);
            let series = self.series.entry(key).or_default();

            // History is frozen beyond the correction window.
            if series.watermark_ms > 0
                && tick.ts_ms < series.watermark_ms.saturating_sub(self.late_correction_ms)
            {
                report.frames.push((tf, FrameOutcome::TooLate));
                continue;
            }

            let newest_bucket = series.buckets.keys().next_back().copied();
            if !series.buckets.contains_key(&start) {
                // A bucket that was evicted or pruned must NOT be resurrected:
                // it would publish one late trade as if it were the whole
                // period. A period that simply never had trades (gap fill
                // off) is still open and may receive its first trade.
                if start < series.evicted_before_ms {
                    report.frames.push((tf, FrameOutcome::BucketEvicted));
                    continue;
                }
                if let Some(prev) = newest_bucket {
                    if start > prev && self.gap_fill {
                        let (filled, skipped) =
                            Self::fill_gap(series, tf, prev, start, tick, self.capacity);
                        report.gap_filled += filled;
                        report.gaps_skipped += skipped;
                    }
                }
                series
                    .buckets
                    .insert(start, Self::empty_bucket(tick, tf, start));
            }

            let bucket = series.buckets.get_mut(&start).expect("bucket just ensured");
            if !bucket.ids.insert(tick.trade_id.clone()) {
                report.frames.push((tf, FrameOutcome::Duplicate));
                continue;
            }
            let correction =
                bucket.candle.trade_count > 0 && tick.ts_ms < bucket.newest_trade_ts_ms;
            fold(bucket, tick, price, quote_micros, correction)?;
            series.watermark_ms = series.watermark_ms.max(tick.ts_ms);

            // Enforce the ring bound immediately so memory cannot grow with
            // the tape.
            while series.buckets.len() > self.capacity {
                if let Some(oldest) = series.buckets.keys().next().copied() {
                    series.buckets.remove(&oldest);
                    series.evicted_before_ms = series
                        .evicted_before_ms
                        .max(oldest.saturating_add(tf.width_ms()));
                }
            }
            report.frames.push((
                tf,
                if correction {
                    FrameOutcome::Corrected {
                        bucket_start_ms: start,
                    }
                } else {
                    FrameOutcome::Applied {
                        bucket_start_ms: start,
                    }
                },
            ));
        }
        Ok(report)
    }

    fn empty_bucket(tick: &TradeTick, tf: Timeframe, start: i64) -> Bucket {
        Bucket {
            candle: Candle {
                mint: tick.mint.clone(),
                timeframe: tf,
                bucket_start_ms: start,
                open_micros: 0,
                high_micros: 0,
                low_micros: 0,
                close_micros: 0,
                volume_base_raw: 0,
                volume_quote_micros: 0,
                trade_count: 0,
                is_gap_fill: false,
                source: tick.source.clone(),
                first_trade_ts_ms: None,
                last_trade_ts_ms: None,
                correction_count: 0,
                updated_at_ms: tick.ts_ms,
            },
            open_ts_ms: i64::MAX,
            close_ts_ms: -1,
            newest_trade_ts_ms: -1,
            ids: HashSet::new(),
            dirty: false,
        }
    }

    /// Emit flat, zero-volume buckets for the hole between `prev` and `start`.
    ///
    /// Only the newest `capacity - 1` empty buckets can survive the ring bound
    /// once the new trade's bucket is added. The rest are counted as
    /// `gaps_skipped` and reported — a wide hole is declared, never filled
    /// with invented prices and never silently truncated.
    fn fill_gap(
        series: &mut Series,
        tf: Timeframe,
        prev: i64,
        start: i64,
        tick: &TradeTick,
        capacity: usize,
    ) -> (usize, usize) {
        let width = tf.width_ms();
        if start <= prev || width <= 0 {
            return (0, 0);
        }
        let Some(prev_bucket) = series.buckets.get(&prev) else {
            return (0, 0);
        };
        let carry_price = prev_bucket.candle.close_micros;
        let carry_source = prev_bucket.candle.source.clone();
        let hole = ((start - prev) / width).saturating_sub(1);
        if hole <= 0 {
            return (0, 0);
        }
        let keep = hole.min(i64::try_from(capacity.saturating_sub(1)).unwrap_or(i64::MAX));
        let skipped = usize::try_from(hole - keep).unwrap_or(usize::MAX);
        let mut at = start.saturating_sub(keep.saturating_mul(width));
        let mut filled = 0usize;
        while at < start {
            let candle = Candle {
                mint: tick.mint.clone(),
                timeframe: tf,
                bucket_start_ms: at,
                open_micros: carry_price,
                high_micros: carry_price,
                low_micros: carry_price,
                close_micros: carry_price,
                volume_base_raw: 0,
                volume_quote_micros: 0,
                trade_count: 0,
                is_gap_fill: true,
                source: carry_source.clone(),
                first_trade_ts_ms: None,
                last_trade_ts_ms: None,
                correction_count: 0,
                updated_at_ms: tick.ts_ms,
            };
            series.buckets.insert(
                at,
                Bucket {
                    candle,
                    open_ts_ms: i64::MAX,
                    close_ts_ms: -1,
                    newest_trade_ts_ms: -1,
                    ids: HashSet::new(),
                    dirty: true,
                },
            );
            filled += 1;
            at = at.saturating_add(width);
        }
        (filled, skipped)
    }

    /// Newest `limit` buckets, returned oldest → newest (chart order).
    pub fn candles(&self, mint: &str, tf: Timeframe, limit: usize) -> Vec<Candle> {
        let Some(series) = self.series.get(&(mint.to_string(), tf)) else {
            return Vec::new();
        };
        let total = series.buckets.len();
        let skip = total.saturating_sub(limit);
        series
            .buckets
            .values()
            .skip(skip)
            .map(|b| b.candle.clone())
            .collect()
    }

    /// The most recent bucket, gap fills included.
    pub fn latest(&self, mint: &str, tf: Timeframe) -> Option<Candle> {
        self.series
            .get(&(mint.to_string(), tf))
            .and_then(|s| s.buckets.values().next_back())
            .map(|b| b.candle.clone())
    }

    /// Buckets held for one series.
    pub fn series_len(&self, mint: &str, tf: Timeframe) -> usize {
        self.series
            .get(&(mint.to_string(), tf))
            .map(|s| s.buckets.len())
            .unwrap_or(0)
    }

    /// Buckets changed since the last drain — what a persistence pass writes.
    /// Draining clears the dirty marks, so a failed write can be retried by
    /// the caller re-marking or by the next change.
    pub fn take_dirty(&mut self) -> Vec<Candle> {
        let mut out = Vec::new();
        for series in self.series.values_mut() {
            for bucket in series.buckets.values_mut() {
                if bucket.dirty {
                    bucket.dirty = false;
                    out.push(bucket.candle.clone());
                }
            }
        }
        out.sort_by(|a, b| {
            (&a.mint, a.timeframe, a.bucket_start_ms).cmp(&(
                &b.mint,
                b.timeframe,
                b.bucket_start_ms,
            ))
        });
        out
    }

    /// Drop buckets past the retention window. `0` retention keeps everything
    /// (the ring bound still applies).
    pub fn prune(&mut self, now_ms: i64) -> PruneReport {
        let mut report = PruneReport::default();
        if self.retention_ms <= 0 {
            return report;
        }
        let cutoff = now_ms.saturating_sub(self.retention_ms);
        for ((_, tf), series) in self.series.iter_mut() {
            let stale: Vec<i64> = series
                .buckets
                .keys()
                .copied()
                .take_while(|start| start.saturating_add(tf.width_ms()) <= cutoff)
                .collect();
            for start in stale {
                series.buckets.remove(&start);
                series.evicted_before_ms = series
                    .evicted_before_ms
                    .max(start.saturating_add(tf.width_ms()));
                report.expired += 1;
            }
        }
        report
    }
}

/// Fold one trade into a bucket. Open/close are decided by TIMESTAMP, so a
/// late trade lands in the right place instead of becoming the close.
fn fold(
    bucket: &mut Bucket,
    tick: &TradeTick,
    price: i64,
    quote_micros: i64,
    correction: bool,
) -> Result<(), OhlcError> {
    let c = &mut bucket.candle;
    if c.trade_count == 0 {
        c.open_micros = price;
        c.high_micros = price;
        c.low_micros = price;
        c.close_micros = price;
        c.first_trade_ts_ms = Some(tick.ts_ms);
        c.last_trade_ts_ms = Some(tick.ts_ms);
        bucket.open_ts_ms = tick.ts_ms;
        bucket.close_ts_ms = tick.ts_ms;
    } else {
        if tick.ts_ms < bucket.open_ts_ms {
            c.open_micros = price;
            bucket.open_ts_ms = tick.ts_ms;
        }
        if tick.ts_ms >= bucket.close_ts_ms {
            c.close_micros = price;
            bucket.close_ts_ms = tick.ts_ms;
        }
        c.high_micros = c.high_micros.max(price);
        c.low_micros = c.low_micros.min(price);
        c.first_trade_ts_ms = Some(
            c.first_trade_ts_ms
                .map(|t| t.min(tick.ts_ms))
                .unwrap_or(tick.ts_ms),
        );
        c.last_trade_ts_ms = Some(
            c.last_trade_ts_ms
                .map(|t| t.max(tick.ts_ms))
                .unwrap_or(tick.ts_ms),
        );
    }
    c.volume_base_raw = c
        .volume_base_raw
        .checked_add(tick.base_raw)
        .ok_or(OhlcError::VolumeOverflow)?;
    c.volume_quote_micros = c
        .volume_quote_micros
        .checked_add(quote_micros)
        .ok_or(OhlcError::VolumeOverflow)?;
    c.trade_count = c
        .trade_count
        .checked_add(1)
        .ok_or(OhlcError::TradeCountOverflow)?;
    if correction {
        c.correction_count = c
            .correction_count
            .checked_add(1)
            .ok_or(OhlcError::TradeCountOverflow)?;
    }
    c.is_gap_fill = false;
    c.updated_at_ms = c.updated_at_ms.max(tick.ts_ms);
    bucket.newest_trade_ts_ms = bucket.newest_trade_ts_ms.max(tick.ts_ms);
    bucket.dirty = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(frames: &[&str]) -> MarketDataConfig {
        MarketDataConfig {
            candles_enabled: true,
            timeframes: frames.iter().map(|s| s.to_string()).collect(),
            gap_fill: true,
            late_correction_ms: 5_000,
            max_buckets_per_series: 8,
            retention_days: 30,
            ..Default::default()
        }
    }

    fn tick(id: &str, ts_ms: i64, base_raw: i64, quote_raw: i64) -> TradeTick {
        TradeTick {
            mint: "MINT".into(),
            trade_id: id.into(),
            ts_ms,
            base_raw,
            quote_raw,
            // 6 base decimals, 9 quote decimals (a SOL-quoted pump token).
            base_decimals: 6,
            quote_decimals: 9,
            source: "geyser".into(),
        }
    }

    #[test]
    fn timeframe_labels_round_trip_and_bucket_floor() {
        for tf in Timeframe::ALL {
            assert_eq!(Timeframe::parse(tf.as_str()), Some(tf));
        }
        assert_eq!(Timeframe::parse("2m"), None);
        assert_eq!(Timeframe::Min5.bucket_start(1_000_000), 900_000);
        assert_eq!(Timeframe::Hour1.bucket_start(3_600_001), 3_600_000);
        assert_eq!(Timeframe::Sec1.bucket_start(1_999), 1_000);
    }

    #[test]
    fn price_is_integer_micros_of_quote_per_whole_base() {
        // 1_000_000 base raw (= 1 whole token at 6 decimals) for
        // 1_000_000_000 quote raw (= 1 SOL at 9 decimals) ⇒ 1e6 micros.
        let t = tick("t1", 1_000, 1_000_000, 1_000_000_000);
        assert_eq!(t.price_micros().unwrap(), 1_000_000);
        assert_eq!(t.quote_micros().unwrap(), 1_000_000);
        // Half a SOL for two whole tokens ⇒ 0.25 SOL ⇒ 250_000 micros.
        let t = tick("t2", 1_000, 2_000_000, 500_000_000);
        assert_eq!(t.price_micros().unwrap(), 250_000);
    }

    #[test]
    fn price_rounds_half_up_without_touching_a_float() {
        // 3 quote raw for 2 base raw with equal decimals ⇒ 1.5 micros ⇒ 2.
        let mut t = tick("t", 0, 2, 3);
        t.base_decimals = 0;
        t.quote_decimals = 0;
        assert_eq!(t.price_micros().unwrap(), 1_500_000);
        // 1 quote raw for 3 base raw ⇒ 0.333… micros ⇒ 0.
        let mut t = tick("t", 0, 3, 1);
        t.base_decimals = 0;
        t.quote_decimals = 6;
        assert_eq!(t.price_micros().unwrap(), 0);
    }

    #[test]
    fn malformed_ticks_are_refused_with_a_stable_label() {
        let base = tick("t", 1_000, 1_000, 1_000);
        let cases = [
            (
                TradeTick {
                    mint: "  ".into(),
                    ..base.clone()
                },
                OhlcError::EmptyMint,
            ),
            (
                TradeTick {
                    trade_id: String::new(),
                    ..base.clone()
                },
                OhlcError::EmptyTradeId,
            ),
            (
                TradeTick {
                    source: String::new(),
                    ..base.clone()
                },
                OhlcError::EmptySource,
            ),
            (
                TradeTick {
                    base_raw: 0,
                    ..base.clone()
                },
                OhlcError::NonPositiveBase,
            ),
            (
                TradeTick {
                    quote_raw: -1,
                    ..base.clone()
                },
                OhlcError::NegativeQuote,
            ),
            (
                TradeTick {
                    ts_ms: -1,
                    ..base.clone()
                },
                OhlcError::NegativeTimestamp,
            ),
            (
                TradeTick {
                    base_decimals: 19,
                    ..base.clone()
                },
                OhlcError::DecimalsOutOfRange,
            ),
        ];
        for (t, expected) in cases {
            assert_eq!(t.price_micros(), Err(expected), "{}", expected.as_str());
        }
    }

    #[test]
    fn an_overflowing_price_is_refused_not_wrapped() {
        let mut t = tick("t", 0, 1, i64::MAX);
        t.base_decimals = MAX_DECIMALS;
        t.quote_decimals = 0;
        assert_eq!(t.price_micros(), Err(OhlcError::PriceOverflow));
    }

    #[test]
    fn ohlc_tracks_high_low_and_open_close_by_timestamp() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        // Same minute: prices 1.0, 3.0, 2.0 SOL.
        agg.apply(&tick("a", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        agg.apply(&tick("b", 70_000, 1_000_000, 3_000_000_000))
            .unwrap();
        agg.apply(&tick("c", 80_000, 1_000_000, 2_000_000_000))
            .unwrap();
        let c = agg.latest("MINT", Timeframe::Min1).unwrap();
        assert_eq!(c.open_micros, 1_000_000);
        assert_eq!(c.high_micros, 3_000_000);
        assert_eq!(c.low_micros, 1_000_000);
        assert_eq!(c.close_micros, 2_000_000);
        assert_eq!(c.trade_count, 3);
        assert_eq!(c.volume_base_raw, 3_000_000);
        assert_eq!(c.volume_quote_micros, 6_000_000);
        assert!(!c.is_gap_fill);
        assert_eq!(c.correction_count, 0);
        assert_eq!(c.source, "geyser");
    }

    #[test]
    fn a_replayed_trade_never_double_counts() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        let t = tick("same", 60_000, 1_000_000, 1_000_000_000);
        agg.apply(&t).unwrap();
        let report = agg.apply(&t).unwrap();
        assert_eq!(report.frames[0].1, FrameOutcome::Duplicate);
        let c = agg.latest("MINT", Timeframe::Min1).unwrap();
        assert_eq!(c.trade_count, 1);
        assert_eq!(c.volume_base_raw, 1_000_000);
    }

    #[test]
    fn a_late_trade_corrects_the_bucket_it_belongs_to() {
        let mut c = cfg(&["1m"]);
        c.late_correction_ms = 30_000;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        agg.apply(&tick("late-close", 80_000, 1_000_000, 2_000_000_000))
            .unwrap();
        // Arrives after, but happened BEFORE the trade already booked.
        let report = agg
            .apply(&tick("early", 61_000, 1_000_000, 5_000_000_000))
            .unwrap();
        assert_eq!(
            report.frames[0].1,
            FrameOutcome::Corrected {
                bucket_start_ms: 60_000
            }
        );
        let c = agg.latest("MINT", Timeframe::Min1).unwrap();
        assert_eq!(c.open_micros, 5_000_000, "the earlier trade is the open");
        assert_eq!(c.close_micros, 2_000_000, "the later trade stays the close");
        assert_eq!(c.high_micros, 5_000_000);
        assert_eq!(c.trade_count, 2);
        assert_eq!(c.correction_count, 1);
        assert_eq!(c.first_trade_ts_ms, Some(61_000));
        assert_eq!(c.last_trade_ts_ms, Some(80_000));
    }

    #[test]
    fn history_beyond_the_correction_window_is_frozen() {
        let mut agg = OhlcAggregator::new(&cfg(&["1s"])).unwrap();
        agg.apply(&tick("now", 100_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let report = agg
            .apply(&tick("ancient", 90_000, 1_000_000, 9_000_000_000))
            .unwrap();
        assert_eq!(report.frames[0].1, FrameOutcome::TooLate);
        assert_eq!(report.refused(), 1);
        assert_eq!(agg.latest("MINT", Timeframe::Sec1).unwrap().trade_count, 1);
    }

    #[test]
    fn a_gap_bucket_is_flat_carries_no_volume_and_is_marked() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        agg.apply(&tick("first", 60_000, 1_000_000, 2_000_000_000))
            .unwrap();
        // Three minutes later: two empty buckets in between.
        let report = agg
            .apply(&tick("later", 240_000, 1_000_000, 4_000_000_000))
            .unwrap();
        assert_eq!(report.gap_filled, 2);
        let all = agg.candles("MINT", Timeframe::Min1, 10);
        assert_eq!(all.len(), 4);
        for gap in &all[1..3] {
            assert!(gap.is_gap_fill);
            assert_eq!(gap.trade_count, 0);
            assert_eq!(gap.volume_base_raw, 0);
            assert_eq!(gap.volume_quote_micros, 0);
            assert_eq!(gap.open_micros, 2_000_000);
            assert_eq!(gap.close_micros, 2_000_000);
            assert_eq!(gap.high_micros, gap.low_micros);
            assert_eq!(gap.first_trade_ts_ms, None);
            assert!(!gap.has_trades());
        }
        assert!(!all[3].is_gap_fill);
    }

    #[test]
    fn gap_fill_can_be_turned_off() {
        let mut c = cfg(&["1m"]);
        c.gap_fill = false;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        agg.apply(&tick("first", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let report = agg
            .apply(&tick("later", 240_000, 1_000_000, 1_000_000_000))
            .unwrap();
        assert_eq!(report.gap_filled, 0);
        assert_eq!(agg.series_len("MINT", Timeframe::Min1), 2);
    }

    #[test]
    fn the_ring_bound_holds_and_a_vanished_bucket_is_not_resurrected() {
        let mut c = cfg(&["1m"]);
        c.max_buckets_per_series = 3;
        c.gap_fill = false;
        c.late_correction_ms = 600_000;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        for i in 0..5 {
            agg.apply(&tick(
                &format!("t{i}"),
                60_000 * (i + 1),
                1_000_000,
                1_000_000_000,
            ))
            .unwrap();
        }
        assert_eq!(agg.series_len("MINT", Timeframe::Min1), 3);
        // The oldest bucket is gone; folding a trade into it would publish a
        // partial candle as if it were the whole minute.
        let report = agg
            .apply(&tick("resurrect", 60_000, 1_000_000, 9_000_000_000))
            .unwrap();
        assert_eq!(report.frames[0].1, FrameOutcome::BucketEvicted);
        assert_eq!(agg.series_len("MINT", Timeframe::Min1), 3);
    }

    #[test]
    fn a_hole_wider_than_the_ring_is_declared_not_invented() {
        let mut c = cfg(&["1m"]);
        c.max_buckets_per_series = 4;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        agg.apply(&tick("first", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        // 100 empty minutes, but only 3 gap buckets can survive the ring.
        let report = agg
            .apply(&tick("later", 60_000 * 102, 1_000_000, 1_000_000_000))
            .unwrap();
        assert_eq!(report.gap_filled, 3);
        assert_eq!(report.gaps_skipped, 97, "the rest of the hole is reported");
        assert_eq!(agg.series_len("MINT", Timeframe::Min1), 4);
        let held = agg.candles("MINT", Timeframe::Min1, 10);
        assert_eq!(held.len(), 4);
        assert!(held[..3].iter().all(|c| c.is_gap_fill));
        assert!(!held[3].is_gap_fill);
    }

    #[test]
    fn a_period_that_never_had_trades_can_still_receive_its_first_trade() {
        // Gap fill off: minute 2 is absent but was never evicted, so a trade
        // inside the correction window belongs there and is not refused.
        let mut c = cfg(&["1m"]);
        c.gap_fill = false;
        c.late_correction_ms = 300_000;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        agg.apply(&tick("m1", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        agg.apply(&tick("m4", 240_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let report = agg
            .apply(&tick("m2", 120_000, 1_000_000, 2_000_000_000))
            .unwrap();
        assert_eq!(
            report.frames[0].1,
            FrameOutcome::Applied {
                bucket_start_ms: 120_000
            }
        );
        assert_eq!(agg.series_len("MINT", Timeframe::Min1), 3);
    }

    #[test]
    fn every_configured_timeframe_gets_its_own_bucket() {
        let mut agg = OhlcAggregator::new(&cfg(&["1s", "1m", "5m", "1h"])).unwrap();
        let report = agg
            .apply(&tick("t", 1_234_567, 1_000_000, 1_000_000_000))
            .unwrap();
        assert_eq!(report.applied(), 4);
        assert_eq!(
            agg.latest("MINT", Timeframe::Sec1).unwrap().bucket_start_ms,
            1_234_000
        );
        assert_eq!(
            agg.latest("MINT", Timeframe::Min1).unwrap().bucket_start_ms,
            1_200_000
        );
        assert_eq!(
            agg.latest("MINT", Timeframe::Min5).unwrap().bucket_start_ms,
            1_200_000
        );
        assert_eq!(
            agg.latest("MINT", Timeframe::Hour1)
                .unwrap()
                .bucket_start_ms,
            0
        );
    }

    #[test]
    fn dirty_drain_is_deterministic_and_clears() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m", "1h"])).unwrap();
        agg.apply(&tick("t", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let drained = agg.take_dirty();
        assert_eq!(drained.len(), 2);
        let keys: Vec<(&str, Timeframe, i64)> = drained
            .iter()
            .map(|c| (c.mint.as_str(), c.timeframe, c.bucket_start_ms))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted, "the drain order is (mint, timeframe, bucket)");
        assert!(
            agg.take_dirty().is_empty(),
            "a second drain has nothing new"
        );
    }

    #[test]
    fn retention_prunes_only_whole_buckets_past_the_window() {
        let mut c = cfg(&["1m"]);
        c.retention_days = 1;
        // Gap fill off: otherwise the ring bound would evict the old bucket
        // before retention ever sees it, and this would test the wrong thing.
        c.gap_fill = false;
        let mut agg = OhlcAggregator::new(&c).unwrap();
        agg.apply(&tick("old", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let now = 2 * 86_400_000;
        agg.apply(&tick("new", now, 1_000_000, 1_000_000_000))
            .unwrap();
        let report = agg.prune(now);
        assert!(report.expired >= 1);
        assert!(agg
            .candles("MINT", Timeframe::Min1, 100)
            .iter()
            .all(|c| c.bucket_start_ms >= now - 86_400_000));
    }

    #[test]
    fn an_unknown_timeframe_or_zero_capacity_is_refused() {
        let mut c = cfg(&["2m"]);
        assert_eq!(
            OhlcAggregator::new(&c).err(),
            Some(OhlcError::InvalidTimeframe)
        );
        c.timeframes = vec!["1m".into()];
        c.max_buckets_per_series = 0;
        assert_eq!(
            OhlcAggregator::new(&c).err(),
            Some(OhlcError::InvalidCapacity)
        );
        c.timeframes = Vec::new();
        c.max_buckets_per_series = 8;
        assert_eq!(
            OhlcAggregator::new(&c).err(),
            Some(OhlcError::InvalidTimeframe)
        );
    }

    #[test]
    fn two_mints_never_share_a_series() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        agg.apply(&tick("a", 60_000, 1_000_000, 1_000_000_000))
            .unwrap();
        let mut other = tick("b", 60_000, 1_000_000, 9_000_000_000);
        other.mint = "OTHER".into();
        agg.apply(&other).unwrap();
        assert_eq!(
            agg.latest("MINT", Timeframe::Min1).unwrap().close_micros,
            1_000_000
        );
        assert_eq!(
            agg.latest("OTHER", Timeframe::Min1).unwrap().close_micros,
            9_000_000
        );
    }

    #[test]
    fn every_built_candle_satisfies_the_storage_contract() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        agg.apply(&tick("a", 60_000, 1_000_000, 2_000_000_000))
            .unwrap();
        agg.apply(&tick("b", 300_000, 1_000_000, 1_000_000_000))
            .unwrap();
        for c in agg.candles("MINT", Timeframe::Min1, 100) {
            c.validate().expect("a built candle must satisfy 0083");
        }
    }

    #[test]
    fn a_contradictory_candle_is_refused_before_sql() {
        let mut agg = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        agg.apply(&tick("a", 60_000, 1_000_000, 2_000_000_000))
            .unwrap();
        let good = agg.latest("MINT", Timeframe::Min1).unwrap();

        let mut c = good.clone();
        c.low_micros = c.high_micros + 1;
        assert_eq!(c.validate(), Err(OhlcError::InconsistentCandle));

        let mut c = good.clone();
        c.close_micros = c.high_micros + 1;
        assert_eq!(c.validate(), Err(OhlcError::InconsistentCandle));

        // A gap bucket cannot claim a trade or a volume.
        let mut c = good.clone();
        c.is_gap_fill = true;
        assert_eq!(c.validate(), Err(OhlcError::InconsistentCandle));

        let mut c = good.clone();
        c.trade_count = 0;
        assert_eq!(c.validate(), Err(OhlcError::InconsistentCandle));

        let mut c = good.clone();
        c.source = " ".into();
        assert_eq!(c.validate(), Err(OhlcError::EmptySource));
    }

    #[test]
    fn the_same_tape_in_the_same_order_produces_the_same_candles() {
        let tape: Vec<TradeTick> = (0..12)
            .map(|i| {
                tick(
                    &format!("t{i}"),
                    60_000 + i * 7_000,
                    1_000_000,
                    1_000_000_000 + i,
                )
            })
            .collect();
        let mut a = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        let mut b = OhlcAggregator::new(&cfg(&["1m"])).unwrap();
        for t in &tape {
            a.apply(t).unwrap();
            b.apply(t).unwrap();
        }
        assert_eq!(
            a.candles("MINT", Timeframe::Min1, 100),
            b.candles("MINT", Timeframe::Min1, 100)
        );
    }
}

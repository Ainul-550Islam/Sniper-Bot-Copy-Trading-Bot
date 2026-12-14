//! Leader scoring from CLOSED round trips — realized PnL only.
//!
//! What this module refuses to do:
//! * score an open position (an unrealized mark is not a result);
//! * mix quote assets (a SOL round trip and a USDC round trip are different
//!   currencies — the caller scores ONE quote asset at a time);
//! * rank a wallet below `min_samples` (an unsampled wallet is never ranked);
//! * score without the wash filter having run (`exclude_wash = false` makes
//!   every card ineligible, because self-transfers would inflate the score);
//! * restate history silently — every card carries `method_version`.
//!
//! All money is integer MICROS of the quote asset. The only arithmetic wider
//! than i64 is the i128 intermediate for ratio math; results are checked back
//! into range. The recipe below is `leader-score-v1`:
//!
//! ```text
//! win_rate_bps   = win_count * 10_000 / sample_size          (floor)
//! profit_factor  = gross_profit / max(gross_loss, 1)         (ratio)
//! pf_bps         = min(profit_factor * 10_000, 40_000)       (cap at 4.0)
//! score_bps      = (6 * win_rate_bps + pf_bps) / 10          (floor, 0..=10_000)
//! ```
//!
//! 60% weight on win rate, 40% on capped profit factor. A wallet that wins
//! often but tiny against one huge loss is NOT a good leader: the profit
//! factor term drags the score down. The cap stops a single dust loss from
//! producing an unbounded factor.

use bot_core::config::CopyDiscoveryConfig;
use chrono::{DateTime, Duration, Utc};

/// One CLOSED round trip observed for a leader wallet.
///
/// The inputs come from chain-observed entries/exits (or a recorded fixture);
/// this module never fetches or invents them. `realized_pnl_micros` is the
/// quote-asset result of the whole trip, fees included, and may be negative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundTrip {
    /// The wallet this round trip belongs to (base58).
    pub leader: String,
    /// Quote asset the PnL is denominated in (e.g. `SOL`, `USDC`).
    /// Quote asset the micros are denominated in.
    pub quote_asset: String,
    /// Sum of kept trips' realized PnL (may be negative).
    pub realized_pnl_micros: i64,
    /// Seconds between the opening and the closing leg.
    /// Seconds between the opening and the closing leg.
    pub hold_secs: u64,
    /// When the trip CLOSED. Window membership uses this, not arrival time.
    pub closed_at: DateTime<Utc>,
    /// Counterparty of the closing leg, when known. Equal to `leader` means
    /// the wallet traded with itself — a wash pattern, never a result.
    pub counterparty: Option<String>,
}

/// Why a round trip was excluded as wash-like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WashReason {
    /// The two legs are closer together than `wash_min_hold_secs`.
    TooFast,
    /// The closing leg's counterparty is the leader itself.
    SelfTransfer,
}

/// Classify one trip under the configured wash filter. `None` = kept.
///
/// When `exclude_wash` is off this still reports the classification (so the
/// caller can see what WOULD be dropped), but scoring treats the filter as
/// "not run" and refuses eligibility — see [`score_window`].
pub fn wash_reason(trip: &RoundTrip, cfg: &CopyDiscoveryConfig) -> Option<WashReason> {
    if trip.hold_secs < cfg.wash_min_hold_secs {
        return Some(WashReason::TooFast);
    }
    if trip
        .counterparty
        .as_deref()
        .is_some_and(|cp| cp == trip.leader)
    {
        return Some(WashReason::SelfTransfer);
    }
    None
}

/// The closed scoring windows. Vocabulary is shared with migration 0085 and
/// `copy.discovery.windows` validation.
pub const WINDOWS: [&str; 4] = ["7d", "30d", "90d", "all"];

/// Window length; `None` for `all` (no lower bound on `closed_at`).
pub fn window_duration(window: &str) -> Option<Duration> {
    match window {
        "7d" => Some(Duration::days(7)),
        "30d" => Some(Duration::days(30)),
        "90d" => Some(Duration::days(90)),
        "all" => None,
        _ => None,
    }
}

/// Is `window` in the closed vocabulary?
pub fn is_window(window: &str) -> bool {
    WINDOWS.contains(&window)
}

/// One derived leader scorecard — the exact shape of a `leader_stats` row
/// (0085). Ineligible cards carry `score_bps = None`, never `Some(0)`:
/// "not scored" must not read as "scored zero".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scorecard {
    /// The leader wallet this card describes (base58).
    pub leader: String,
    /// Scoring window (`7d`/`30d`/`90d`/`all`).
    pub window: String,
    /// Quote asset the micros below are denominated in.
    pub quote_asset: String,
    /// Closed round trips KEPT after the wash filter.
    pub sample_size: u32,
    /// The eligibility threshold this card was computed under.
    pub min_samples: u32,
    /// Trips with strictly positive realized PnL.
    pub win_count: u32,
    /// Trips with strictly negative realized PnL.
    pub loss_count: u32,
    /// Trips dropped as wash-like (counted even when the filter is off).
    pub wash_excluded: u32,
    /// Sum of kept trips' realized PnL (may be negative).
    pub realized_pnl_micros: i64,
    /// Sum of winning trips' PnL (positive magnitude).
    pub gross_profit_micros: i64,
    /// Sum of losing trips' PnL (positive magnitude).
    pub gross_loss_micros: i64,
    /// Median hold time of kept trips; `None` for an empty sample.
    pub median_hold_secs: Option<u64>,
    /// `sample_size >= min_samples` AND the wash filter actually ran.
    pub eligible: bool,
    /// Recipe score in basis points (0..=10000); `None` when ineligible.
    pub score_bps: Option<u16>,
    /// Scoring recipe version persisted with the card.
    pub method_version: String,
    /// When this card was computed (window cutoff anchor).
    pub computed_at: DateTime<Utc>,
}

/// Score one leader over one window for ONE quote asset.
///
/// Trips of another leader, another quote asset, or outside the window are
/// ignored (never mixed in). Zero-PnL trips count toward the sample but are
/// neither a win nor a loss.
pub fn score_window(
    leader: &str,
    quote_asset: &str,
    trips: &[RoundTrip],
    window: &str,
    cfg: &CopyDiscoveryConfig,
    now: DateTime<Utc>,
) -> Scorecard {
    let cutoff = window_duration(window).map(|d| now - d);
    let mut kept: Vec<&RoundTrip> = Vec::new();
    let mut wash_excluded: u32 = 0;
    for trip in trips {
        if trip.leader != leader || trip.quote_asset != quote_asset {
            continue;
        }
        if let Some(cutoff) = cutoff {
            if trip.closed_at < cutoff {
                continue;
            }
        }
        if wash_reason(trip, cfg).is_some() {
            wash_excluded += 1;
            if cfg.exclude_wash {
                continue;
            }
        }
        kept.push(trip);
    }

    let mut win_count: u32 = 0;
    let mut loss_count: u32 = 0;
    let mut realized: i64 = 0;
    let mut gross_profit: i64 = 0;
    let mut gross_loss: i64 = 0;
    let mut holds: Vec<u64> = Vec::with_capacity(kept.len());
    for trip in &kept {
        realized = realized.saturating_add(trip.realized_pnl_micros);
        if trip.realized_pnl_micros > 0 {
            win_count += 1;
            gross_profit = gross_profit.saturating_add(trip.realized_pnl_micros);
        } else if trip.realized_pnl_micros < 0 {
            loss_count += 1;
            // Store the loss as a positive magnitude (0085 CHECK >= 0).
            gross_loss = gross_loss.saturating_add(trip.realized_pnl_micros.saturating_abs());
        }
        holds.push(trip.hold_secs);
    }
    let sample_size = kept.len() as u32;
    let median_hold_secs = median(&mut holds);

    // Eligibility: enough samples AND the wash filter ran. With the filter
    // off, wash trips inflate every number, so nothing may be ranked.
    let eligible = cfg.exclude_wash && sample_size >= cfg.min_samples;
    let score_bps = if eligible {
        Some(recipe_v1(win_count, sample_size, gross_profit, gross_loss))
    } else {
        None
    };

    Scorecard {
        leader: leader.to_string(),
        window: window.to_string(),
        quote_asset: quote_asset.to_string(),
        sample_size,
        min_samples: cfg.min_samples,
        win_count,
        loss_count,
        wash_excluded,
        realized_pnl_micros: realized,
        gross_profit_micros: gross_profit,
        gross_loss_micros: gross_loss,
        median_hold_secs,
        eligible,
        score_bps,
        method_version: cfg.method_version.clone(),
        computed_at: now,
    }
}

/// `leader-score-v1`. Integer math, i128 intermediates, floor division.
/// The result is always inside `0..=10_000`.
fn recipe_v1(win_count: u32, sample_size: u32, gross_profit: i64, gross_loss: i64) -> u16 {
    debug_assert!(sample_size > 0);
    let wins = i128::from(win_count);
    let samples = i128::from(sample_size);
    let win_rate_bps = wins * 10_000 / samples;
    let profit = i128::from(gross_profit.max(0));
    let loss = i128::from(gross_loss.max(0)).max(1);
    let pf_bps = (profit * 10_000 / loss).min(40_000);
    let score = (6 * win_rate_bps + pf_bps) / 10;
    // The formula is bounded by construction; clamp defensively anyway.
    score.clamp(0, 10_000) as u16
}

/// Median of a hold-time sample (even count: floor of the two middle values'
/// average). `None` for an empty sample.
fn median(values: &mut [u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        // u128 sum avoids overflow on two large u64 holds.
        let sum = u128::from(values[mid - 1]) + u128::from(values[mid]);
        Some((sum / 2) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> CopyDiscoveryConfig {
        CopyDiscoveryConfig {
            min_samples: 3,
            ..CopyDiscoveryConfig::default()
        }
    }

    fn trip(pnl: i64, hold: u64, age_days: i64) -> RoundTrip {
        RoundTrip {
            leader: "leader-1".into(),
            quote_asset: "SOL".into(),
            realized_pnl_micros: pnl,
            hold_secs: hold,
            closed_at: Utc::now() - Duration::days(age_days),
            counterparty: None,
        }
    }

    #[test]
    fn window_vocabulary_is_closed() {
        for w in WINDOWS {
            assert!(is_window(w));
        }
        assert!(!is_window("1d"));
        assert!(!is_window(""));
        assert!(window_duration("all").is_none());
        assert_eq!(window_duration("7d").unwrap(), Duration::days(7));
        assert!(window_duration("bogus").is_none());
    }

    #[test]
    fn wash_filter_drops_fast_and_self_transfer_trips() {
        let c = cfg();
        let fast = trip(1_000, 1, 0);
        assert_eq!(wash_reason(&fast, &c), Some(WashReason::TooFast));
        let mut self_trade = trip(1_000, 60, 0);
        self_trade.counterparty = Some("leader-1".into());
        assert_eq!(wash_reason(&self_trade, &c), Some(WashReason::SelfTransfer));
        let clean = trip(1_000, 60, 0);
        assert_eq!(wash_reason(&clean, &c), None);
    }

    #[test]
    fn scoring_counts_wins_losses_and_gross_and_excludes_wash() {
        let c = cfg();
        let now = Utc::now();
        let trips = vec![
            trip(5_000, 60, 1),  // win
            trip(3_000, 120, 2), // win
            trip(-2_000, 90, 3), // loss
            trip(0, 45, 1),      // breakeven: sample, not win/loss
            trip(9_000, 1, 0),   // wash: too fast
        ];
        let card = score_window("leader-1", "SOL", &trips, "7d", &c, now);
        assert_eq!(card.sample_size, 4);
        assert_eq!(card.win_count, 2);
        assert_eq!(card.loss_count, 1);
        assert_eq!(card.wash_excluded, 1);
        assert_eq!(card.realized_pnl_micros, 6_000);
        assert_eq!(card.gross_profit_micros, 8_000);
        assert_eq!(card.gross_loss_micros, 2_000);
        assert!(card.eligible);
        assert!(card.score_bps.is_some());
        assert_eq!(card.method_version, c.method_version);
    }

    #[test]
    fn below_min_samples_is_ineligible_and_unscored() {
        let c = cfg(); // min_samples = 3
        let trips = vec![trip(5_000, 60, 1), trip(3_000, 60, 1)];
        let card = score_window("leader-1", "SOL", &trips, "7d", &c, Utc::now());
        assert_eq!(card.sample_size, 2);
        assert!(!card.eligible);
        assert_eq!(card.score_bps, None, "not scored must not read as zero");
    }

    #[test]
    fn wash_filter_off_means_nothing_is_eligible() {
        let mut c = cfg();
        c.exclude_wash = false;
        let trips = vec![trip(5_000, 60, 1), trip(3_000, 60, 1), trip(1_000, 60, 1)];
        let card = score_window("leader-1", "SOL", &trips, "7d", &c, Utc::now());
        assert_eq!(card.sample_size, 3);
        assert!(!card.eligible, "the wash filter did not run");
        assert_eq!(card.score_bps, None);
    }

    #[test]
    fn wash_trips_are_counted_but_kept_when_filter_is_off() {
        let mut c = cfg();
        c.exclude_wash = false;
        let trips = vec![trip(9_000, 1, 0), trip(5_000, 60, 1), trip(3_000, 60, 1)];
        let card = score_window("leader-1", "SOL", &trips, "7d", &c, Utc::now());
        assert_eq!(card.wash_excluded, 1);
        assert_eq!(card.sample_size, 3, "kept because the filter is off");
    }

    #[test]
    fn other_leaders_and_quote_assets_are_never_mixed() {
        let c = cfg();
        let mut other_asset = trip(50_000, 60, 1);
        other_asset.quote_asset = "USDC".into();
        let mut other_leader = trip(50_000, 60, 1);
        other_leader.leader = "leader-2".into();
        let trips = vec![trip(1_000, 60, 1), other_asset, other_leader];
        let card = score_window("leader-1", "SOL", &trips, "all", &c, Utc::now());
        assert_eq!(card.sample_size, 1);
        assert_eq!(card.realized_pnl_micros, 1_000);
    }

    #[test]
    fn window_membership_uses_close_time() {
        let c = cfg();
        let now = Utc::now();
        let trips = vec![trip(1_000, 60, 1), trip(2_000, 60, 10), trip(4_000, 60, 40)];
        let week = score_window("leader-1", "SOL", &trips, "7d", &c, now);
        assert_eq!(week.sample_size, 1);
        let month = score_window("leader-1", "SOL", &trips, "30d", &c, now);
        assert_eq!(month.sample_size, 2);
        let all = score_window("leader-1", "SOL", &trips, "all", &c, now);
        assert_eq!(all.sample_size, 3);
    }

    #[test]
    fn recipe_v1_is_bounded_and_monotone_in_win_rate() {
        // All wins, profit factor capped: (6*10000 + 40000)/10 = 10000.
        assert_eq!(recipe_v1(10, 10, 1_000_000, 1), 10_000);
        // No wins, no profit: 0.
        assert_eq!(recipe_v1(0, 10, 0, 1_000), 0);
        // 50% wins, PF 1.0: (6*5000 + 10000)/10 = 4000.
        assert_eq!(recipe_v1(5, 10, 1_000, 1_000), 4_000);
        // Many tiny wins against one huge loss: win rate high, PF ~ 0.
        let score = recipe_v1(99, 100, 99, 1_000_000);
        assert!(score <= 5_940, "profit factor must drag the score: {score}");
        // More wins at the same economics never lowers the score.
        assert!(recipe_v1(8, 10, 1_000, 1_000) >= recipe_v1(5, 10, 1_000, 1_000));
    }

    #[test]
    fn recipe_v1_does_not_overflow_on_extreme_amounts() {
        let s = recipe_v1(u32::MAX, u32::MAX, i64::MAX, 1);
        assert!(s <= 10_000);
        let s = recipe_v1(0, u32::MAX, 0, i64::MAX);
        assert_eq!(s, 0);
    }

    #[test]
    fn median_hold_handles_odd_even_and_empty() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [7]), Some(7));
        assert_eq!(median(&mut [9, 1, 5]), Some(5));
        assert_eq!(median(&mut [1, 2, 3, 10]), Some(2)); // floor((2+3)/2)
        assert_eq!(median(&mut [u64::MAX, u64::MAX]), Some(u64::MAX));
    }

    #[test]
    fn an_empty_leader_is_a_zero_sample_card_not_a_panic() {
        let card = score_window("leader-1", "SOL", &[], "7d", &cfg(), Utc::now());
        assert_eq!(card.sample_size, 0);
        assert_eq!(card.win_count + card.loss_count, 0);
        assert_eq!(card.median_hold_secs, None);
        assert!(!card.eligible);
        assert_eq!(card.score_bps, None);
        assert_eq!(card.realized_pnl_micros, 0);
    }

    #[test]
    fn scorecard_invariants_match_the_0085_checks() {
        let c = cfg();
        let trips = vec![trip(5_000, 60, 1), trip(-3_000, 90, 2), trip(1_000, 30, 3)];
        let card = score_window("leader-1", "SOL", &trips, "all", &c, Utc::now());
        assert!(card.win_count + card.loss_count <= card.sample_size);
        assert_eq!(card.eligible, card.score_bps.is_some());
        assert!(!card.eligible || card.sample_size >= card.min_samples);
        assert!(card.gross_profit_micros >= 0 && card.gross_loss_micros >= 0);
        assert!(card.score_bps.is_none_or(|s| s <= 10_000));
    }
}

//! Aggregation and ranking over scorecards — the read side of discovery.
//!
//! Ranking rules (all enforced here, not left to the caller):
//! * only ELIGIBLE cards are ranked — an unsampled or wash-inflated wallet
//!   never appears in a discovery result;
//! * one window + one method version per ranking — scores from different
//!   recipes are never compared;
//! * deterministic order: score descending, then sample size descending,
//!   then leader address ascending (a tie must not reorder between runs);
//! * `max_candidates` is a hard cap, applied AFTER ordering.

use bot_core::config::CopyDiscoveryConfig;
use chrono::{DateTime, Utc};

use super::scoring::{is_window, score_window, RoundTrip, Scorecard};

/// Score every leader present in `trips` across the configured windows, for
/// ONE quote asset. Trips in another quote asset are ignored by the scorer;
/// the caller runs this once per asset it supports.
pub fn score_all(
    trips: &[RoundTrip],
    quote_asset: &str,
    cfg: &CopyDiscoveryConfig,
    now: DateTime<Utc>,
) -> Vec<Scorecard> {
    let mut leaders: Vec<&str> = trips
        .iter()
        .filter(|t| t.quote_asset == quote_asset)
        .map(|t| t.leader.as_str())
        .collect();
    leaders.sort_unstable();
    leaders.dedup();
    let mut cards = Vec::new();
    for leader in leaders {
        for window in &cfg.windows {
            let window = window.trim().to_ascii_lowercase();
            if !is_window(&window) {
                // Config validation already refuses unknown windows; skip
                // defensively rather than scoring a window that cannot exist
                // in the 0085 vocabulary.
                continue;
            }
            cards.push(score_window(leader, quote_asset, trips, &window, cfg, now));
        }
    }
    cards
}

/// Rank eligible cards for one window + method version.
///
/// Returns owned cards (cloned) in discovery order, capped at
/// `cfg.max_candidates`. Cards of another window, another method version,
/// another quote asset, or ineligible cards are excluded.
pub fn rank(
    cards: &[Scorecard],
    window: &str,
    quote_asset: &str,
    cfg: &CopyDiscoveryConfig,
) -> Vec<Scorecard> {
    let mut eligible: Vec<&Scorecard> = cards
        .iter()
        .filter(|c| {
            c.eligible
                && c.window == window
                && c.quote_asset == quote_asset
                && c.method_version == cfg.method_version
                && c.score_bps.is_some()
        })
        .collect();
    eligible.sort_by(|a, b| {
        b.score_bps
            .cmp(&a.score_bps)
            .then(b.sample_size.cmp(&a.sample_size))
            .then(a.leader.cmp(&b.leader))
    });
    eligible
        .into_iter()
        .take(cfg.max_candidates as usize)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn cfg() -> CopyDiscoveryConfig {
        CopyDiscoveryConfig {
            min_samples: 2,
            windows: vec!["7d".into(), "30d".into()],
            max_candidates: 2,
            ..CopyDiscoveryConfig::default()
        }
    }

    fn trip(leader: &str, pnl: i64, age_days: i64) -> RoundTrip {
        RoundTrip {
            leader: leader.into(),
            quote_asset: "SOL".into(),
            realized_pnl_micros: pnl,
            hold_secs: 60,
            closed_at: Utc::now() - Duration::days(age_days),
            counterparty: None,
        }
    }

    #[test]
    fn score_all_covers_every_leader_and_configured_window() {
        let trips = vec![
            trip("a", 1_000, 1),
            trip("a", 2_000, 2),
            trip("b", -500, 1),
            trip("b", 3_000, 12),
        ];
        let cards = score_all(&trips, "SOL", &cfg(), Utc::now());
        assert_eq!(cards.len(), 4, "2 leaders x 2 windows");
        let a7 = cards
            .iter()
            .find(|c| c.leader == "a" && c.window == "7d")
            .unwrap();
        assert_eq!(a7.sample_size, 2);
        let b7 = cards
            .iter()
            .find(|c| c.leader == "b" && c.window == "7d")
            .unwrap();
        assert_eq!(b7.sample_size, 1, "the 12-day trip is outside 7d");
        assert!(!b7.eligible);
    }

    #[test]
    fn score_all_ignores_other_quote_assets_entirely() {
        let mut usdc = trip("c", 9_000, 1);
        usdc.quote_asset = "USDC".into();
        let cards = score_all(&[usdc], "SOL", &cfg(), Utc::now());
        assert!(cards.is_empty());
    }

    #[test]
    fn ranking_is_eligible_only_and_deterministic() {
        let trips = vec![
            trip("a", 1_000, 1),
            trip("a", 1_000, 1),
            trip("b", 1_000, 1),
            trip("b", 1_000, 1),
            trip("c", 1_000, 1), // only one sample: ineligible
        ];
        let cards = score_all(&trips, "SOL", &cfg(), Utc::now());
        let ranked = rank(&cards, "7d", "SOL", &cfg());
        assert_eq!(ranked.len(), 2);
        assert!(ranked.iter().all(|c| c.eligible));
        // Same score and sample: leader address ascending breaks the tie.
        assert_eq!(ranked[0].leader, "a");
        assert_eq!(ranked[1].leader, "b");
        // Re-running on the same input gives the same order.
        let again = rank(&cards, "7d", "SOL", &cfg());
        assert_eq!(ranked, again);
    }

    #[test]
    fn higher_score_beats_higher_sample_and_cap_applies_after_order() {
        let c = cfg();
        let mut trips = vec![
            // "big": 2 wins 2 losses => win rate 50%, PF 1 => 4000.
            trip("big", 1_000, 1),
            trip("big", 1_000, 1),
            trip("big", -1_000, 1),
            trip("big", -1_000, 1),
            // "sharp": 3 wins, no loss => capped PF => 10000.
            trip("sharp", 1_000, 1),
            trip("sharp", 1_000, 1),
            trip("sharp", 1_000, 1),
        ];
        // A third eligible leader to prove the cap drops the LAST, not the best.
        trips.extend([
            trip("mid", 1_000, 1),
            trip("mid", -1_000, 1),
            trip("mid", 1_000, 1),
        ]);
        let cards = score_all(&trips, "SOL", &c, Utc::now());
        let ranked = rank(&cards, "7d", "SOL", &c);
        assert_eq!(ranked.len(), c.max_candidates as usize);
        assert_eq!(ranked[0].leader, "sharp");
        assert!(ranked[0].score_bps.unwrap() >= ranked[1].score_bps.unwrap());
        assert!(!ranked.iter().any(|r| r.leader == "big"));
    }

    #[test]
    fn ranking_never_mixes_windows_methods_or_assets() {
        let c = cfg();
        let trips = vec![trip("a", 1_000, 1), trip("a", 1_000, 1)];
        let mut cards = score_all(&trips, "SOL", &c, Utc::now());
        // A card from another method version must not be comparable.
        let mut foreign = cards[0].clone();
        foreign.method_version = "leader-score-v0".into();
        foreign.score_bps = Some(10_000);
        cards.push(foreign);
        let ranked = rank(&cards, "7d", "SOL", &c);
        assert!(ranked.iter().all(|r| r.method_version == c.method_version));
        assert!(rank(&cards, "90d", "SOL", &c).is_empty());
        assert!(rank(&cards, "7d", "USDC", &c).is_empty());
    }

    #[test]
    fn empty_input_ranks_nothing() {
        assert!(score_all(&[], "SOL", &cfg(), Utc::now()).is_empty());
        assert!(rank(&[], "7d", "SOL", &cfg()).is_empty());
    }
}

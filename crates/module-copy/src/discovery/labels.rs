//! Derived, honest labels for a scorecard.
//!
//! A label is a VIEW over the stored numbers, never new information: every
//! label below can be recomputed from the card alone. An ineligible card
//! gets exactly one label — `InsufficientSample` — because attaching a
//! performance claim to an unsampled wallet is how discovery starts lying.
//!
//! The vocabulary is closed; new labels require a `method_version` bump so
//! an old card is never silently re-labelled by a new recipe.

use super::scoring::Scorecard;

/// Closed label vocabulary (stable string ids for API/CSV surfaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderLabel {
    /// Not eligible: too few closed round trips, or the wash filter did not
    /// run. The ONLY label an ineligible card can carry.
    InsufficientSample,
    /// More trips were dropped as wash-like than were kept. The track record
    /// that remains may be a curated fragment.
    WashHeavy,
    /// Eligible and win rate >= 60%.
    ConsistentWinner,
    /// Eligible and median hold <= 60 seconds: a fast-turnover style, which
    /// a copier with slower execution may not be able to mirror.
    HighTurnover,
    /// Eligible and realized PnL > 0 over the window.
    Profitable,
    /// Eligible and realized PnL < 0 over the window.
    Losing,
}

impl LeaderLabel {
    /// Stable string id for API/CSV surfaces.
    pub fn as_str(&self) -> &'static str {
        match self {
            LeaderLabel::InsufficientSample => "insufficient_sample",
            LeaderLabel::WashHeavy => "wash_heavy",
            LeaderLabel::ConsistentWinner => "consistent_winner",
            LeaderLabel::HighTurnover => "high_turnover",
            LeaderLabel::Profitable => "profitable",
            LeaderLabel::Losing => "losing",
        }
    }

    /// Every label, stable order.
    pub const ALL: [LeaderLabel; 6] = [
        LeaderLabel::InsufficientSample,
        LeaderLabel::WashHeavy,
        LeaderLabel::ConsistentWinner,
        LeaderLabel::HighTurnover,
        LeaderLabel::Profitable,
        LeaderLabel::Losing,
    ];
}

/// Derive the labels for one card. Order is stable (declaration order).
pub fn labels(card: &Scorecard) -> Vec<LeaderLabel> {
    if !card.eligible {
        return vec![LeaderLabel::InsufficientSample];
    }
    let mut out = Vec::new();
    // Wash-heavy compares dropped trips against KEPT trips: dropping 6 of 10
    // (6 > 4 kept) is heavy; dropping 4 of 10 is not.
    if card.wash_excluded > card.sample_size {
        out.push(LeaderLabel::WashHeavy);
    }
    // Win rate in bps, integer floor — same arithmetic as the score recipe.
    if card.sample_size > 0 {
        let win_rate_bps = u64::from(card.win_count) * 10_000 / u64::from(card.sample_size);
        if win_rate_bps >= 6_000 {
            out.push(LeaderLabel::ConsistentWinner);
        }
    }
    if card.median_hold_secs.is_some_and(|h| h <= 60) {
        out.push(LeaderLabel::HighTurnover);
    }
    if card.realized_pnl_micros > 0 {
        out.push(LeaderLabel::Profitable);
    } else if card.realized_pnl_micros < 0 {
        out.push(LeaderLabel::Losing);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::scoring::{score_window, RoundTrip};
    use bot_core::config::CopyDiscoveryConfig;
    use chrono::{Duration, Utc};

    fn cfg() -> CopyDiscoveryConfig {
        CopyDiscoveryConfig {
            min_samples: 2,
            ..CopyDiscoveryConfig::default()
        }
    }

    fn trip(pnl: i64, hold: u64) -> RoundTrip {
        RoundTrip {
            leader: "l".into(),
            quote_asset: "SOL".into(),
            realized_pnl_micros: pnl,
            hold_secs: hold,
            closed_at: Utc::now() - Duration::days(1),
            counterparty: None,
        }
    }

    #[test]
    fn ineligible_cards_get_exactly_one_label() {
        let card = score_window("l", "SOL", &[trip(1_000, 60)], "7d", &cfg(), Utc::now());
        assert_eq!(labels(&card), vec![LeaderLabel::InsufficientSample]);
    }

    #[test]
    fn a_consistent_fast_winner_is_labelled_from_its_numbers() {
        let trips = vec![trip(1_000, 30), trip(2_000, 45), trip(1_500, 50)];
        let card = score_window("l", "SOL", &trips, "7d", &cfg(), Utc::now());
        let l = labels(&card);
        assert!(l.contains(&LeaderLabel::ConsistentWinner));
        assert!(l.contains(&LeaderLabel::HighTurnover));
        assert!(l.contains(&LeaderLabel::Profitable));
        assert!(!l.contains(&LeaderLabel::Losing));
        assert!(!l.contains(&LeaderLabel::WashHeavy));
    }

    #[test]
    fn a_losing_leader_is_labelled_losing_not_profitable() {
        let trips = vec![trip(-1_000, 300), trip(-2_000, 400), trip(500, 350)];
        let card = score_window("l", "SOL", &trips, "7d", &cfg(), Utc::now());
        let l = labels(&card);
        assert!(l.contains(&LeaderLabel::Losing));
        assert!(!l.contains(&LeaderLabel::Profitable));
        assert!(!l.contains(&LeaderLabel::ConsistentWinner));
        assert!(!l.contains(&LeaderLabel::HighTurnover));
    }

    #[test]
    fn wash_heavy_needs_more_dropped_than_kept() {
        let mut trips = vec![trip(1_000, 60), trip(1_000, 60)];
        // Three wash-like trips dropped, two kept: 3 > 2 => heavy.
        trips.extend([trip(9_000, 1), trip(9_000, 1), trip(9_000, 1)]);
        let card = score_window("l", "SOL", &trips, "7d", &cfg(), Utc::now());
        assert_eq!(card.wash_excluded, 3);
        assert_eq!(card.sample_size, 2);
        assert!(labels(&card).contains(&LeaderLabel::WashHeavy));
    }

    #[test]
    fn breakeven_is_neither_profitable_nor_losing() {
        let trips = vec![trip(0, 300), trip(0, 400)];
        let card = score_window("l", "SOL", &trips, "7d", &cfg(), Utc::now());
        let l = labels(&card);
        assert!(!l.contains(&LeaderLabel::Profitable));
        assert!(!l.contains(&LeaderLabel::Losing));
    }

    #[test]
    fn label_ids_are_unique_and_nonempty() {
        let mut ids: Vec<&str> = LeaderLabel::ALL.iter().map(|l| l.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), LeaderLabel::ALL.len());
        assert!(ids.iter().all(|s| !s.is_empty()));
    }
}

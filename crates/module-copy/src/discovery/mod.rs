//! Leader discovery — propose wallets worth following, honestly.
//!
//! Discovery is a PROPOSAL surface, never an execution path: a ranked wallet
//! still goes through the tenant's own copy configuration, risk engine and
//! guards before anything is mirrored. Nothing here signs or sends.
//!
//! The pieces:
//! * [`scoring`] — closed round trips → scorecards (realized PnL only,
//!   integer micros, wash filter, `min_samples` gate, versioned recipe);
//! * [`round_trips`] — observed integer legs → CLOSED trips (FIFO cost basis,
//!   exact conservation, no invented entry, refusals reported);
//! * [`stats`] — aggregation per leader/window and deterministic ranking of
//!   ELIGIBLE cards only;
//! * [`labels`] — derived views over a card's own numbers (an ineligible
//!   card gets exactly one label: `insufficient_sample`);
//! * [`import`] — watch-list text → validated entries for the tenant's
//!   `wallet_tracker` (0084), with per-line errors instead of silent skips.
//!
//! Derived scorecards persist to the PUBLIC `leader_stats` table (0085) via
//! `bot_core::db::leader_stats`; the watch list itself is tenant-scoped
//! (`bot_core::trading_repository::wallet_tracker`). The split is deliberate:
//! a track record is a fact about a public wallet, a watch list is private.

pub mod import;
pub mod labels;
pub mod round_trips;
pub mod scoring;
pub mod stats;

pub use import::{parse_watchlist, ImportEntry, ImportError, ImportErrorReason, ImportReport};
pub use labels::{labels, LeaderLabel};
pub use round_trips::{pair, Leg, LegRefusal, LegSide, PairReport, RefusedLeg};
pub use scoring::{
    is_window, score_window, wash_reason, RoundTrip, Scorecard, WashReason, WINDOWS,
};
pub use stats::{rank, score_all};

/// Convert a scorecard into its public storage row (0085). The conversion is
/// lossless: every honesty column travels with the numbers.
impl From<&Scorecard> for bot_core::db::leader_stats::LeaderStatsRow {
    fn from(c: &Scorecard) -> Self {
        bot_core::db::leader_stats::LeaderStatsRow {
            leader: c.leader.clone(),
            window: c.window.clone(),
            quote_asset: c.quote_asset.clone(),
            sample_size: c.sample_size,
            min_samples: c.min_samples,
            win_count: c.win_count,
            loss_count: c.loss_count,
            wash_excluded: c.wash_excluded,
            realized_pnl_micros: c.realized_pnl_micros,
            gross_profit_micros: c.gross_profit_micros,
            gross_loss_micros: c.gross_loss_micros,
            median_hold_secs: c.median_hold_secs,
            eligible: c.eligible,
            score_bps: c.score_bps,
            method_version: c.method_version.clone(),
            computed_at: c.computed_at,
        }
    }
}

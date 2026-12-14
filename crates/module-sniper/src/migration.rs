//! Bonding-curve → AMM migration watcher (`[sniper.migration]`).
//!
//! A pump.fun launch lives on a bonding curve until the curve completes,
//! then migrates to a PumpSwap pool. This watcher tracks that lifecycle per
//! mint so the sniper can (a) arm a "final stretch" watch before completion,
//! (b) notice the new pool within a bounded window, and (c) refuse to act on
//! the same mint twice inside a cooldown.
//!
//! It is a pure state machine: observations (curve progress, completion, a
//! pool address) go in, decisions come out. It never fetches, never signs and
//! never routes by itself — `act_on_migration = false` (the default) means
//! observe-and-report only. The actual entry routing for a graduated curve
//! already lives in `market::select_route`; this watcher adds the timing and
//! cooldown discipline around it, not a second execution path.
//!
//! Honesty rules:
//! * progress is an integer percent computed at the boundary from the
//!   curve's own reserves — the state machine never does float math;
//! * a pool observed AFTER the watch window expired is reported as `Late`,
//!   never silently treated as actionable;
//! * memory is bounded: finished watches are evicted oldest-first.

use std::collections::HashMap;

use bot_core::config::MigrationWatchConfig;
use chrono::{DateTime, Duration, Utc};
use solana_sdk::pubkey::Pubkey;

/// Most mints tracked at once. Finished watches are evicted oldest-first so
/// a launch storm cannot grow this without bound.
pub const MAX_WATCHED: usize = 4_096;

/// Lifecycle phase of one watched mint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPhase {
    /// Curve below the final-stretch threshold.
    Watching,
    /// Curve progress reached `final_stretch_pct`.
    FinalStretch,
    /// Curve completed; waiting for the new pool within `pool_watch_secs`.
    AwaitingPool,
    /// The new pool was observed inside the window.
    PoolFound,
    /// The pool window expired without a pool observation.
    TimedOut,
}

impl MigrationPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            MigrationPhase::Watching => "watching",
            MigrationPhase::FinalStretch => "final_stretch",
            MigrationPhase::AwaitingPool => "awaiting_pool",
            MigrationPhase::PoolFound => "pool_found",
            MigrationPhase::TimedOut => "timed_out",
        }
    }
}

/// What one observation changed. `None`-like variants are explicit so the
/// caller can audit every transition instead of guessing from silence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationUpdate {
    /// No state change worth reporting (same phase, progress below gate).
    Unchanged,
    /// The watch armed (progress crossed the final-stretch threshold).
    ArmedFinalStretch { progress_pct: u8 },
    /// The curve completed; the pool window is now open.
    CurveComplete,
    /// A pool was observed inside the window.
    PoolFound { pool: Pubkey },
    /// A pool was observed but the window had already expired.
    PoolLate { pool: Pubkey },
    /// The pool window expired.
    WindowExpired,
    /// The mint is inside its per-mint action cooldown.
    Cooldown { until: DateTime<Utc> },
}

#[derive(Debug, Clone)]
struct MintWatch {
    phase: MigrationPhase,
    progress_pct: u8,
    complete_at: Option<DateTime<Utc>>,
    pool: Option<Pubkey>,
    last_action_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

/// The per-mint migration state machine.
pub struct MigrationWatcher {
    cfg: MigrationWatchConfig,
    watches: HashMap<Pubkey, MintWatch>,
}

impl MigrationWatcher {
    pub fn new(cfg: MigrationWatchConfig) -> Self {
        MigrationWatcher {
            cfg,
            watches: HashMap::new(),
        }
    }

    /// Is watching enabled at all?
    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    /// Current phase for a mint, if watched.
    pub fn phase(&self, mint: &Pubkey) -> Option<MigrationPhase> {
        self.watches.get(mint).map(|w| w.phase)
    }

    /// Number of tracked mints (bounded by [`MAX_WATCHED`]).
    pub fn len(&self) -> usize {
        self.watches.len()
    }

    pub fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    /// Observe the curve's sold fraction as an integer percent (0..=100) and
    /// whether the curve reports completion. Returns the transition.
    ///
    /// `progress_pct` is clamped to 100; the caller computes it from the
    /// curve's real reserves at the boundary (see `curve_progress_pct`).
    pub fn observe_curve(
        &mut self,
        mint: &Pubkey,
        progress_pct: u8,
        complete: bool,
        now: DateTime<Utc>,
    ) -> MigrationUpdate {
        if !self.cfg.enabled {
            return MigrationUpdate::Unchanged;
        }
        let progress_pct = progress_pct.min(100);
        let window = self.cfg.pool_watch_secs;
        self.evict_if_full(now);
        let watch = self.watches.entry(*mint).or_insert(MintWatch {
            phase: MigrationPhase::Watching,
            progress_pct: 0,
            complete_at: None,
            pool: None,
            last_action_at: None,
            updated_at: now,
        });
        watch.updated_at = now;
        watch.progress_pct = watch.progress_pct.max(progress_pct);

        if complete && watch.complete_at.is_none() {
            watch.complete_at = Some(now);
            watch.phase = MigrationPhase::AwaitingPool;
            return MigrationUpdate::CurveComplete;
        }
        if watch.phase == MigrationPhase::AwaitingPool {
            if Self::window_expired(window, watch, now) {
                watch.phase = MigrationPhase::TimedOut;
                return MigrationUpdate::WindowExpired;
            }
            return MigrationUpdate::Unchanged;
        }
        if watch.phase == MigrationPhase::Watching && progress_pct >= self.cfg.final_stretch_pct {
            watch.phase = MigrationPhase::FinalStretch;
            return MigrationUpdate::ArmedFinalStretch { progress_pct };
        }
        MigrationUpdate::Unchanged
    }

    /// Observe the new AMM pool for a mint. Only meaningful after the curve
    /// completed; a pool seen before completion or after the window is
    /// reported, never silently accepted as actionable.
    pub fn observe_pool(
        &mut self,
        mint: &Pubkey,
        pool: &Pubkey,
        now: DateTime<Utc>,
    ) -> MigrationUpdate {
        if !self.cfg.enabled {
            return MigrationUpdate::Unchanged;
        }
        let window = self.cfg.pool_watch_secs;
        let Some(watch) = self.watches.get_mut(mint) else {
            return MigrationUpdate::Unchanged;
        };
        watch.updated_at = now;
        match watch.phase {
            MigrationPhase::AwaitingPool => {
                if Self::window_expired(window, watch, now) {
                    watch.phase = MigrationPhase::TimedOut;
                    return MigrationUpdate::PoolLate { pool: *pool };
                }
                watch.phase = MigrationPhase::PoolFound;
                watch.pool = Some(*pool);
                MigrationUpdate::PoolFound { pool: *pool }
            }
            MigrationPhase::PoolFound => MigrationUpdate::Unchanged,
            MigrationPhase::TimedOut => MigrationUpdate::PoolLate { pool: *pool },
            // A pool before completion is not a migration this watcher can
            // vouch for; report nothing rather than inventing a transition.
            _ => MigrationUpdate::Unchanged,
        }
    }

    /// May the sniper ACT on this mint's migration right now?
    ///
    /// Requires `act_on_migration`, a found pool, and the per-mint cooldown
    /// elapsed. A successful check records the action time, so the next call
    /// inside the cooldown returns `Cooldown`.
    pub fn should_act(&mut self, mint: &Pubkey, now: DateTime<Utc>) -> MigrationUpdate {
        if !self.cfg.enabled || !self.cfg.act_on_migration {
            return MigrationUpdate::Unchanged;
        }
        let Some(watch) = self.watches.get_mut(mint) else {
            return MigrationUpdate::Unchanged;
        };
        if watch.phase != MigrationPhase::PoolFound {
            return MigrationUpdate::Unchanged;
        }
        if let Some(last) = watch.last_action_at {
            let until = last + Duration::seconds(self.cfg.per_mint_cooldown_secs as i64);
            if now < until {
                return MigrationUpdate::Cooldown { until };
            }
        }
        watch.last_action_at = Some(now);
        watch.updated_at = now;
        MigrationUpdate::PoolFound {
            pool: watch.pool.expect("PoolFound implies a pool"),
        }
    }

    fn window_expired(pool_watch_secs: u64, watch: &MintWatch, now: DateTime<Utc>) -> bool {
        match watch.complete_at {
            Some(at) => now >= at + Duration::seconds(pool_watch_secs as i64),
            None => false,
        }
    }

    /// Evict the oldest finished watch when at capacity. Active watches
    /// (Watching/FinalStretch/AwaitingPool) are never evicted for a finished
    /// one; if every slot is active the oldest updated watch goes.
    fn evict_if_full(&mut self, _now: DateTime<Utc>) {
        if self.watches.len() < MAX_WATCHED {
            return;
        }
        let finished =
            |p: MigrationPhase| matches!(p, MigrationPhase::PoolFound | MigrationPhase::TimedOut);
        let victim = self
            .watches
            .iter()
            .filter(|(_, w)| finished(w.phase))
            .min_by_key(|(_, w)| w.updated_at)
            .map(|(k, _)| *k)
            .or_else(|| {
                self.watches
                    .iter()
                    .min_by_key(|(_, w)| w.updated_at)
                    .map(|(k, _)| *k)
            });
        if let Some(k) = victim {
            self.watches.remove(&k);
        }
    }
}

/// Integer percent of the curve sold, computed from raw reserves at the
/// boundary. `token_total_supply == 0` ⇒ 0 (nothing to price). Saturating
/// subtraction keeps a reserve larger than supply (a data defect) at 0
/// rather than wrapping.
pub fn curve_progress_pct(token_total_supply: u64, real_token_reserves: u64) -> u8 {
    if token_total_supply == 0 {
        return 0;
    }
    let sold = token_total_supply.saturating_sub(real_token_reserves);
    let pct = (u128::from(sold) * 100) / u128::from(token_total_supply);
    pct.min(100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> MigrationWatchConfig {
        MigrationWatchConfig {
            enabled: true,
            final_stretch_pct: 90,
            pool_watch_secs: 120,
            per_mint_cooldown_secs: 60,
            act_on_migration: true,
            ..MigrationWatchConfig::default()
        }
    }

    fn mint(n: u8) -> Pubkey {
        Pubkey::new_from_array([n; 32])
    }

    #[test]
    fn progress_percent_is_integer_and_saturating() {
        assert_eq!(curve_progress_pct(0, 0), 0);
        assert_eq!(curve_progress_pct(1_000, 1_000), 0);
        assert_eq!(curve_progress_pct(1_000, 100), 90);
        assert_eq!(curve_progress_pct(1_000, 0), 100);
        // A reserve larger than supply is a data defect: clamp at 0, no wrap.
        assert_eq!(curve_progress_pct(1_000, 2_000), 0);
        assert_eq!(curve_progress_pct(u64::MAX, 0), 100);
    }

    #[test]
    fn lifecycle_arms_completes_finds_pool_and_acts() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(1);
        let t0 = Utc::now();
        assert_eq!(
            w.observe_curve(&m, 50, false, t0),
            MigrationUpdate::Unchanged
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::Watching));
        assert_eq!(
            w.observe_curve(&m, 92, false, t0),
            MigrationUpdate::ArmedFinalStretch { progress_pct: 92 }
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::FinalStretch));
        assert_eq!(
            w.observe_curve(&m, 100, true, t0),
            MigrationUpdate::CurveComplete
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::AwaitingPool));
        let pool = mint(9);
        assert_eq!(
            w.observe_pool(&m, &pool, t0 + Duration::seconds(10)),
            MigrationUpdate::PoolFound { pool }
        );
        assert_eq!(
            w.should_act(&m, t0 + Duration::seconds(11)),
            MigrationUpdate::PoolFound { pool }
        );
    }

    #[test]
    fn per_mint_cooldown_blocks_a_second_action() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(2);
        let t0 = Utc::now();
        w.observe_curve(&m, 100, true, t0);
        w.observe_pool(&m, &mint(9), t0);
        assert!(matches!(
            w.should_act(&m, t0),
            MigrationUpdate::PoolFound { .. }
        ));
        let again = w.should_act(&m, t0 + Duration::seconds(30));
        match again {
            MigrationUpdate::Cooldown { until } => {
                assert_eq!(until, t0 + Duration::seconds(60));
            }
            other => panic!("expected cooldown, got {other:?}"),
        }
        // After the cooldown the action is allowed again.
        assert!(matches!(
            w.should_act(&m, t0 + Duration::seconds(61)),
            MigrationUpdate::PoolFound { .. }
        ));
    }

    #[test]
    fn a_pool_after_the_window_is_late_not_actionable() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(3);
        let t0 = Utc::now();
        w.observe_curve(&m, 100, true, t0);
        let late = t0 + Duration::seconds(121);
        assert_eq!(
            w.observe_pool(&m, &mint(9), late),
            MigrationUpdate::PoolLate { pool: mint(9) }
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::TimedOut));
        assert_eq!(w.should_act(&m, late), MigrationUpdate::Unchanged);
    }

    #[test]
    fn the_window_expires_even_without_a_pool_observation() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(4);
        let t0 = Utc::now();
        w.observe_curve(&m, 100, true, t0);
        assert_eq!(
            w.observe_curve(&m, 100, true, t0 + Duration::seconds(121)),
            MigrationUpdate::WindowExpired
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::TimedOut));
    }

    #[test]
    fn disabled_watcher_and_observe_only_mode_never_act() {
        let mut off = MigrationWatcher::new(MigrationWatchConfig::default());
        let m = mint(5);
        let t0 = Utc::now();
        assert_eq!(
            off.observe_curve(&m, 100, true, t0),
            MigrationUpdate::Unchanged
        );
        assert!(off.is_empty());

        let mut observe_only = MigrationWatcher::new(MigrationWatchConfig {
            act_on_migration: false,
            ..cfg()
        });
        observe_only.observe_curve(&m, 100, true, t0);
        observe_only.observe_pool(&m, &mint(9), t0);
        assert_eq!(observe_only.should_act(&m, t0), MigrationUpdate::Unchanged);
        assert_eq!(observe_only.phase(&m), Some(MigrationPhase::PoolFound));
    }

    #[test]
    fn progress_never_regresses_and_completion_is_once() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(6);
        let t0 = Utc::now();
        w.observe_curve(&m, 95, false, t0);
        // A later, lower reading does not disarm the watch.
        assert_eq!(
            w.observe_curve(&m, 80, false, t0),
            MigrationUpdate::Unchanged
        );
        assert_eq!(w.phase(&m), Some(MigrationPhase::FinalStretch));
        assert_eq!(
            w.observe_curve(&m, 100, true, t0),
            MigrationUpdate::CurveComplete
        );
        // Completion is reported once.
        assert_eq!(
            w.observe_curve(&m, 100, true, t0),
            MigrationUpdate::Unchanged
        );
    }

    #[test]
    fn memory_is_bounded_and_finished_watches_evict_first() {
        let mut w = MigrationWatcher::new(cfg());
        let t0 = Utc::now();
        // Fill to capacity with finished watches.
        for i in 0..MAX_WATCHED {
            let m = Pubkey::new_from_array({
                let mut a = [0u8; 32];
                a[0..8].copy_from_slice(&(i as u64).to_le_bytes());
                a
            });
            w.observe_curve(&m, 100, true, t0);
            w.observe_pool(&m, &mint(9), t0);
        }
        assert_eq!(w.len(), MAX_WATCHED);
        // One more mint evicts a finished watch, not an active one.
        let active = mint(200);
        w.observe_curve(&active, 50, false, t0 + Duration::seconds(1));
        assert_eq!(w.len(), MAX_WATCHED);
        assert_eq!(w.phase(&active), Some(MigrationPhase::Watching));
    }

    #[test]
    fn a_pool_before_completion_is_not_a_vouched_migration() {
        let mut w = MigrationWatcher::new(cfg());
        let m = mint(7);
        let t0 = Utc::now();
        w.observe_curve(&m, 50, false, t0);
        assert_eq!(w.observe_pool(&m, &mint(9), t0), MigrationUpdate::Unchanged);
        assert_eq!(w.phase(&m), Some(MigrationPhase::Watching));
    }
}

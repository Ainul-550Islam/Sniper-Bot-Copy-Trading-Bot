//! Dynamic tip policy (Part A batch 8) — INTEGER lamports, never floats.
//!
//! Two modes:
//! * `fixed` — always the configured floor;
//! * `percentile` — follow the observed tip distribution at the configured
//!   percentile (nearest-rank), clamped to `[floor, ceiling]`.
//!
//! Two raise rules, applied in order:
//! * **escalation** — when a previous attempt did not land within
//!   `escalate_after_ms`, the tip steps toward the ceiling (bounded);
//! * **provider minimum** — a tip below a provider's VERIFIED minimum is
//!   raised to it, never guessed down. The minimum is honored even above the
//!   ceiling: it is a documented hard floor, not a suggestion.
//!
//! The percentile input is the executor's existing tip oracle sample; this
//! module does no I/O and invents no distribution. An empty sample falls back
//! to the floor (there is nothing to follow).

use bot_core::config::TipPolicyConfig;

/// The closed tip-mode vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipMode {
    /// Always the floor.
    Fixed,
    /// Follow the observed distribution at `percentile`.
    Percentile,
}

/// Why a tip policy config was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipPolicyError {
    /// The mode is outside `fixed`/`percentile`.
    UnknownMode,
    /// `floor_lamports` exceeds `ceiling_lamports`.
    FloorAboveCeiling,
    /// `percentile` is outside 1..=100.
    PercentileOutOfRange,
}

impl TipPolicyError {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            TipPolicyError::UnknownMode => "unknown_mode",
            TipPolicyError::FloorAboveCeiling => "floor_above_ceiling",
            TipPolicyError::PercentileOutOfRange => "percentile_out_of_range",
        }
    }
}

/// A validated tip policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipPolicy {
    mode: TipMode,
    floor: u64,
    ceiling: u64,
    percentile: u8,
    escalate_after_ms: u64,
}

/// Cap on escalation steps so a long-stuck attempt cannot overflow the tip.
const MAX_ESCALATION_STEPS: u32 = 16;

impl TipPolicy {
    /// Validate and build from config (mirrors the config validation bounds).
    pub fn from_config(cfg: &TipPolicyConfig) -> Result<Self, TipPolicyError> {
        let mode = match cfg.mode.trim().to_ascii_lowercase().as_str() {
            "fixed" => TipMode::Fixed,
            "percentile" => TipMode::Percentile,
            _ => return Err(TipPolicyError::UnknownMode),
        };
        if cfg.floor_lamports > cfg.ceiling_lamports {
            return Err(TipPolicyError::FloorAboveCeiling);
        }
        if cfg.percentile == 0 || cfg.percentile > 100 {
            return Err(TipPolicyError::PercentileOutOfRange);
        }
        Ok(TipPolicy {
            mode,
            floor: cfg.floor_lamports,
            ceiling: cfg.ceiling_lamports,
            percentile: cfg.percentile,
            escalate_after_ms: cfg.escalate_after_ms,
        })
    }

    /// The base tip before escalation / provider minimum.
    ///
    /// `fixed` → floor. `percentile` → nearest-rank percentile of `observed`,
    /// clamped to `[floor, ceiling]`; an empty sample → floor.
    pub fn base_tip(&self, observed: &[u64]) -> u64 {
        match self.mode {
            TipMode::Fixed => self.floor,
            TipMode::Percentile => {
                if observed.is_empty() {
                    return self.floor;
                }
                let mut sorted = observed.to_vec();
                sorted.sort_unstable();
                let n = sorted.len();
                // Nearest-rank: rank = ceil(percentile/100 * n), 1-based.
                let rank = (u128::from(self.percentile) * n as u128).div_ceil(100) as usize;
                let idx = rank.saturating_sub(1).min(n - 1);
                sorted[idx].clamp(self.floor, self.ceiling)
            }
        }
    }

    /// How many escalation steps `elapsed_ms` without a landing implies.
    /// `escalate_after_ms = 0` ⇒ never escalate (always 0).
    pub fn escalation_steps(&self, elapsed_ms: u64) -> u32 {
        if self.escalate_after_ms == 0 {
            return 0;
        }
        let steps = elapsed_ms / self.escalate_after_ms;
        steps.min(u64::from(MAX_ESCALATION_STEPS)) as u32
    }

    /// Step `current` toward the ceiling by `steps` increments. Each increment
    /// is a quarter of the `[floor, ceiling]` span (at least 1 lamport when the
    /// span is non-zero). The result is capped at the ceiling.
    pub fn escalate(&self, current: u64, steps: u32) -> u64 {
        if steps == 0 {
            return current.clamp(self.floor, self.ceiling);
        }
        let span = self.ceiling.saturating_sub(self.floor);
        if span == 0 {
            return self.ceiling;
        }
        let increment = (span / 4).max(1);
        let added = u128::from(increment) * u128::from(steps);
        let raised = u128::from(current).saturating_add(added);
        (raised.min(u128::from(self.ceiling))) as u64
    }

    /// Raise `tip` to a provider's verified minimum (never guessed down).
    /// Honored even above the ceiling — a documented minimum is a hard floor.
    pub fn with_provider_min(tip: u64, provider_min: u64) -> u64 {
        tip.max(provider_min)
    }

    /// The full decision: base → escalation → provider minimum.
    pub fn decide(&self, observed: &[u64], provider_min: u64, escalation_steps: u32) -> u64 {
        let base = self.base_tip(observed);
        let escalated = self.escalate(base, escalation_steps);
        Self::with_provider_min(escalated, provider_min)
    }

    /// The configured floor.
    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// The configured ceiling.
    pub fn ceiling(&self) -> u64 {
        self.ceiling
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(mode: &str, floor: u64, ceiling: u64, percentile: u8) -> TipPolicyConfig {
        TipPolicyConfig {
            mode: mode.into(),
            floor_lamports: floor,
            ceiling_lamports: ceiling,
            percentile,
            escalate_after_ms: 0,
        }
    }

    #[test]
    fn validation_matches_the_config_bounds() {
        assert!(TipPolicy::from_config(&cfg("fixed", 0, 1_000_000, 50)).is_ok());
        assert!(TipPolicy::from_config(&cfg("PERCENTILE", 0, 1_000_000, 50)).is_ok());
        assert_eq!(
            TipPolicy::from_config(&cfg("random", 0, 100, 50)).unwrap_err(),
            TipPolicyError::UnknownMode
        );
        assert_eq!(
            TipPolicy::from_config(&cfg("fixed", 200, 100, 50)).unwrap_err(),
            TipPolicyError::FloorAboveCeiling
        );
        assert_eq!(
            TipPolicy::from_config(&cfg("percentile", 0, 100, 0)).unwrap_err(),
            TipPolicyError::PercentileOutOfRange
        );
        assert_eq!(
            TipPolicy::from_config(&cfg("percentile", 0, 100, 101)).unwrap_err(),
            TipPolicyError::PercentileOutOfRange
        );
    }

    #[test]
    fn fixed_always_returns_the_floor() {
        let p = TipPolicy::from_config(&cfg("fixed", 5_000, 1_000_000, 90)).unwrap();
        assert_eq!(p.base_tip(&[]), 5_000);
        assert_eq!(p.base_tip(&[10, 20, 999_999]), 5_000);
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let p = TipPolicy::from_config(&cfg("percentile", 0, 1_000_000, 50)).unwrap();
        let sample = [10, 20, 30, 40, 50];
        assert_eq!(p.base_tip(&sample), 30); // ceil(0.5*5)=3 → idx 2
        let p90 = TipPolicy::from_config(&cfg("percentile", 0, 1_000_000, 90)).unwrap();
        assert_eq!(p90.base_tip(&sample), 50); // ceil(4.5)=5 → idx 4
        let p10 = TipPolicy::from_config(&cfg("percentile", 0, 1_000_000, 10)).unwrap();
        assert_eq!(p10.base_tip(&sample), 10); // ceil(0.5)=1 → idx 0
                                               // Unsorted input is sorted internally.
        assert_eq!(p.base_tip(&[50, 10, 40, 20, 30]), 30);
    }

    #[test]
    fn percentile_clamps_to_floor_and_ceiling() {
        let p = TipPolicy::from_config(&cfg("percentile", 100, 200, 50)).unwrap();
        assert_eq!(p.base_tip(&[1000]), 200); // above ceiling
        assert_eq!(p.base_tip(&[1]), 100); // below floor
        assert_eq!(p.base_tip(&[]), 100); // empty → floor
    }

    #[test]
    fn provider_minimum_is_honored_even_above_ceiling() {
        assert_eq!(TipPolicy::with_provider_min(50, 1_000), 1_000);
        assert_eq!(TipPolicy::with_provider_min(2_000, 1_000), 2_000);
        let p = TipPolicy::from_config(&cfg("percentile", 100, 200, 50)).unwrap();
        // Base clamps to 200, but a verified minimum of 1000 wins.
        assert_eq!(p.decide(&[1000], 1_000, 0), 1_000);
    }

    #[test]
    fn escalation_steps_toward_the_ceiling_and_cap() {
        let mut c = cfg("fixed", 100, 1_000, 50);
        c.escalate_after_ms = 100;
        let p = TipPolicy::from_config(&c).unwrap();
        assert_eq!(p.escalation_steps(0), 0);
        assert_eq!(p.escalation_steps(99), 0);
        assert_eq!(p.escalation_steps(100), 1);
        assert_eq!(p.escalation_steps(350), 3);
        assert_eq!(p.escalation_steps(1_000_000), MAX_ESCALATION_STEPS);
        // span 900 → increment 225.
        assert_eq!(p.escalate(100, 0), 100);
        assert_eq!(p.escalate(100, 1), 325);
        assert_eq!(p.escalate(100, 4), 1_000); // capped at ceiling
        assert_eq!(p.escalate(100, 100), 1_000);
    }

    #[test]
    fn zero_escalate_after_never_escalates() {
        let p = TipPolicy::from_config(&cfg("fixed", 100, 1_000, 50)).unwrap();
        assert_eq!(p.escalation_steps(1_000_000), 0);
        assert_eq!(p.decide(&[], 0, p.escalation_steps(1_000_000)), 100);
    }

    #[test]
    fn flat_span_has_no_escalation_room() {
        let p = TipPolicy::from_config(&cfg("fixed", 500, 500, 50)).unwrap();
        assert_eq!(p.escalate(500, 10), 500);
    }

    #[test]
    fn decide_composes_base_escalation_and_minimum() {
        let mut c = cfg("percentile", 100, 10_000, 50);
        c.escalate_after_ms = 100;
        let p = TipPolicy::from_config(&c).unwrap();
        // sample median 1000 → base 1000; 2 steps → +2*(9900/4=2475)=5950; min 0.
        assert_eq!(p.decide(&[1000], 0, 2), 1000 + 2 * 2475);
        // A provider minimum above the escalated tip wins.
        assert_eq!(p.decide(&[1000], 9_000, 0), 9_000);
    }
}

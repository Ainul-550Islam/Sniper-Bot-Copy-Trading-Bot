//! Public leader-performance storage (migration 0085).
//!
//! NOT tenant-keyed on purpose: a leader's track record is a fact about that
//! public wallet, identical for every organization (same reasoning as
//! `market_candles`, 0083). The private watch list lives in the tenant-scoped
//! `wallet_tracker` (0084) instead.
//!
//! Rules enforced here on top of the migration's CHECKs:
//! * **Every row is validated before SQL** — an ineligible row carries no
//!   score, an eligible row must carry one, wins + losses never exceed the
//!   sample, and an eligible sample always meets its own `min_samples`.
//! * **A stale recompute never rolls back a newer one.** The upsert guard
//!   only accepts a row whose `computed_at` is at least what is stored.
//! * **Ranking reads eligible rows only**, in one window and one method
//!   version, ordered score ↓, sample ↓, leader ↑ — the same deterministic
//!   order the in-memory ranker uses.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::db::{Database, TimedDbError};

type RepoResult<T> = Result<T, TimedDbError>;

/// Largest number of rows one ranked read may return.
pub const MAX_RANK_LIMIT: usize = 1_000;

/// The closed window vocabulary (0085 CHECK).
pub const STAT_WINDOWS: [&str; 4] = ["7d", "30d", "90d", "all"];

/// One derived `leader_stats` row. Money is integer MICROS of `quote_asset`;
/// `realized_pnl_micros` may be negative, gross magnitudes may not.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LeaderStatsRow {
    pub leader: String,
    pub window: String,
    pub quote_asset: String,
    pub sample_size: u32,
    pub min_samples: u32,
    pub win_count: u32,
    pub loss_count: u32,
    pub wash_excluded: u32,
    pub realized_pnl_micros: i64,
    pub gross_profit_micros: i64,
    pub gross_loss_micros: i64,
    pub median_hold_secs: Option<u64>,
    pub eligible: bool,
    pub score_bps: Option<u16>,
    pub method_version: String,
    pub computed_at: DateTime<Utc>,
}

/// Why a row was refused before SQL ran. Stable labels for callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsError {
    EmptyLeader,
    InvalidWindow,
    EmptyQuoteAsset,
    EmptyMethodVersion,
    ZeroMinSamples,
    WinLossExceedsSample,
    NegativeGross,
    EligibilityScoreMismatch,
    EligibleBelowMinSamples,
    ScoreOutOfRange,
    InvalidLimit,
}

impl StatsError {
    pub fn as_str(&self) -> &'static str {
        match self {
            StatsError::EmptyLeader => "empty_leader",
            StatsError::InvalidWindow => "invalid_window",
            StatsError::EmptyQuoteAsset => "empty_quote_asset",
            StatsError::EmptyMethodVersion => "empty_method_version",
            StatsError::ZeroMinSamples => "zero_min_samples",
            StatsError::WinLossExceedsSample => "win_loss_exceeds_sample",
            StatsError::NegativeGross => "negative_gross",
            StatsError::EligibilityScoreMismatch => "eligibility_score_mismatch",
            StatsError::EligibleBelowMinSamples => "eligible_below_min_samples",
            StatsError::ScoreOutOfRange => "score_out_of_range",
            StatsError::InvalidLimit => "invalid_limit",
        }
    }
}

impl std::fmt::Display for StatsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for StatsError {}

impl LeaderStatsRow {
    /// Mirror every 0085 CHECK before any SQL runs, so a contradictory row is
    /// refused with a stable label instead of a database error.
    pub fn validate(&self) -> Result<(), StatsError> {
        if self.leader.trim().is_empty() {
            return Err(StatsError::EmptyLeader);
        }
        if !STAT_WINDOWS.contains(&self.window.as_str()) {
            return Err(StatsError::InvalidWindow);
        }
        if self.quote_asset.trim().is_empty() {
            return Err(StatsError::EmptyQuoteAsset);
        }
        if self.method_version.trim().is_empty() {
            return Err(StatsError::EmptyMethodVersion);
        }
        if self.min_samples == 0 {
            return Err(StatsError::ZeroMinSamples);
        }
        if self.win_count as u64 + self.loss_count as u64 > self.sample_size as u64 {
            return Err(StatsError::WinLossExceedsSample);
        }
        if self.gross_profit_micros < 0 || self.gross_loss_micros < 0 {
            return Err(StatsError::NegativeGross);
        }
        // eligible <=> score present. "Not scored" must never read as zero.
        if self.eligible != self.score_bps.is_some() {
            return Err(StatsError::EligibilityScoreMismatch);
        }
        if self.eligible && self.sample_size < self.min_samples {
            return Err(StatsError::EligibleBelowMinSamples);
        }
        if self.score_bps.is_some_and(|s| s > 10_000) {
            return Err(StatsError::ScoreOutOfRange);
        }
        Ok(())
    }
}

pub struct LeaderStatsRepo {
    db: Arc<Database>,
}

fn invalid(e: StatsError) -> TimedDbError {
    TimedDbError::Error(sqlx::Error::Protocol(e.to_string()))
}

impl LeaderStatsRepo {
    pub fn new(db: Arc<Database>) -> Self {
        LeaderStatsRepo { db }
    }

    /// Write a batch of recomputed scorecards. A row whose `computed_at` is
    /// older than the stored one is skipped by the guard (a replica holding
    /// an older computation cannot roll the leaderboard back). Returns how
    /// many rows the database actually accepted.
    pub async fn upsert_batch(&self, rows: &[LeaderStatsRow]) -> RepoResult<usize> {
        for r in rows {
            r.validate().map_err(invalid)?;
        }
        if rows.is_empty() {
            return Ok(0);
        }
        let mut tx = self
            .db
            .timed("leader_stats_begin", self.db.pool().begin())
            .await?;
        let mut written = 0usize;
        for r in rows {
            let median = r
                .median_hold_secs
                .map(|h| i64::try_from(h).map_err(|_| invalid(StatsError::ScoreOutOfRange)))
                .transpose()?;
            let fut = sqlx::query(
                r#"INSERT INTO public.leader_stats
                       (leader, stat_window, quote_asset, sample_size, min_samples,
                        win_count, loss_count, wash_excluded,
                        realized_pnl_micros, gross_profit_micros, gross_loss_micros,
                        median_hold_secs, eligible, score_bps, method_version, computed_at)
                   VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
                   ON CONFLICT (leader, stat_window, method_version) DO UPDATE SET
                       quote_asset = EXCLUDED.quote_asset,
                       sample_size = EXCLUDED.sample_size,
                       min_samples = EXCLUDED.min_samples,
                       win_count = EXCLUDED.win_count,
                       loss_count = EXCLUDED.loss_count,
                       wash_excluded = EXCLUDED.wash_excluded,
                       realized_pnl_micros = EXCLUDED.realized_pnl_micros,
                       gross_profit_micros = EXCLUDED.gross_profit_micros,
                       gross_loss_micros = EXCLUDED.gross_loss_micros,
                       median_hold_secs = EXCLUDED.median_hold_secs,
                       eligible = EXCLUDED.eligible,
                       score_bps = EXCLUDED.score_bps,
                       computed_at = EXCLUDED.computed_at
                   WHERE public.leader_stats.computed_at <= EXCLUDED.computed_at"#,
            )
            .bind(&r.leader)
            .bind(&r.window)
            .bind(&r.quote_asset)
            .bind(i64::from(r.sample_size))
            .bind(i64::from(r.min_samples))
            .bind(i64::from(r.win_count))
            .bind(i64::from(r.loss_count))
            .bind(i64::from(r.wash_excluded))
            .bind(r.realized_pnl_micros)
            .bind(r.gross_profit_micros)
            .bind(r.gross_loss_micros)
            .bind(median)
            .bind(r.eligible)
            .bind(r.score_bps.map(i32::from))
            .bind(&r.method_version)
            .bind(r.computed_at)
            .execute(&mut *tx);
            let accepted = self.db.timed("leader_stats_upsert", fut).await?;
            written += usize::try_from(accepted.rows_affected()).unwrap_or(0);
        }
        self.db.timed("leader_stats_commit", tx.commit()).await?;
        Ok(written)
    }

    /// Ranked ELIGIBLE rows for one window + method version. Order: score
    /// descending, sample descending, leader ascending. `limit` must be
    /// inside `1..=MAX_RANK_LIMIT`.
    pub async fn ranked(
        &self,
        window: &str,
        method_version: &str,
        limit: usize,
    ) -> RepoResult<Vec<LeaderStatsRow>> {
        if !STAT_WINDOWS.contains(&window) {
            return Err(invalid(StatsError::InvalidWindow));
        }
        if method_version.trim().is_empty() {
            return Err(invalid(StatsError::EmptyMethodVersion));
        }
        if limit == 0 || limit > MAX_RANK_LIMIT {
            return Err(invalid(StatsError::InvalidLimit));
        }
        let rows = self
            .db
            .timed(
                "leader_stats_ranked",
                sqlx::query(
                    r#"SELECT leader, stat_window, quote_asset, sample_size, min_samples,
                              win_count, loss_count, wash_excluded,
                              realized_pnl_micros, gross_profit_micros, gross_loss_micros,
                              median_hold_secs, eligible, score_bps, method_version, computed_at
                       FROM public.leader_stats
                       WHERE stat_window = $1 AND method_version = $2 AND eligible
                       ORDER BY score_bps DESC, sample_size DESC, leader ASC
                       LIMIT $3"#,
                )
                .bind(window)
                .bind(method_version)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(self.db.pool()),
            )
            .await?;
        rows.iter().map(row_to_stats).collect()
    }

    /// One stored scorecard, if present.
    pub async fn get(
        &self,
        leader: &str,
        window: &str,
        method_version: &str,
    ) -> RepoResult<Option<LeaderStatsRow>> {
        if leader.trim().is_empty() {
            return Err(invalid(StatsError::EmptyLeader));
        }
        if !STAT_WINDOWS.contains(&window) {
            return Err(invalid(StatsError::InvalidWindow));
        }
        let row = self
            .db
            .timed(
                "leader_stats_get",
                sqlx::query(
                    r#"SELECT leader, stat_window, quote_asset, sample_size, min_samples,
                              win_count, loss_count, wash_excluded,
                              realized_pnl_micros, gross_profit_micros, gross_loss_micros,
                              median_hold_secs, eligible, score_bps, method_version, computed_at
                       FROM public.leader_stats
                       WHERE leader = $1 AND stat_window = $2 AND method_version = $3"#,
                )
                .bind(leader)
                .bind(window)
                .bind(method_version)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        match row {
            Some(r) => Ok(Some(row_to_stats(&r)?)),
            None => Ok(None),
        }
    }

    /// Delete scorecards computed before `cutoff`. Retention is a public-data
    /// policy, so it is not tenant scoped. Returns the row count.
    pub async fn prune_before(&self, cutoff: DateTime<Utc>) -> RepoResult<u64> {
        let res = self
            .db
            .timed(
                "leader_stats_prune",
                sqlx::query("DELETE FROM public.leader_stats WHERE computed_at < $1")
                    .bind(cutoff)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

fn row_to_stats(r: &sqlx::postgres::PgRow) -> RepoResult<LeaderStatsRow> {
    // 0085 declares these five as `integer` (INT4). sqlx refuses to decode an
    // INT4 column into i64, so reading them as i64 made EVERY ranked()/get()
    // call fail against a real database — a defect only a live PostgreSQL run
    // could expose. `median_hold_secs` and the micros columns really are
    // BIGINT and stay i64.
    let sample: i32 = r.try_get("sample_size").map_err(TimedDbError::Error)?;
    let min: i32 = r.try_get("min_samples").map_err(TimedDbError::Error)?;
    let wins: i32 = r.try_get("win_count").map_err(TimedDbError::Error)?;
    let losses: i32 = r.try_get("loss_count").map_err(TimedDbError::Error)?;
    let wash: i32 = r.try_get("wash_excluded").map_err(TimedDbError::Error)?;
    let median: Option<i64> = r.try_get("median_hold_secs").map_err(TimedDbError::Error)?;
    let score: Option<i32> = r.try_get("score_bps").map_err(TimedDbError::Error)?;
    let row = LeaderStatsRow {
        leader: r.try_get("leader").map_err(TimedDbError::Error)?,
        window: r.try_get("stat_window").map_err(TimedDbError::Error)?,
        quote_asset: r.try_get("quote_asset").map_err(TimedDbError::Error)?,
        sample_size: u32::try_from(sample)
            .map_err(|_| invalid(StatsError::WinLossExceedsSample))?,
        min_samples: u32::try_from(min).map_err(|_| invalid(StatsError::ZeroMinSamples))?,
        win_count: u32::try_from(wins).map_err(|_| invalid(StatsError::WinLossExceedsSample))?,
        loss_count: u32::try_from(losses).map_err(|_| invalid(StatsError::WinLossExceedsSample))?,
        wash_excluded: u32::try_from(wash)
            .map_err(|_| invalid(StatsError::WinLossExceedsSample))?,
        realized_pnl_micros: r
            .try_get("realized_pnl_micros")
            .map_err(TimedDbError::Error)?,
        gross_profit_micros: r
            .try_get("gross_profit_micros")
            .map_err(TimedDbError::Error)?,
        gross_loss_micros: r
            .try_get("gross_loss_micros")
            .map_err(TimedDbError::Error)?,
        median_hold_secs: median
            .map(|h| u64::try_from(h).map_err(|_| invalid(StatsError::NegativeGross)))
            .transpose()?,
        eligible: r.try_get("eligible").map_err(TimedDbError::Error)?,
        score_bps: score
            .map(|s| u16::try_from(s).map_err(|_| invalid(StatsError::ScoreOutOfRange)))
            .transpose()?,
        method_version: r.try_get("method_version").map_err(TimedDbError::Error)?,
        computed_at: r.try_get("computed_at").map_err(TimedDbError::Error)?,
    };
    // A stored row that violates its own contract is a storage defect, not
    // a leaderboard entry: refuse it instead of ranking a contradictory fact.
    row.validate().map_err(invalid)?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> LeaderStatsRow {
        LeaderStatsRow {
            leader: "leader-1".into(),
            window: "7d".into(),
            quote_asset: "SOL".into(),
            sample_size: 5,
            min_samples: 3,
            win_count: 3,
            loss_count: 1,
            wash_excluded: 2,
            realized_pnl_micros: 12_000,
            gross_profit_micros: 20_000,
            gross_loss_micros: 8_000,
            median_hold_secs: Some(90),
            eligible: true,
            score_bps: Some(7_200),
            method_version: "leader-score-v1".into(),
            computed_at: Utc::now(),
        }
    }

    #[test]
    fn a_consistent_row_validates() {
        assert!(row().validate().is_ok());
    }

    #[test]
    fn identity_fields_are_mandatory_and_window_is_closed() {
        let mut r = row();
        r.leader = " ".into();
        assert_eq!(r.validate(), Err(StatsError::EmptyLeader));
        r = row();
        r.window = "1d".into();
        assert_eq!(r.validate(), Err(StatsError::InvalidWindow));
        r = row();
        r.quote_asset = "".into();
        assert_eq!(r.validate(), Err(StatsError::EmptyQuoteAsset));
        r = row();
        r.method_version = "".into();
        assert_eq!(r.validate(), Err(StatsError::EmptyMethodVersion));
    }

    #[test]
    fn wins_plus_losses_cannot_exceed_the_sample() {
        let mut r = row();
        r.win_count = 4;
        r.loss_count = 2; // 6 > 5
        assert_eq!(r.validate(), Err(StatsError::WinLossExceedsSample));
        // Breakeven trips are allowed to fill the remainder.
        r.win_count = 3;
        r.loss_count = 2;
        assert!(r.validate().is_ok());
    }

    #[test]
    fn eligibility_and_score_must_agree_in_both_directions() {
        let mut r = row();
        r.eligible = false; // still carries a score
        assert_eq!(r.validate(), Err(StatsError::EligibilityScoreMismatch));
        r = row();
        r.score_bps = None; // eligible but unscored
        assert_eq!(r.validate(), Err(StatsError::EligibilityScoreMismatch));
        r = row();
        r.eligible = false;
        r.score_bps = None;
        assert!(r.validate().is_ok(), "ineligible + unscored is consistent");
    }

    #[test]
    fn an_eligible_row_must_meet_its_own_min_samples() {
        let mut r = row();
        r.sample_size = 2;
        r.win_count = 1;
        r.loss_count = 1;
        r.min_samples = 3;
        assert_eq!(r.validate(), Err(StatsError::EligibleBelowMinSamples));
    }

    #[test]
    fn gross_magnitudes_are_non_negative_and_score_is_bounded() {
        let mut r = row();
        r.gross_loss_micros = -1;
        assert_eq!(r.validate(), Err(StatsError::NegativeGross));
        r = row();
        r.score_bps = Some(10_001);
        assert_eq!(r.validate(), Err(StatsError::ScoreOutOfRange));
        r.score_bps = Some(10_000);
        assert!(r.validate().is_ok());
    }

    #[test]
    fn min_samples_must_be_positive() {
        let mut r = row();
        r.min_samples = 0;
        assert_eq!(r.validate(), Err(StatsError::ZeroMinSamples));
    }

    #[test]
    fn window_vocabulary_matches_the_migration() {
        assert_eq!(STAT_WINDOWS, ["7d", "30d", "90d", "all"]);
    }
}

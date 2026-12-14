//! Durable feed-signature retry queue (migration 0087).
//!
//! The gap this closes: the Geyser post-outage backfill was one-shot — a
//! signature that failed to fetch/decode during that single pass was logged
//! and lost. Here a failed signature is parked durably with everything needed
//! to re-emit it (slot, block_time), claimed with exponential backoff, and
//! deleted only after the pipeline accepted it.
//!
//! Claim semantics: claiming INCREMENTS `attempts` and pushes `next_retry_at`
//! forward in the same statement (`FOR UPDATE SKIP LOCKED`), so two replicas
//! never work the same item concurrently and a crash mid-retry leaves the
//! item due again after its backoff. Items at `max_attempts` are never
//! claimed but are NOT deleted: an operator can inspect what never landed.

use std::sync::Arc;

use chrono::Utc;
use sqlx::Row;

use crate::db::{Database, TimedDbError};

type RepoResult<T> = Result<T, TimedDbError>;

/// Largest number of items one claim may return.
pub const MAX_CLAIM_LIMIT: usize = 500;

/// Base backoff delay (seconds).
const BACKOFF_BASE_SECS: u64 = 30;
/// Backoff ceiling (seconds): 15 minutes.
const BACKOFF_CAP_SECS: u64 = 900;

/// Exponential backoff for the NEXT retry after `attempts` claims:
/// `30s * 2^(attempts-1)`, capped at 15 minutes. `attempts = 0` (a fresh
/// enqueue) is immediately due, so the first retry waits the base delay.
pub fn retry_backoff_secs(attempts: u32) -> u64 {
    if attempts == 0 {
        return BACKOFF_BASE_SECS;
    }
    let exp = attempts.saturating_sub(1).min(20);
    BACKOFF_BASE_SECS
        .saturating_mul(1u64 << exp)
        .min(BACKOFF_CAP_SECS)
}

/// One parked signature, ready to re-emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRetryItem {
    pub feed: String,
    /// Tracked wallet address for copy feeds.
    pub scope: String,
    pub signature: String,
    pub slot: u64,
    pub block_time: Option<i64>,
    /// Claims so far (incremented at claim time).
    pub attempts: u32,
    pub last_error: Option<String>,
}

/// Validate identity fields before SQL runs.
fn validate_identity(feed: &str, scope: &str, signature: &str) -> Result<(), TimedDbError> {
    for (name, value) in [("feed", feed), ("scope", scope), ("signature", signature)] {
        if value.trim().is_empty() || value.len() > 128 {
            return Err(TimedDbError::Error(sqlx::Error::Protocol(format!(
                "feed_retry: invalid {name}"
            ))));
        }
    }
    Ok(())
}

pub struct FeedRetryRepo {
    db: Arc<Database>,
}

impl FeedRetryRepo {
    pub fn new(db: Arc<Database>) -> Self {
        FeedRetryRepo { db }
    }

    /// Park a failed signature. Idempotent on `(feed, scope, signature)`:
    /// re-noticing the same failure refreshes `last_error` but never resets
    /// the attempt count or the backoff clock.
    pub async fn enqueue(
        &self,
        feed: &str,
        scope: &str,
        signature: &str,
        slot: u64,
        block_time: Option<i64>,
        error: &str,
    ) -> RepoResult<()> {
        validate_identity(feed, scope, signature)?;
        let slot = i64::try_from(slot)
            .map_err(|_| TimedDbError::Error(sqlx::Error::Protocol("feed_retry: slot".into())))?;
        self.db
            .timed(
                "feed_retry_enqueue",
                sqlx::query(
                    r#"INSERT INTO public.feed_retry_queue
                           (feed, scope, signature, slot, block_time, last_error)
                       VALUES ($1,$2,$3,$4,$5,$6)
                       ON CONFLICT (feed, scope, signature) DO UPDATE SET
                           last_error = EXCLUDED.last_error,
                           updated_at = now()"#,
                )
                .bind(feed)
                .bind(scope)
                .bind(signature)
                .bind(slot)
                .bind(block_time)
                .bind(error)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Claim up to `limit` due items for one feed, atomically incrementing
    /// their attempt count and pushing `next_retry_at` forward by the
    /// backoff. Items already at `max_attempts` are never claimed.
    pub async fn claim_due(
        &self,
        feed: &str,
        limit: usize,
        max_attempts: u32,
    ) -> RepoResult<Vec<FeedRetryItem>> {
        if feed.trim().is_empty() {
            return Err(TimedDbError::Error(sqlx::Error::Protocol(
                "feed_retry: invalid feed".into(),
            )));
        }
        if limit == 0 || limit > MAX_CLAIM_LIMIT {
            return Err(TimedDbError::Error(sqlx::Error::Protocol(
                "feed_retry: invalid limit".into(),
            )));
        }
        let now = Utc::now();
        // One atomic statement: claim due rows (SKIP LOCKED so replicas never
        // collide), increment attempts, and push next_retry_at forward by the
        // backoff for the NEW attempt count: 30s * 2^(attempts_old), capped
        // at 900s — the same curve as `retry_backoff_secs`.
        let rows = self
            .db
            .timed(
                "feed_retry_claim",
                sqlx::query(
                    r#"WITH due AS (
                           SELECT feed, scope, signature
                             FROM public.feed_retry_queue
                            WHERE feed = $1 AND next_retry_at <= $2 AND attempts < $3
                            ORDER BY next_retry_at
                            LIMIT $4
                            FOR UPDATE SKIP LOCKED
                       )
                       UPDATE public.feed_retry_queue q
                          SET attempts = q.attempts + 1,
                              next_retry_at = $2 + make_interval(secs =>
                                  LEAST(900.0, 30.0 * power(2.0, LEAST(q.attempts, 20)::double precision))),
                              updated_at = now()
                         FROM due
                        WHERE q.feed = due.feed AND q.scope = due.scope
                          AND q.signature = due.signature
                       RETURNING q.feed, q.scope, q.signature, q.slot, q.block_time,
                                 q.attempts, q.last_error"#,
                )
                .bind(feed)
                .bind(now)
                .bind(i64::from(max_attempts))
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(self.db.pool()),
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let attempts: i32 = r.try_get("attempts").map_err(TimedDbError::Error)?;
            let slot: i64 = r.try_get("slot").map_err(TimedDbError::Error)?;
            out.push(FeedRetryItem {
                feed: r.try_get("feed").map_err(TimedDbError::Error)?,
                scope: r.try_get("scope").map_err(TimedDbError::Error)?,
                signature: r.try_get("signature").map_err(TimedDbError::Error)?,
                slot: u64::try_from(slot).map_err(|_| {
                    TimedDbError::Error(sqlx::Error::Protocol("feed_retry: negative slot".into()))
                })?,
                block_time: r.try_get("block_time").map_err(TimedDbError::Error)?,
                attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                last_error: r.try_get("last_error").map_err(TimedDbError::Error)?,
            });
        }
        Ok(out)
    }

    /// The pipeline accepted the signature: remove it from the queue.
    pub async fn complete(&self, feed: &str, scope: &str, signature: &str) -> RepoResult<()> {
        validate_identity(feed, scope, signature)?;
        self.db
            .timed(
                "feed_retry_complete",
                sqlx::query(
                    "DELETE FROM public.feed_retry_queue \
                      WHERE feed = $1 AND scope = $2 AND signature = $3",
                )
                .bind(feed)
                .bind(scope)
                .bind(signature)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// How many items are parked for one feed (any attempt count). An
    /// operator gauge: a growing number means retries are not landing.
    pub async fn pending(&self, feed: &str) -> RepoResult<i64> {
        let row = self
            .db
            .timed(
                "feed_retry_pending",
                sqlx::query("SELECT count(*) AS n FROM public.feed_retry_queue WHERE feed = $1")
                    .bind(feed)
                    .fetch_one(self.db.pool()),
            )
            .await?;
        let n: i64 = row.try_get("n").map_err(TimedDbError::Error)?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_exponential_and_capped() {
        assert_eq!(retry_backoff_secs(0), 30);
        assert_eq!(retry_backoff_secs(1), 30);
        assert_eq!(retry_backoff_secs(2), 60);
        assert_eq!(retry_backoff_secs(3), 120);
        assert_eq!(retry_backoff_secs(4), 240);
        assert_eq!(retry_backoff_secs(5), 480);
        assert_eq!(retry_backoff_secs(6), 900, "capped at 15 minutes");
        assert_eq!(retry_backoff_secs(100), 900);
        assert_eq!(retry_backoff_secs(u32::MAX), 900, "no overflow");
    }

    #[test]
    fn backoff_never_decreases() {
        let mut prev = 0;
        for a in 0..30 {
            let b = retry_backoff_secs(a);
            assert!(b >= prev, "attempt {a}");
            prev = b;
        }
    }

    #[test]
    fn identity_validation_refuses_blank_and_overlong() {
        assert!(validate_identity("copy_geyser", "wallet", "sig").is_ok());
        assert!(validate_identity("", "wallet", "sig").is_err());
        assert!(validate_identity("copy_geyser", " ", "sig").is_err());
        assert!(validate_identity("copy_geyser", "wallet", "").is_err());
        assert!(validate_identity("copy_geyser", "wallet", &"x".repeat(129)).is_err());
    }

    #[test]
    fn claim_limit_bounds_are_closed() {
        assert_eq!(MAX_CLAIM_LIMIT, 500);
        // The repo refuses 0 and > MAX; exercised here as the pure contract.
        let valid = |l: usize| l > 0 && l <= MAX_CLAIM_LIMIT;
        assert!(!valid(0));
        assert!(valid(1));
        assert!(valid(500));
        assert!(!valid(501));
    }
}

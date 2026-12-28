//! Fail-closed durable feed-retry parking invariants (#20).
//!
//! The Geyser post-outage backfill must never report a signature as "durably
//! parked" when no retry queue is attached or when the enqueue failed. A
//! silently dropped retry is an unrecoverable missed copy trade; the caller
//! must stop the feed so the signature stays inside the replay window instead
//! of advancing past it. Claiming from the queue must increment `attempts`
//! and push `next_retry_at` forward in the same `FOR UPDATE SKIP LOCKED`
//! statement, and items may be deleted only after the pipeline accepted them.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedRetryViolation {
    QueueMissing,
    EnqueueFailed,
    UnsafeClaimSql,
    PrematureCompletion,
    BackoffOutOfRange,
}

impl fmt::Display for FeedRetryViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::QueueMissing => "durable feed retry queue is not attached",
            Self::EnqueueFailed => "durable feed retry enqueue failed",
            Self::UnsafeClaimSql => {
                "retry claim must use FOR UPDATE SKIP LOCKED and atomically bump attempts/next_retry_at"
            }
            Self::PrematureCompletion => {
                "retry item must not be deleted before the pipeline accepted it"
            }
            Self::BackoffOutOfRange => "retry backoff must stay within [30s, 900s]",
        };
        f.write_str(text)
    }
}

impl std::error::Error for FeedRetryViolation {}

pub const BACKOFF_BASE_SECS: u64 = 30;
pub const BACKOFF_CAP_SECS: u64 = 900;
pub const MAX_CLAIM_LIMIT: usize = 500;
pub const FAIL_CLOSED_METRIC: &str = "bot_copy_backfill_retry_park_failed_total";

/// Classify the result of attempting to park a failed signature. Both a
/// missing queue and a failed write are hard errors: the caller must stop the
/// feed rather than continue as if the retry were durable.
pub fn classify_retry_parking(
    queue_present: bool,
    enqueue_result: Option<Result<(), ()>>,
) -> Result<(), FeedRetryViolation> {
    if !queue_present {
        return Err(FeedRetryViolation::QueueMissing);
    }
    match enqueue_result {
        Some(Ok(())) => Ok(()),
        Some(Err(())) | None => Err(FeedRetryViolation::EnqueueFailed),
    }
}

pub fn verify_claim_sql(sql: &str) -> Result<(), FeedRetryViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    for needle in [
        "FORUPDATESKIPLOCKED",
        "attempts=q.attempts+1",
        "next_retry_at",
        "max_attempts",
    ] {
        let needle_compact: String = needle.chars().filter(|c| !c.is_whitespace()).collect();
        if !compact.contains(&needle_compact) {
            return Err(FeedRetryViolation::UnsafeClaimSql);
        }
    }
    Ok(())
}

pub fn verify_completion_guard(sql: &str) -> Result<(), FeedRetryViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("DELETEFROMfeed_retry") && compact.contains("WHERE") {
        Ok(())
    } else {
        Err(FeedRetryViolation::PrematureCompletion)
    }
}

/// Independent backoff oracle used by tests to guard against silent changes
/// to the exponential schedule in `FeedRetryRepo::retry_backoff_secs`.
pub fn expected_backoff_secs(attempts: u32) -> u64 {
    if attempts == 0 {
        return BACKOFF_BASE_SECS;
    }
    let exp = attempts.saturating_sub(1).min(20);
    BACKOFF_BASE_SECS
        .saturating_mul(1u64 << exp)
        .min(BACKOFF_CAP_SECS)
}

pub fn verify_backoff_samples(samples: &[(u32, u64)]) -> Result<(), FeedRetryViolation> {
    for &(attempts, observed) in samples {
        if !(BACKOFF_BASE_SECS..=BACKOFF_CAP_SECS).contains(&observed)
            || observed != expected_backoff_secs(attempts)
        {
            return Err(FeedRetryViolation::BackoffOutOfRange);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_success_passes() {
        assert_eq!(classify_retry_parking(true, Some(Ok(()))), Ok(()));
    }

    #[test]
    fn missing_queue_fails_closed() {
        assert_eq!(
            classify_retry_parking(false, None),
            Err(FeedRetryViolation::QueueMissing)
        );
    }

    #[test]
    fn failed_enqueue_fails_closed() {
        assert_eq!(
            classify_retry_parking(true, Some(Err(()))),
            Err(FeedRetryViolation::EnqueueFailed)
        );
        assert_eq!(
            classify_retry_parking(true, None),
            Err(FeedRetryViolation::EnqueueFailed)
        );
    }

    #[test]
    fn atomic_claim_sql_passes() {
        let sql = "WITH due AS (SELECT * FROM feed_retry WHERE next_retry_at <= now() AND attempts < max_attempts ORDER BY next_retry_at FOR UPDATE SKIP LOCKED LIMIT $1) UPDATE feed_retry SET attempts = q.attempts + 1, next_retry_at = now() + ($2 * interval '1 second') FROM due q WHERE feed_retry.id = q.id RETURNING *";
        assert_eq!(verify_claim_sql(sql), Ok(()));
    }

    #[test]
    fn claim_sql_without_skip_locked_fails_closed() {
        let sql = "UPDATE feed_retry SET attempts = q.attempts + 1, next_retry_at = now() WHERE next_retry_at <= now()";
        assert_eq!(
            verify_claim_sql(sql),
            Err(FeedRetryViolation::UnsafeClaimSql)
        );
    }

    #[test]
    fn completion_must_be_scoped_delete() {
        assert_eq!(
            verify_completion_guard("DELETE FROM feed_retry WHERE signature = $1"),
            Ok(())
        );
        assert_eq!(
            verify_completion_guard("DELETE FROM feed_retry"),
            Err(FeedRetryViolation::PrematureCompletion)
        );
    }

    #[test]
    fn backoff_is_bounded_and_monotonic() {
        let samples = vec![
            (0, 30),
            (1, 30),
            (2, 60),
            (3, 120),
            (4, 240),
            (5, 480),
            (6, 900),
            (100, 900),
        ];
        assert_eq!(verify_backoff_samples(&samples), Ok(()));
    }

    #[test]
    fn out_of_range_backoff_fails_closed() {
        assert_eq!(
            verify_backoff_samples(&[(0, 0)]),
            Err(FeedRetryViolation::BackoffOutOfRange)
        );
        assert_eq!(
            verify_backoff_samples(&[(9, 901)]),
            Err(FeedRetryViolation::BackoffOutOfRange)
        );
    }
}

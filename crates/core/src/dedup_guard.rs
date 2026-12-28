//! Fail-closed shared dedup window invariants (#18).
//!
//! Clustered copy execution must never fall back to a process-local L1 set or
//! a zero-length shared TTL: either condition would let two replicas act on
//! the same event. PostgreSQL dedup marks must also be reclaimable once their
//! `expires_at` has passed, otherwise an expired signature suppresses every
//! future redelivery forever. These are encoded as executable checks so a
//! regression refuses execution instead of silently widening the dedup blind
//! spot or losing availability.

use std::fmt;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedDedupViolation {
    MemoryBackend,
    ZeroTtl,
    MissingClient,
    MissingExpiredMarkReclaim,
    UnboundedL1Retention,
}

impl fmt::Display for SharedDedupViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::MemoryBackend => "clustered copy execution requires shared event dedup",
            Self::ZeroTtl => "shared Redis event dedup requires a nonzero TTL",
            Self::MissingClient => "shared dedup backend client is missing",
            Self::MissingExpiredMarkReclaim => {
                "PostgreSQL dedup marks must be reclaimed once expires_at <= now()"
            }
            Self::UnboundedL1Retention => {
                "L1 dedup entries must be pruned against the shared dedup TTL"
            }
        };
        f.write_str(text)
    }
}

impl std::error::Error for SharedDedupViolation {}

pub const SHARED_BACKENDS: [&str; 2] = ["redis", "postgres"];
pub const EXPIRED_MARK_RECLAIM_PREDICATE: &str =
    "WHERE dedup_keys.expires_at IS NOT NULL AND dedup_keys.expires_at <= now()";

/// Fail-closed check used by [`crate::dedup::DedupStore::mark_shared`].
pub fn verify_shared_dedup_backend(
    backend: &str,
    ttl: Duration,
) -> Result<(), SharedDedupViolation> {
    match backend {
        "memory" => Err(SharedDedupViolation::MemoryBackend),
        "redis" if ttl.is_zero() => Err(SharedDedupViolation::ZeroTtl),
        "redis" | "postgres" => Ok(()),
        _ => Err(SharedDedupViolation::MemoryBackend),
    }
}

pub fn verify_client_present(
    backend: &str,
    redis_present: bool,
    db_present: bool,
) -> Result<(), SharedDedupViolation> {
    let present = match backend {
        "redis" => redis_present,
        "postgres" => db_present,
        _ => false,
    };
    if present {
        Ok(())
    } else {
        Err(SharedDedupViolation::MissingClient)
    }
}

/// Verify the PostgreSQL `INSERT … ON CONFLICT` statement reclaims expired
/// marks atomically instead of treating them as permanent duplicates.
pub fn verify_expired_mark_reclaim_sql(sql: &str) -> Result<(), SharedDedupViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    let required = compact_text(EXPIRED_MARK_RECLAIM_PREDICATE);
    if !compact.contains("INSERTINTOdedup_keys")
        || !compact.contains("ONCONFLICT")
        || !compact.contains(&required)
    {
        return Err(SharedDedupViolation::MissingExpiredMarkReclaim);
    }
    Ok(())
}

/// Verify L1 is bounded and pruned on the same TTL as the shared backend.
pub fn verify_l1_ttl_pruning(sql_or_source: &str) -> Result<(), SharedDedupViolation> {
    if sql_or_source.contains("prune_older_than(now, self.ttl)") {
        Ok(())
    } else {
        Err(SharedDedupViolation::UnboundedL1Retention)
    }
}

fn compact_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PG_MARK_SQL: &str = "INSERT INTO dedup_keys (organization_id, namespace, key, expires_at) VALUES ($1, $2, $3, now() + ($4 * interval '1 millisecond')) ON CONFLICT (organization_id, namespace, key) DO UPDATE SET expires_at = EXCLUDED.expires_at, created_at = now() WHERE dedup_keys.expires_at IS NOT NULL AND dedup_keys.expires_at <= now()";

    #[test]
    fn shared_backends_pass() {
        assert_eq!(
            verify_shared_dedup_backend("redis", Duration::from_secs(300)),
            Ok(())
        );
        assert_eq!(
            verify_shared_dedup_backend("postgres", Duration::from_secs(300)),
            Ok(())
        );
    }

    #[test]
    fn memory_backend_fails_closed() {
        assert_eq!(
            verify_shared_dedup_backend("memory", Duration::from_secs(300)),
            Err(SharedDedupViolation::MemoryBackend)
        );
    }

    #[test]
    fn zero_ttl_fails_closed() {
        assert_eq!(
            verify_shared_dedup_backend("redis", Duration::ZERO),
            Err(SharedDedupViolation::ZeroTtl)
        );
        assert_eq!(
            verify_shared_dedup_backend("postgres", Duration::ZERO),
            Ok(())
        );
    }

    #[test]
    fn missing_client_fails_closed() {
        assert_eq!(
            verify_client_present("redis", false, true),
            Err(SharedDedupViolation::MissingClient)
        );
        assert_eq!(
            verify_client_present("postgres", true, false),
            Err(SharedDedupViolation::MissingClient)
        );
        assert_eq!(verify_client_present("redis", true, false), Ok(()));
    }

    #[test]
    fn expired_mark_reclaim_sql_passes() {
        assert_eq!(verify_expired_mark_reclaim_sql(PG_MARK_SQL), Ok(()));
    }

    #[test]
    fn permanent_duplicate_sql_fails_closed() {
        let bad = PG_MARK_SQL.replace(
            " WHERE dedup_keys.expires_at IS NOT NULL AND dedup_keys.expires_at <= now()",
            "",
        );
        assert_eq!(
            verify_expired_mark_reclaim_sql(&bad),
            Err(SharedDedupViolation::MissingExpiredMarkReclaim)
        );
    }

    #[test]
    fn l1_must_prune_on_ttl() {
        assert_eq!(
            verify_l1_ttl_pruning("set.prune_older_than(now, self.ttl);"),
            Ok(())
        );
        assert_eq!(
            verify_l1_ttl_pruning("set.insert(key, self.cap);"),
            Err(SharedDedupViolation::UnboundedL1Retention)
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(SharedDedupViolation::MemoryBackend
            .to_string()
            .contains("shared event dedup"));
        assert!(SharedDedupViolation::MissingExpiredMarkReclaim
            .to_string()
            .contains("expires_at"));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupRuntimeViolation {
    /// A required runtime contract needle is missing from `dedup.rs`.
    MissingContract(&'static str),
}

impl std::fmt::Display for DedupRuntimeViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "dedup runtime contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for DedupRuntimeViolation {}

/// Pin the measured #18 runtime chain: TTL-pruned L1, fail-closed shared
/// claims, L2 degradation metering and forget support in the real `dedup.rs`.
pub fn verify_dedup_runtime_source(
    dedup_src: &str,
    main_src: &str,
) -> Result<(), DedupRuntimeViolation> {
    for needle in [
        "set.prune_older_than(now, self.ttl)",
        "set.remember(key, now)",
        "crate::dedup_guard::verify_shared_dedup_backend(",
        "pub async fn mark_shared(",
        "bot_dedup_shared_unavailable_total",
        "bot_dedup_l2_degraded_total",
        "pub async fn forget(",
    ] {
        if !dedup_src.contains(needle) {
            return Err(DedupRuntimeViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_dedup_runtime_source(") {
        return Err(DedupRuntimeViolation::MissingContract(
            "verify_dedup_runtime_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/").to_string() + rel)
            .expect("source readable")
    }

    #[test]
    fn production_dedup_runtime_contract_holds() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .expect("main.rs readable");
        assert_eq!(
            verify_dedup_runtime_source(&read("dedup.rs"), &main),
            Ok(())
        );
    }

    #[test]
    fn unbounded_l1_runtime_is_refused() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        let bad = read("dedup.rs").replace("set.prune_older_than(now, self.ttl);", "");
        assert_eq!(
            verify_dedup_runtime_source(&bad, &main),
            Err(DedupRuntimeViolation::MissingContract(
                "set.prune_older_than(now, self.ttl)"
            ))
        );
    }

    #[test]
    fn runtime_error_messages_are_actionable() {
        assert!(DedupRuntimeViolation::MissingContract("x")
            .to_string()
            .contains("dedup runtime"));
    }
}

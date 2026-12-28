//! Automatic authoritative freshness observation (#25).
//!
//! [`super::runtime_freshness::verify_runtime_freshness`] is the pure gate;
//! this module defines the object-safe provider contract that fetches the
//! authoritative runtime and signer state before a tenant broadcast, so the
//! gate is fed a real, fresh observation rather than a caller-supplied stub.
//!
//! Fail-closed rule: if the authoritative runtime is absent, not active,
//! lease-expired or its bound signer binding is missing/revoked, the provider
//! returns an error and the caller denies execution. No cached authority from
//! process startup is substituted.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use super::runtime_freshness::RuntimeFreshnessSnapshot;

/// Default maximum age of an authoritative authority observation (15 s).
pub const DEFAULT_MAX_FRESHNESS_AGE_MS: i64 = 15_000;

/// Why an authoritative observation could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreshnessFetchError {
    /// No live runtime row for this organization.
    RuntimeUnavailable,
    /// Live runtime has an expired hard lease or stale heartbeat.
    RuntimeLeaseExpired,
    /// The bound signer binding is missing, substituted or revoked.
    SignerBindingUnavailable,
    /// Database returned a malformed/non-monotonic clock or identity.
    InvalidObservation,
}

impl fmt::Display for FreshnessFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::RuntimeUnavailable => "no active authoritative runtime for tenant",
            Self::RuntimeLeaseExpired => "authoritative runtime lease expired",
            Self::SignerBindingUnavailable => "bound signer is missing or revoked",
            Self::InvalidObservation => "authoritative observation is malformed",
        };
        f.write_str(text)
    }
}

impl std::error::Error for FreshnessFetchError {}

/// Object-safe provider of fresh authority state. Implementations MUST query
/// the authoritative store, never a process-local cache.
pub trait RuntimeFreshnessProvider: Send + Sync {
    fn observe(
        &self,
        organization_id: &str,
        signer_key_ref: &str,
    ) -> Pin<
        Box<dyn Future<Output = Result<RuntimeFreshnessSnapshot, FreshnessFetchError>> + Send + '_>,
    >;
}

/// Single-statement SQL contract used by `PgRuntimeFreshnessProvider`.
pub const AUTHORITY_OBSERVATION_SQL: &str = "\
SELECT r.id::text AS runtime_id, r.generation, r.status, r.heartbeat_at,
       r.lease_expires_at, b.reference AS signer_key_ref, b.active AS signer_active,
       extract(epoch from now()) * 1000 AS observed_at_ms
  FROM tenant_runtimes r
  LEFT JOIN tenant_bindings b
         ON b.organization_id = r.organization_id
        AND b.kind = 'signer'
        AND b.reference = $2
 WHERE r.organization_id = $1::uuid
   AND r.status IN ('provisioning', 'active')";

/// Verify the SQL cannot return an unscoped, unfenced or cached observation.
pub fn verify_authority_observation_sql(sql: &str) -> Result<(), FreshnessFetchError> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    for needle in [
        "FROMtenant_runtimesr",
        "r.organization_id=$1::uuid",
        "r.statusIN('provisioning','active')",
        "b.kind='signer'",
        "b.reference=$2",
        "r.lease_expires_at",
        "extract(epochfromnow())*1000",
    ] {
        let compact_needle: String = needle.chars().filter(|c| !c.is_whitespace()).collect();
        if !compact.contains(&compact_needle) {
            return Err(FreshnessFetchError::InvalidObservation);
        }
    }
    Ok(())
}

/// Pure classification of a fetched runtime/signer row before it reaches the
/// freshness gate. Mirrors the SQL predicates in Rust as defense in depth.
pub fn classify_authority_row(
    runtime_status: &str,
    lease_expires_at_ms: Option<i64>,
    now_ms: i64,
    observed_signer_key_ref: Option<&str>,
    signer_active: Option<bool>,
    expected_signer_key_ref: &str,
) -> Result<(), FreshnessFetchError> {
    if now_ms <= 0 {
        return Err(FreshnessFetchError::InvalidObservation);
    }
    if runtime_status != "provisioning" && runtime_status != "active" {
        return Err(FreshnessFetchError::RuntimeUnavailable);
    }
    if lease_expires_at_ms.is_some_and(|expires| expires <= now_ms) {
        return Err(FreshnessFetchError::RuntimeLeaseExpired);
    }
    if observed_signer_key_ref != Some(expected_signer_key_ref) || signer_active != Some(true) {
        return Err(FreshnessFetchError::SignerBindingUnavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_observation_sql_passes() {
        assert_eq!(
            verify_authority_observation_sql(AUTHORITY_OBSERVATION_SQL),
            Ok(())
        );
    }

    #[test]
    fn unscoped_observation_sql_fails_closed() {
        let bad = AUTHORITY_OBSERVATION_SQL.replace("r.organization_id = $1::uuid", "1 = 1");
        assert_eq!(
            verify_authority_observation_sql(&bad),
            Err(FreshnessFetchError::InvalidObservation)
        );
    }

    #[test]
    fn cached_clock_observation_sql_fails_closed() {
        let bad = AUTHORITY_OBSERVATION_SQL.replace("extract(epoch from now()) * 1000", "$3");
        assert_eq!(
            verify_authority_observation_sql(&bad),
            Err(FreshnessFetchError::InvalidObservation)
        );
    }

    #[test]
    fn active_lease_and_signer_pass() {
        assert_eq!(
            classify_authority_row(
                "active",
                Some(20_000),
                10_000,
                Some("key-1"),
                Some(true),
                "key-1"
            ),
            Ok(())
        );
        assert_eq!(
            classify_authority_row(
                "provisioning",
                None,
                10_000,
                Some("key-1"),
                Some(true),
                "key-1"
            ),
            Ok(())
        );
    }

    #[test]
    fn stopped_runtime_fails_closed() {
        assert_eq!(
            classify_authority_row("stopped", None, 10_000, Some("key-1"), Some(true), "key-1"),
            Err(FreshnessFetchError::RuntimeUnavailable)
        );
    }

    #[test]
    fn expired_lease_fails_closed() {
        assert_eq!(
            classify_authority_row(
                "active",
                Some(10_000),
                10_000,
                Some("key-1"),
                Some(true),
                "key-1"
            ),
            Err(FreshnessFetchError::RuntimeLeaseExpired)
        );
    }

    #[test]
    fn revoked_or_substituted_signer_fails_closed() {
        assert_eq!(
            classify_authority_row("active", None, 10_000, Some("key-1"), Some(false), "key-1"),
            Err(FreshnessFetchError::SignerBindingUnavailable)
        );
        assert_eq!(
            classify_authority_row("active", None, 10_000, Some("key-2"), Some(true), "key-1"),
            Err(FreshnessFetchError::SignerBindingUnavailable)
        );
        assert_eq!(
            classify_authority_row("active", None, 10_000, None, None, "key-1"),
            Err(FreshnessFetchError::SignerBindingUnavailable)
        );
    }

    #[test]
    fn invalid_clock_fails_closed() {
        assert_eq!(
            classify_authority_row("active", None, 0, Some("key-1"), Some(true), "key-1"),
            Err(FreshnessFetchError::InvalidObservation)
        );
    }
}

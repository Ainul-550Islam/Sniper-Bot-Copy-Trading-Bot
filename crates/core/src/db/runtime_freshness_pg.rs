//! PostgreSQL implementation of the automatic authority observation (#25).
//!
//! Queries `tenant_runtimes` + `tenant_bindings` in ONE statement so the
//! runtime generation, lease state, signer binding and database clock all
//! come from the same snapshot. Fails closed on missing/expired/stopped
//! runtime, revoked/substituted signer, or any decode error.

use std::future::Future;
use std::pin::Pin;

use sqlx::{PgPool, Row};

use crate::execution::runtime_freshness::RuntimeFreshnessSnapshot;
use crate::execution::runtime_freshness_provider::{
    classify_authority_row, verify_authority_observation_sql, FreshnessFetchError,
    RuntimeFreshnessProvider, AUTHORITY_OBSERVATION_SQL,
};

pub struct PgRuntimeFreshnessProvider {
    pool: PgPool,
}

impl PgRuntimeFreshnessProvider {
    pub fn new(pool: PgPool) -> Self {
        assert!(
            verify_authority_observation_sql(AUTHORITY_OBSERVATION_SQL).is_ok(),
            "authority observation SQL violates the tenant/lease/clock invariants"
        );
        Self { pool }
    }
}

impl RuntimeFreshnessProvider for PgRuntimeFreshnessProvider {
    fn observe(
        &self,
        organization_id: &str,
        signer_key_ref: &str,
    ) -> Pin<
        Box<dyn Future<Output = Result<RuntimeFreshnessSnapshot, FreshnessFetchError>> + Send + '_>,
    > {
        Box::pin(async move {
            if organization_id.trim().is_empty() || signer_key_ref.trim().is_empty() {
                return Err(FreshnessFetchError::InvalidObservation);
            }
            let row = sqlx::query(AUTHORITY_OBSERVATION_SQL)
                .bind(organization_id)
                .bind(signer_key_ref)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| FreshnessFetchError::RuntimeUnavailable)?
                .ok_or(FreshnessFetchError::RuntimeUnavailable)?;

            let runtime_id: String = row
                .try_get("runtime_id")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let generation: i64 = row
                .try_get("generation")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let status: String = row
                .try_get("status")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let observed_at_ms: f64 = row
                .try_get("observed_at_ms")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let lease_expires_at: Option<chrono::DateTime<chrono::Utc>> = row
                .try_get("lease_expires_at")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let observed_signer: Option<String> = row
                .try_get("signer_key_ref")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;
            let signer_active: Option<bool> = row
                .try_get("signer_active")
                .map_err(|_| FreshnessFetchError::InvalidObservation)?;

            if !observed_at_ms.is_finite() || observed_at_ms <= 0.0 {
                return Err(FreshnessFetchError::InvalidObservation);
            }
            let now_ms = observed_at_ms.trunc() as i64;
            let lease_expires_at_ms = lease_expires_at.map(|ts| ts.timestamp_millis());
            classify_authority_row(
                status.as_str(),
                lease_expires_at_ms,
                now_ms,
                observed_signer.as_deref(),
                signer_active,
                signer_key_ref,
            )?;
            let generation =
                u64::try_from(generation).map_err(|_| FreshnessFetchError::InvalidObservation)?;
            if generation == 0 || runtime_id.trim().is_empty() {
                return Err(FreshnessFetchError::InvalidObservation);
            }
            Ok(RuntimeFreshnessSnapshot {
                organization_id: organization_id.to_string(),
                runtime_id,
                generation,
                signer_key_ref: signer_key_ref.to_string(),
                signer_active: true,
                observed_at_ms: now_ms,
            })
        })
    }
}

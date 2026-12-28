//! Freshness and revocation checks for tenant runtime binding
//! (`docs/KNOWN-LIMITATIONS.md` #25).
//!
//! `TenantExecutionContext::verify_against` only compares the organization,
//! runtime id and generation captured when the context was issued. A runtime
//! rotation, signer revocation, or an observation that is too old to prove
//! current authority was NOT part of that check.
//!
//! This `std`-only policy adds a second, explicit gate for callers that have
//! freshly observed authority state:
//!
//! * the observed `(organization, runtime, generation)` must equal the
//!   context's captured binding;
//! * the observed signer key reference must equal the context's bound signer;
//! * NEITHER the observed nor the captured signer may be revoked;
//! * the observation must be well-formed and no older than `max_age_ms`;
//! * any malformed clock or bound fails CLOSED.
//!
//! It does not itself fetch the registry: the caller supplies the observed
//! snapshot, and the gate refuses to act on a stale or revoked one.

/// Identity and signer state captured in the execution context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBinding {
    pub organization_id: String,
    pub runtime_id: String,
    pub generation: u64,
    pub signer_key_ref: String,
    pub signer_active: bool,
}

/// Freshly observed authoritative runtime/signer state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeFreshnessSnapshot {
    pub organization_id: String,
    pub runtime_id: String,
    pub generation: u64,
    pub signer_key_ref: String,
    pub signer_active: bool,
    /// Unix ms when the authority state was observed.
    pub observed_at_ms: i64,
}

/// Why a broadcast/execution attempt was denied by the freshness gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreshnessDeny {
    /// Observation timestamp, now, or max age is malformed.
    InvalidClock,
    /// Runtime rotated or tenant/generation differs from the captured context.
    AuthorityMismatch,
    /// The authority names a different signer key than the context.
    SignerMismatch,
    /// Either the observed or the captured signer is revoked.
    SignerRevoked,
    /// The authority observation is too old to justify broadcasting.
    StaleObservation,
    /// No authoritative runtime/signer observation could be fetched.
    ObservationUnavailable,
}

impl FreshnessDeny {
    pub fn as_str(self) -> &'static str {
        match self {
            FreshnessDeny::InvalidClock => "invalid_clock",
            FreshnessDeny::AuthorityMismatch => "authority_mismatch",
            FreshnessDeny::SignerMismatch => "signer_mismatch",
            FreshnessDeny::SignerRevoked => "signer_revoked",
            FreshnessDeny::StaleObservation => "stale_observation",
            FreshnessDeny::ObservationUnavailable => "observation_unavailable",
        }
    }
}

/// Verify a captured context against a fresh authority observation.
pub fn verify_runtime_freshness(
    binding: &ContextBinding,
    observed: &RuntimeFreshnessSnapshot,
    now_ms: i64,
    max_age_ms: i64,
) -> Result<(), FreshnessDeny> {
    if max_age_ms <= 0
        || observed.observed_at_ms <= 0
        || now_ms <= 0
        || now_ms < observed.observed_at_ms
        || binding.generation == 0
        || observed.generation == 0
    {
        return Err(FreshnessDeny::InvalidClock);
    }
    if binding.organization_id.trim().is_empty()
        || binding.runtime_id.trim().is_empty()
        || binding.signer_key_ref.trim().is_empty()
    {
        return Err(FreshnessDeny::AuthorityMismatch);
    }
    if binding.organization_id != observed.organization_id
        || binding.runtime_id != observed.runtime_id
        || binding.generation != observed.generation
    {
        return Err(FreshnessDeny::AuthorityMismatch);
    }
    if binding.signer_key_ref != observed.signer_key_ref {
        return Err(FreshnessDeny::SignerMismatch);
    }
    if !binding.signer_active || !observed.signer_active {
        return Err(FreshnessDeny::SignerRevoked);
    }
    if now_ms.saturating_sub(observed.observed_at_ms) > max_age_ms {
        return Err(FreshnessDeny::StaleObservation);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000_000;
    const MAX_AGE: i64 = 5_000;

    fn binding() -> ContextBinding {
        ContextBinding {
            organization_id: "org-1".into(),
            runtime_id: "runtime-1".into(),
            generation: 7,
            signer_key_ref: "vault:key-a".into(),
            signer_active: true,
        }
    }

    fn snapshot() -> RuntimeFreshnessSnapshot {
        RuntimeFreshnessSnapshot {
            organization_id: "org-1".into(),
            runtime_id: "runtime-1".into(),
            generation: 7,
            signer_key_ref: "vault:key-a".into(),
            signer_active: true,
            observed_at_ms: NOW - 100,
        }
    }

    #[test]
    fn fresh_matching_snapshot_is_accepted() {
        assert_eq!(
            verify_runtime_freshness(&binding(), &snapshot(), NOW, MAX_AGE),
            Ok(())
        );
        assert_eq!(
            verify_runtime_freshness(&binding(), &snapshot(), NOW, MAX_AGE + 100),
            Ok(())
        );
    }

    #[test]
    fn runtime_rotation_is_denied() {
        let mut observed = snapshot();
        observed.generation = 8;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::AuthorityMismatch)
        );
    }

    #[test]
    fn different_tenant_or_runtime_id_is_denied() {
        let mut observed = snapshot();
        observed.organization_id = "org-2".into();
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::AuthorityMismatch)
        );
        let mut observed = snapshot();
        observed.runtime_id = "runtime-2".into();
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::AuthorityMismatch)
        );
    }

    #[test]
    fn observed_signer_revocation_is_denied() {
        let mut observed = snapshot();
        observed.signer_active = false;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::SignerRevoked)
        );
    }

    #[test]
    fn captured_signer_revocation_is_denied() {
        let mut bound = binding();
        bound.signer_active = false;
        assert_eq!(
            verify_runtime_freshness(&bound, &snapshot(), NOW, MAX_AGE),
            Err(FreshnessDeny::SignerRevoked)
        );
    }

    #[test]
    fn signer_key_substitution_is_denied() {
        let mut observed = snapshot();
        observed.signer_key_ref = "vault:key-b".into();
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::SignerMismatch)
        );
    }

    #[test]
    fn stale_observation_is_denied() {
        let mut observed = snapshot();
        observed.observed_at_ms = NOW - MAX_AGE - 1;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::StaleObservation)
        );
    }

    #[test]
    fn boundary_age_is_accepted() {
        let mut observed = snapshot();
        observed.observed_at_ms = NOW - MAX_AGE;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Ok(())
        );
    }

    #[test]
    fn invalid_clocks_and_bounds_fail_closed() {
        assert_eq!(
            verify_runtime_freshness(&binding(), &snapshot(), NOW, 0),
            Err(FreshnessDeny::InvalidClock)
        );
        assert_eq!(
            verify_runtime_freshness(&binding(), &snapshot(), NOW - 101, MAX_AGE),
            Err(FreshnessDeny::InvalidClock)
        );
        let mut observed = snapshot();
        observed.observed_at_ms = 0;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::InvalidClock)
        );
        let mut observed = snapshot();
        observed.generation = 0;
        assert_eq!(
            verify_runtime_freshness(&binding(), &observed, NOW, MAX_AGE),
            Err(FreshnessDeny::InvalidClock)
        );
    }

    #[test]
    fn malformed_captured_binding_is_denied() {
        let mut bound = binding();
        bound.signer_key_ref = " ".into();
        assert_eq!(
            verify_runtime_freshness(&bound, &snapshot(), NOW, MAX_AGE),
            Err(FreshnessDeny::AuthorityMismatch)
        );
    }

    #[test]
    fn deny_labels_are_stable() {
        assert_eq!(FreshnessDeny::InvalidClock.as_str(), "invalid_clock");
        assert_eq!(
            FreshnessDeny::AuthorityMismatch.as_str(),
            "authority_mismatch"
        );
        assert_eq!(FreshnessDeny::SignerMismatch.as_str(), "signer_mismatch");
        assert_eq!(FreshnessDeny::SignerRevoked.as_str(), "signer_revoked");
        assert_eq!(
            FreshnessDeny::StaleObservation.as_str(),
            "stale_observation"
        );
    }
}

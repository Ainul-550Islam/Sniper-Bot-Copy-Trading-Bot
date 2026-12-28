//! End-to-end tenant ownership/dedup scope guard (#21).
//!
//! Tenant namespacing of the copy dedup key is not enough if execution claims
//! or recovery statements fall back to a bare `execution_id`. This guard pins
//! three invariants across the dedup/ownership/recovery chain:
//!
//! 1. Every execution claim uses the composite `(organization_id, execution_id)`
//!    arbiter, checks `organization_id = $1`, bumps `claim_epoch` on takeover,
//!    and decides lease expiry with PostgreSQL `now()`.
//! 2. Both `claim_for` (L1) and `claim_shared_for` (Redis/PostgreSQL) receive
//!    the tenant-namespaced key; an invalid namespace fails closed.
//! 3. A bearer bound to tenant A can never request tenant B's scope.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossTenantScopeViolation {
    BareExecutionArbiter,
    MissingTenantPredicate,
    CallerClockLease,
    UnnamespacedClaim,
    ConflictingTenantScope,
}

impl fmt::Display for CrossTenantScopeViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::BareExecutionArbiter => {
                "execution claims must arbitrate on (organization_id, execution_id)"
            }
            Self::MissingTenantPredicate => "claim statement must carry organization_id = $1",
            Self::CallerClockLease => "lease expiry must be decided by database now()",
            Self::UnnamespacedClaim => {
                "both L1 and shared dedup claims must receive the tenant-namespaced key"
            }
            Self::ConflictingTenantScope => "requested tenant conflicts with the bound tenant",
        };
        f.write_str(text)
    }
}

impl std::error::Error for CrossTenantScopeViolation {}

pub const CLAIM_ARBITER: &str = "(organization_id, execution_id)";
pub const TENANT_CLAIM_PREDICATE: &str = "WHERE organization_id = $1 AND execution_id = $2";
pub const MIN_TENANT_CLAIM_STATEMENTS: usize = 5;

/// Verify a claim statement cannot cross tenants or use a caller clock.
pub fn verify_claim_sql(sql: &str) -> Result<(), CrossTenantScopeViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    for needle in [
        "ONCONFLICT(organization_id,execution_id)",
        "WHEREorganization_id=$1ANDEXECUTION_ID=$2",
        "claim_epoch=execution_claims.claim_epoch+1",
        "lease_until<=now()",
    ] {
        let c: String = needle.chars().filter(|ch| !ch.is_whitespace()).collect();
        let c = c.to_ascii_lowercase();
        if !compact.to_ascii_lowercase().contains(&c) {
            if c.contains("lease_until<=now()") {
                return Err(CrossTenantScopeViolation::CallerClockLease);
            }
            if c.contains("whereorganization_id") {
                return Err(CrossTenantScopeViolation::MissingTenantPredicate);
            }
            return Err(CrossTenantScopeViolation::BareExecutionArbiter);
        }
    }
    Ok(())
}

/// Verify the claims repository source keeps the composite arbiter and scopes
/// every single-claim statement by `(organization_id, execution_id)`.
pub fn verify_claims_source_contract(source: &str) -> Result<(), CrossTenantScopeViolation> {
    if !source.contains("ON CONFLICT (organization_id, execution_id)") {
        return Err(CrossTenantScopeViolation::BareExecutionArbiter);
    }
    if !source.contains("lease_until <= now()") || !source.contains("now()") {
        return Err(CrossTenantScopeViolation::CallerClockLease);
    }
    let scoped = source
        .matches("WHERE organization_id = $1 AND execution_id = $2")
        .count();
    if scoped < MIN_TENANT_CLAIM_STATEMENTS {
        return Err(CrossTenantScopeViolation::MissingTenantPredicate);
    }
    Ok(())
}

/// Verify the copy event pipeline passes the tenant-namespaced key to BOTH
/// claim layers and refuses invalid namespaces.
pub fn verify_copy_event_source_contract(source: &str) -> Result<(), CrossTenantScopeViolation> {
    for needle in [
        "claim_for(&self.state, event, tenant_key.as_deref())",
        "claim_shared_for(&self.state, event, tenant_key.as_deref())",
        "RejectReason::DedupUnavailable",
    ] {
        if !source.contains(needle) {
            return Err(CrossTenantScopeViolation::UnnamespacedClaim);
        }
    }
    Ok(())
}

/// Fail-closed tenant scope authorization: a bound principal cannot switch
/// to a conflicting tenant, and a tenant-scoped request needs a bound tenant.
pub fn authorize_tenant_scope(
    bound: Option<&str>,
    requested: Option<&str>,
) -> Result<(), CrossTenantScopeViolation> {
    match (bound, requested) {
        (Some(b), Some(r)) if b == r => Ok(()),
        (Some(_), Some(_)) => Err(CrossTenantScopeViolation::ConflictingTenantScope),
        (Some(_), None) => Ok(()),
        (None, Some(_)) => Err(CrossTenantScopeViolation::ConflictingTenantScope),
        (None, None) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_claims_source_passes() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/db/claims.rs"))
            .expect("claims.rs readable");
        assert_eq!(verify_claims_source_contract(&src), Ok(()));
    }

    #[test]
    fn production_copy_event_source_passes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../module-copy/src/event.rs"
        ))
        .expect("copy event.rs readable");
        assert_eq!(verify_copy_event_source_contract(&src), Ok(()));
    }

    #[test]
    fn bare_execution_arbiter_fails_closed() {
        let bad = "INSERT INTO execution_claims VALUES ($1,$2) ON CONFLICT (execution_id) DO UPDATE SET claim_epoch = execution_claims.claim_epoch + 1 WHERE execution_claims.lease_until <= now()";
        assert_eq!(
            verify_claim_sql(bad),
            Err(CrossTenantScopeViolation::BareExecutionArbiter)
        );
    }

    #[test]
    fn caller_clock_or_cross_tenant_predicate_fails_closed() {
        let bad = "INSERT INTO execution_claims VALUES ($1,$2) ON CONFLICT (organization_id, execution_id) DO UPDATE SET claim_epoch = execution_claims.claim_epoch + 1 WHERE organization_id = $1 AND execution_id = $2 AND lease_until <= $3";
        assert_eq!(
            verify_claim_sql(bad),
            Err(CrossTenantScopeViolation::CallerClockLease)
        );
        let bad2 = "INSERT INTO execution_claims VALUES ($1,$2) ON CONFLICT (organization_id, execution_id) DO UPDATE SET claim_epoch = execution_claims.claim_epoch + 1 WHERE execution_id = $2 AND lease_until <= now()";
        assert_eq!(
            verify_claim_sql(bad2),
            Err(CrossTenantScopeViolation::MissingTenantPredicate)
        );
    }

    #[test]
    fn unnamespaced_shared_claim_fails_closed() {
        let bad =
            "claim_for(&self.state, event, None); claim_shared_for(&self.state, event, None);";
        assert_eq!(
            verify_copy_event_source_contract(bad),
            Err(CrossTenantScopeViolation::UnnamespacedClaim)
        );
    }

    #[test]
    fn conflicting_tenant_scope_fails_closed() {
        assert_eq!(authorize_tenant_scope(Some("org-a"), Some("org-a")), Ok(()));
        assert_eq!(
            authorize_tenant_scope(Some("org-a"), Some("org-b")),
            Err(CrossTenantScopeViolation::ConflictingTenantScope)
        );
        assert_eq!(
            authorize_tenant_scope(None, Some("org-b")),
            Err(CrossTenantScopeViolation::ConflictingTenantScope)
        );
        assert_eq!(authorize_tenant_scope(None, None), Ok(()));
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(CrossTenantScopeViolation::UnnamespacedClaim
            .to_string()
            .contains("tenant-namespaced"));
        assert!(CrossTenantScopeViolation::CallerClockLease
            .to_string()
            .contains("database now()"));
    }
}

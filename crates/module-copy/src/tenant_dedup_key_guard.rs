//! Tenant-namespaced copy dedup key policy
//! (`docs/KNOWN-LIMITATIONS.md` #21).
//!
//! The same external leader trade reaching two tenants is two independent
//! mirror decisions. A tenant-bound `CopyBot` must therefore claim dedup under
//! `tenant:{organization_id}:{base_key}` in BOTH the process-local and shared
//! Redis/PostgreSQL dedup paths. A blank tenant id is never allowed to fall
//! back to the bare operator key, because that would make one tenant suppress
//! another's trade through the shared namespace.
//!
//! This `std`-only module builds and validates that namespace fail-closed.

/// Namespace prefix for tenant-scoped dedup keys.
pub const TENANT_KEY_PREFIX: &str = "tenant:";

/// Why a tenant dedup key was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupKeyViolation {
    /// Organization id is blank or whitespace-only.
    BlankTenantId,
    /// The underlying operator/base dedup key is blank.
    BlankBaseKey,
    /// A key that should be tenant-namespaced is missing the prefix/org/suffix.
    TenantNamespaceMissing,
}

impl DedupKeyViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            DedupKeyViolation::BlankTenantId => "blank_tenant_id",
            DedupKeyViolation::BlankBaseKey => "blank_base_key",
            DedupKeyViolation::TenantNamespaceMissing => "tenant_namespace_missing",
        }
    }
}

/// Build the durable tenant-scoped dedup key from the operator base key.
pub fn build_tenant_dedup_key(
    organization_id: &str,
    base_key: &str,
) -> Result<String, DedupKeyViolation> {
    let org = organization_id.trim();
    let base = base_key.trim();
    if org.is_empty() {
        return Err(DedupKeyViolation::BlankTenantId);
    }
    if base.is_empty() {
        return Err(DedupKeyViolation::BlankBaseKey);
    }
    Ok(format!("{TENANT_KEY_PREFIX}{org}:{base}"))
}

/// Verify that `key` belongs to `organization_id` and carries a non-empty
/// base key, so a tenant can never consume another tenant's claim.
pub fn check_tenant_key(key: &str, organization_id: &str) -> Result<(), DedupKeyViolation> {
    let org = organization_id.trim();
    if org.is_empty() {
        return Err(DedupKeyViolation::BlankTenantId);
    }
    let expected_prefix = format!("{TENANT_KEY_PREFIX}{org}:");
    let Some(suffix) = key.strip_prefix(&expected_prefix) else {
        return Err(DedupKeyViolation::TenantNamespaceMissing);
    };
    if suffix.trim().is_empty() {
        return Err(DedupKeyViolation::BlankBaseKey);
    }
    Ok(())
}

/// True when two distinct tenants mirroring the same base event get isolated
/// keys, each valid only for its own organization.
pub fn keys_isolated_for_tenants(org_a: &str, org_b: &str, base_key: &str) -> bool {
    if org_a.trim() == org_b.trim() {
        return false;
    }
    let (Ok(a), Ok(b)) = (
        build_tenant_dedup_key(org_a, base_key),
        build_tenant_dedup_key(org_b, base_key),
    ) else {
        return false;
    };
    a != b
        && check_tenant_key(&a, org_a).is_ok()
        && check_tenant_key(&b, org_b).is_ok()
        && check_tenant_key(&a, org_b).is_err()
        && check_tenant_key(&b, org_a).is_err()
}

/// Whether clustered non-paper copy execution must use the shared dedup
/// backend (never the process-local L1 fallback).
pub fn requires_shared_dedup(ha_clustered: bool, is_paper: bool) -> bool {
    ha_clustered && !is_paper
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_key_prefixes_the_bare_operator_key() {
        let key = build_tenant_dedup_key("org-a", "copy:sig:leader:mint:buy").unwrap();
        assert_eq!(key, "tenant:org-a:copy:sig:leader:mint:buy");
        assert_eq!(check_tenant_key(&key, "org-a"), Ok(()));
    }

    #[test]
    fn blank_tenant_or_base_key_fails_closed() {
        assert_eq!(
            build_tenant_dedup_key(" ", "copy:sig"),
            Err(DedupKeyViolation::BlankTenantId)
        );
        assert_eq!(
            build_tenant_dedup_key("org-a", " "),
            Err(DedupKeyViolation::BlankBaseKey)
        );
        assert_eq!(
            check_tenant_key("tenant:org-a:copy:sig", ""),
            Err(DedupKeyViolation::BlankTenantId)
        );
        assert_eq!(DedupKeyViolation::BlankTenantId.as_str(), "blank_tenant_id");
        assert_eq!(DedupKeyViolation::BlankBaseKey.as_str(), "blank_base_key");
        assert_eq!(
            DedupKeyViolation::TenantNamespaceMissing.as_str(),
            "tenant_namespace_missing"
        );
    }

    #[test]
    fn two_tenants_never_collide_and_cannot_consume_each_others_key() {
        assert!(keys_isolated_for_tenants(
            "org-a",
            "org-b",
            "copy:sig:leader:mint:buy"
        ));
        assert!(!keys_isolated_for_tenants(
            "org-a",
            "org-a",
            "copy:sig:leader:mint:buy"
        ));
    }

    #[test]
    fn bare_operator_key_is_rejected_for_tenant_scoped_claims() {
        assert_eq!(
            check_tenant_key("copy:sig:leader:mint:buy", "org-a"),
            Err(DedupKeyViolation::TenantNamespaceMissing)
        );
        assert_eq!(
            check_tenant_key("tenant:org-b:copy:sig", "org-a"),
            Err(DedupKeyViolation::TenantNamespaceMissing)
        );
        assert_eq!(
            check_tenant_key("tenant:org-a:", "org-a"),
            Err(DedupKeyViolation::BlankBaseKey)
        );
    }

    #[test]
    fn clustered_non_paper_execution_requires_shared_dedup() {
        assert!(requires_shared_dedup(true, false));
        assert!(!requires_shared_dedup(true, true));
        assert!(!requires_shared_dedup(false, false));
        assert!(!requires_shared_dedup(false, true));
    }
}

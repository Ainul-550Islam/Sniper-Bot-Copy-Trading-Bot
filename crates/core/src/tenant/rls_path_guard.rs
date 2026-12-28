//! Fail-closed tenant binding and pool-route policy for RLS application paths
//! (`docs/KNOWN-LIMITATIONS.md` #17).
//!
//! `bot_app` (FORCE RLS, no bypass) must only run with ONE authenticated
//! tenant installed by `bind_request_tenant` (HTTP) or `scope_tenant_context`
//! (long-lived worker). Rebinding a task to a different organization is a
//! conflict, and an unbound `bot_app` path fails closed. `bot_system` bypasses
//! RLS only inside an audited scope with a non-blank static reason.
//!
//! This `std`-only module is the single decision policy used by
//! `tenant::rls_context`, so the HTTP path, worker path and transaction scope
//! cannot drift in their tenant-isolation rules. It does NOT claim that every
//! application path has been exercised against PostgreSQL under RLS.

/// Which database pool / transaction role a path is using.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolKind {
    /// FORCE RLS, non-bypass, non-login `bot_app` role.
    App,
    /// RLS-bypass `bot_system` role, permitted only with an audit reason.
    System,
}

/// Result of binding an organization to a request / worker task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingDecision {
    /// First tenant bound to this task.
    BindNew,
    /// Same tenant already bound: idempotent.
    AlreadyBound,
    /// Outside a task-local request scope (no-op; `bot_app` stays fail-closed).
    NoopOutsideRequestScope,
    /// A different tenant was already bound to this task.
    Conflict { existing: String, requested: String },
}

/// Decide whether `requested` may be bound given `existing`.
/// `None` for `existing` means "no task-local slot exists", which is the
/// no-op path outside HTTP/worker scopes.
pub fn check_request_binding(
    existing: Option<&str>,
    requested: &str,
    in_request_scope: bool,
) -> BindingDecision {
    if !in_request_scope {
        return BindingDecision::NoopOutsideRequestScope;
    }
    match existing {
        None => BindingDecision::BindNew,
        Some(same) if same == requested => BindingDecision::AlreadyBound,
        Some(other) => BindingDecision::Conflict {
            existing: other.to_string(),
            requested: requested.to_string(),
        },
    }
}

/// Whether a route is authorized to open a scoped transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeDecision {
    /// `bot_app` with a bound tenant and no conflicting target.
    AllowTenantApp,
    /// `bot_system` with a non-blank audit reason.
    AllowSystemAudited,
    /// `bot_app` without a bound tenant — denied before any SQL.
    DenyUnboundApp,
    /// `bot_app` with a bound tenant that differs from the target.
    DenyConflictingTenant,
    /// `bot_system` without a reason — denied before any SQL.
    DenyUnreasonedSystem,
}

impl ScopeDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            ScopeDecision::AllowTenantApp => "allow_tenant_app",
            ScopeDecision::AllowSystemAudited => "allow_system_audited",
            ScopeDecision::DenyUnboundApp => "deny_unbound_app",
            ScopeDecision::DenyConflictingTenant => "deny_conflicting_tenant",
            ScopeDecision::DenyUnreasonedSystem => "deny_unreasoned_system",
        }
    }

    pub fn is_allowed(self) -> bool {
        matches!(
            self,
            ScopeDecision::AllowTenantApp | ScopeDecision::AllowSystemAudited
        )
    }
}

/// Authorize one scoped operation.
///
/// `binding` is the authenticated tenant on the current task (`None` outside
/// a request/worker scope or unbound); `target_tenant` is the organization the
/// operation intends to touch, when known explicitly.
pub fn authorize_scope(
    binding: Option<&str>,
    target_tenant: Option<&str>,
    pool: PoolKind,
    reason: Option<&str>,
) -> ScopeDecision {
    match pool {
        PoolKind::App => {
            let Some(bound) = binding else {
                return ScopeDecision::DenyUnboundApp;
            };
            if target_tenant.is_some_and(|target| target != bound) {
                return ScopeDecision::DenyConflictingTenant;
            }
            ScopeDecision::AllowTenantApp
        }
        PoolKind::System => {
            if reason.is_some_and(|r| !r.trim().is_empty()) {
                ScopeDecision::AllowSystemAudited
            } else {
                ScopeDecision::DenyUnreasonedSystem
            }
        }
    }
}

/// True when a tenant-scoped SQL statement carries an explicit tenant
/// predicate in addition to the FORCE RLS policy (defense in depth).
pub fn verify_sql_tenant_predicate(sql: &str, column: &str) -> bool {
    let needles = [
        format!("{column} = $"),
        format!("{column}::uuid = $"),
        format!("{column} = ANY("),
    ];
    needles.iter().any(|n| sql.contains(n))
}

/// True when a system-scope reason is an auditable non-blank string.
pub fn verify_system_scope_reason(reason: &str) -> bool {
    !reason.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_binding_succeeds_and_same_tenant_is_idempotent() {
        assert_eq!(
            check_request_binding(None, "org-a", true),
            BindingDecision::BindNew
        );
        assert_eq!(
            check_request_binding(Some("org-a"), "org-a", true),
            BindingDecision::AlreadyBound
        );
    }

    #[test]
    fn rebinding_a_task_to_a_different_tenant_is_a_conflict() {
        assert_eq!(
            check_request_binding(Some("org-a"), "org-b", true),
            BindingDecision::Conflict {
                existing: "org-a".into(),
                requested: "org-b".into()
            }
        );
    }

    #[test]
    fn outside_a_request_scope_binding_is_a_noop() {
        assert_eq!(
            check_request_binding(Some("org-a"), "org-b", false),
            BindingDecision::NoopOutsideRequestScope
        );
        assert_eq!(
            authorize_scope(None, None, PoolKind::App, None),
            ScopeDecision::DenyUnboundApp
        );
    }

    #[test]
    fn app_pool_requires_one_consistent_bound_tenant() {
        assert_eq!(
            authorize_scope(Some("org-a"), None, PoolKind::App, None),
            ScopeDecision::AllowTenantApp
        );
        assert_eq!(
            authorize_scope(Some("org-a"), Some("org-a"), PoolKind::App, None),
            ScopeDecision::AllowTenantApp
        );
        assert_eq!(
            authorize_scope(Some("org-a"), Some("org-b"), PoolKind::App, None),
            ScopeDecision::DenyConflictingTenant
        );
        assert!(!ScopeDecision::DenyConflictingTenant.is_allowed());
    }

    #[test]
    fn system_pool_requires_an_audit_reason() {
        assert_eq!(
            authorize_scope(None, None, PoolKind::System, Some("migration")),
            ScopeDecision::AllowSystemAudited
        );
        assert_eq!(
            authorize_scope(None, None, PoolKind::System, None),
            ScopeDecision::DenyUnreasonedSystem
        );
        assert_eq!(
            authorize_scope(None, None, PoolKind::System, Some("   ")),
            ScopeDecision::DenyUnreasonedSystem
        );
        assert!(verify_system_scope_reason("background grants"));
        assert!(!verify_system_scope_reason(" "));
    }

    #[test]
    fn tenant_sql_predicate_check_recognizes_parameterized_scope() {
        assert!(verify_sql_tenant_predicate(
            "SELECT * FROM positions WHERE organization_id = $1",
            "organization_id"
        ));
        assert!(verify_sql_tenant_predicate(
            "SELECT * FROM t WHERE organization_id::uuid = $2",
            "organization_id"
        ));
        assert!(!verify_sql_tenant_predicate(
            "SELECT * FROM t WHERE id = $1",
            "organization_id"
        ));
    }

    #[test]
    fn decision_labels_are_stable() {
        for d in [
            ScopeDecision::AllowTenantApp,
            ScopeDecision::AllowSystemAudited,
            ScopeDecision::DenyUnboundApp,
            ScopeDecision::DenyConflictingTenant,
            ScopeDecision::DenyUnreasonedSystem,
        ] {
            assert!(!d.as_str().is_empty());
        }
    }
}

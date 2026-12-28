//! API-wide PostgreSQL RLS rollout contract (#17).
//!
//! Application-pool connections must never inherit one tenant's GUC onto
//! another request. The invariant is enforced by four cooperating pieces:
//!
//! * `api.rs` wraps every matched route in `tenant_rls_request_scope`;
//! * authenticated middleware calls `bind_request_tenant` once (rebinding to
//!   a different org is rejected by `rls_path_guard`);
//! * `db/mod.rs` installs `bot_app` + `app.org_id` from the task-local in
//!   `before_acquire` and clears `app.org_id` + `RESET ROLE` in `after_release`;
//! * `system_pool` is restricted to explicitly reviewed `with_system_scope`
//!   operations with a static audit reason.
//!
//! This std-only guard verifies the source contract at startup so a future
//! edit cannot remove a hook and silently fall back to cross-tenant reads.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RlsRolloutViolation {
    MissingRequestScopeMiddleware,
    MissingCheckoutHook,
    MissingReleaseReset,
    UnscopedSystemRole,
    UnboundAppAccess,
}

impl fmt::Display for RlsRolloutViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::MissingRequestScopeMiddleware => {
                "API router must install tenant_rls_request_scope on every matched route"
            }
            Self::MissingCheckoutHook => {
                "app pool must set bot_app role and app.org_id in before_acquire"
            }
            Self::MissingReleaseReset => {
                "app pool must clear app.org_id and RESET ROLE in after_release"
            }
            Self::UnscopedSystemRole => {
                "system pool must clear app.org_id and install bot_system on every acquire"
            }
            Self::UnboundAppAccess => {
                "app pool checkout without a bound tenant must be denied by RLS"
            }
        };
        f.write_str(text)
    }
}

impl std::error::Error for RlsRolloutViolation {}

pub const REQUIRED_DB_HOOKS: [&str; 6] = [
    "SET ROLE bot_app",
    "SELECT set_config('app.org_id', $1, false)",
    ".before_acquire(",
    ".after_release(",
    "SELECT set_config('app.org_id', '', false)",
    "RESET ROLE",
];

/// Checkout classifier: an unbound tenant on the app pool is never allowed to
/// bypass RLS; it may only produce an empty `app.org_id` GUC (zero rows).
pub fn classify_app_checkout(bound_tenant: Option<&str>) -> Result<&str, RlsRolloutViolation> {
    match bound_tenant {
        Some(org) if !org.trim().is_empty() => Ok(org),
        _ => Err(RlsRolloutViolation::UnboundAppAccess),
    }
}

pub fn verify_db_rls_source(source: &str) -> Result<(), RlsRolloutViolation> {
    for hook in REQUIRED_DB_HOOKS {
        if !source.contains(hook) {
            return Err(RlsRolloutViolation::MissingCheckoutHook);
        }
    }
    if !source.contains("SET ROLE bot_system") {
        return Err(RlsRolloutViolation::UnscopedSystemRole);
    }
    let reset_fn_defines_clear = source.contains("async fn reset_connection_context(")
        && source.contains("SELECT set_config('app.org_id', '', false)")
        && source.contains("RESET ROLE");
    for (pos, _) in source.match_indices(".after_release(") {
        let hook_end = source[pos..]
            .find("Ok(true)")
            .map(|offset| pos + offset + 8)
            .unwrap_or((pos + 120).min(source.len()));
        let hook = &source[pos..hook_end];
        let hook_clears =
            hook.contains("set_config('app.org_id', '', false)") && hook.contains("RESET ROLE");
        if hook_clears || (reset_fn_defines_clear && hook.contains("reset_connection_context")) {
            return Ok(());
        }
    }
    Err(RlsRolloutViolation::MissingReleaseReset)
}

pub fn verify_api_rls_source(source: &str) -> Result<(), RlsRolloutViolation> {
    if !source.contains("tenant_rls_request_scope") || !source.contains("from_fn(") {
        return Err(RlsRolloutViolation::MissingRequestScopeMiddleware);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_db_pool_source_passes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../core/src/db/mod.rs"
        ))
        .expect("db/mod.rs readable");
        assert_eq!(verify_db_rls_source(&src), Ok(()));
    }

    #[test]
    fn production_api_router_source_passes() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/api.rs"))
            .expect("api.rs readable");
        assert_eq!(verify_api_rls_source(&src), Ok(()));
    }

    #[test]
    fn checkout_requires_a_bound_tenant() {
        assert_eq!(
            classify_app_checkout(Some("11111111-1111-1111-1111-111111111111")),
            Ok("11111111-1111-1111-1111-111111111111")
        );
        assert_eq!(
            classify_app_checkout(None),
            Err(RlsRolloutViolation::UnboundAppAccess)
        );
        assert_eq!(
            classify_app_checkout(Some("  ")),
            Err(RlsRolloutViolation::UnboundAppAccess)
        );
    }

    #[test]
    fn missing_before_acquire_hook_fails_closed() {
        let bad = "SET ROLE bot_app SELECT set_config('app.org_id', $1, false) .after_release( SELECT set_config('app.org_id', '', false) RESET ROLE SET ROLE bot_system";
        assert_eq!(
            verify_db_rls_source(bad),
            Err(RlsRolloutViolation::MissingCheckoutHook)
        );
    }

    #[test]
    fn missing_release_reset_fails_closed() {
        let bad = concat!(
            "SET ROLE bot_app ",
            "SELECT set_config('app.org_id', $1, false) ",
            ".before_acquire( ",
            ".after_release(|connection, _| Box::pin(async move { Ok(true) })) ",
            "SET ROLE bot_system ",
            "async fn reset_connection_context() { ",
            "SELECT set_config('app.org_id', '', false) RESET ROLE }"
        );
        assert_eq!(
            verify_db_rls_source(bad),
            Err(RlsRolloutViolation::MissingReleaseReset)
        );
    }

    #[test]
    fn missing_middleware_fails_closed() {
        assert_eq!(
            verify_api_rls_source("Router::new().route(\"/api/saas\", get(handler))"),
            Err(RlsRolloutViolation::MissingRequestScopeMiddleware)
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(RlsRolloutViolation::MissingCheckoutHook
            .to_string()
            .contains("before_acquire"));
        assert!(RlsRolloutViolation::UnboundAppAccess
            .to_string()
            .contains("RLS"));
    }
}

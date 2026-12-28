//! Static authentication coverage guard for every `/api/saas/*` route handler
//! (`docs/KNOWN-LIMITATIONS.md` #17/#54).
//!
//! `api.rs::tenant_rls_request_scope` protects pool checkout, and
//! `middleware::authorize_request` is the single control-plane gate. A newly
//! mounted SaaS handler that forgets to call it (or one of its explicit
//! authentication helpers) would bypass tenant binding entirely. This
//! `std`-only startup guard enumerates every handler mounted by
//! `saas/mod.rs` and by each merged sub-router, checks that its body — or a
//! module-local helper it calls — reaches an authentication gate, and allows
//! only the small, explicit PUBLIC_ROUTES allowlist to remain unauthenticated.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaasAuthViolation {
    /// A merged router module has no embedded source for static checking.
    MissingModuleSource(String),
    /// A mounted handler has no `pub async fn` definition in its module.
    MissingHandlerDefinition(String),
    /// A mounted handler bypasses control-plane authentication.
    MissingAuthCall(String),
    /// A handler outside PUBLIC_ROUTES was added to the public allowlist.
    UnexpectedPublicRoute(String),
    /// Required middleware or startup assertion is missing.
    MissingContract(&'static str),
}

impl fmt::Display for SaasAuthViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingModuleSource(name) => {
                write!(f, "SaaS router module has no embedded source: {name}")
            }
            Self::MissingHandlerDefinition(name) => {
                write!(f, "mounted SaaS handler has no definition: {name}")
            }
            Self::MissingAuthCall(name) => {
                write!(f, "SaaS handler bypasses authentication: {name}")
            }
            Self::UnexpectedPublicRoute(name) => {
                write!(f, "unexpected unauthenticated SaaS route: {name}")
            }
            Self::MissingContract(needle) => {
                write!(f, "SaaS authentication contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for SaasAuthViolation {}

/// Every module whose router is merged into `saas/mod.rs` or whose handlers
/// are mounted directly there. Embedded at compile time so the startup guard
/// needs no runtime filesystem access.
pub const SAAS_HANDLER_MODULES: &[(&str, &str)] = &[
    ("activity", include_str!("activity.rs")),
    ("alerts", include_str!("alerts.rs")),
    ("api_keys", include_str!("api_keys.rs")),
    ("audit_export", include_str!("audit_export.rs")),
    ("auth_flows", include_str!("auth_flows.rs")),
    ("backup_status", include_str!("backup_status.rs")),
    (
        "billing_reconciliation",
        include_str!("billing_reconciliation.rs"),
    ),
    ("billing_status", include_str!("billing_status.rs")),
    ("billing_webhook", include_str!("billing_webhook.rs")),
    (
        "builder_fee_review_report",
        include_str!("builder_fee_review_report.rs"),
    ),
    ("checkout", include_str!("checkout.rs")),
    ("commercial_state", include_str!("commercial_state.rs")),
    ("crypto_billing", include_str!("crypto_billing.rs")),
    ("custody", include_str!("custody.rs")),
    ("custody_health", include_str!("custody_health.rs")),
    ("custody_rotation", include_str!("custody_rotation.rs")),
    ("data_lifecycle", include_str!("data_lifecycle.rs")),
    ("email_verification", include_str!("email_verification.rs")),
    ("export", include_str!("export.rs")),
    ("invoices", include_str!("invoices.rs")),
    ("notifications", include_str!("notifications.rs")),
    ("openapi", include_str!("openapi.rs")),
    ("organizations", include_str!("organizations.rs")),
    ("password_reset", include_str!("password_reset.rs")),
    ("payment_webhooks", include_str!("payment_webhooks.rs")),
    ("platform_revenue", include_str!("platform_revenue.rs")),
    ("portfolio", include_str!("portfolio.rs")),
    ("pricing", include_str!("pricing.rs")),
    ("readiness", include_str!("readiness.rs")),
    ("referrals", include_str!("referrals.rs")),
    ("reports", include_str!("reports.rs")),
    ("risk_dashboard", include_str!("risk_dashboard.rs")),
    ("security", include_str!("security.rs")),
    ("security_summary", include_str!("security_summary.rs")),
    ("sso", include_str!("sso.rs")),
    ("status", include_str!("status.rs")),
    (
        "strict_fee_projection_report",
        include_str!("strict_fee_projection_report.rs"),
    ),
    ("support", include_str!("support.rs")),
    ("team", include_str!("team.rs")),
    ("tenant_lifecycle", include_str!("tenant_lifecycle.rs")),
    ("usage_limits", include_str!("usage_limits.rs")),
    ("users", include_str!("users.rs")),
    ("wallet_access", include_str!("wallet_access.rs")),
    ("wallet_pools", include_str!("wallet_pools.rs")),
    ("webhooks", include_str!("webhooks.rs")),
];

/// Exception routes that exchange an external credential or single-use
/// token for a session. Each must still prove possession of that token:
/// `PUBLIC_PROOF_GATES` is enforced on every one of them.
pub const PUBLIC_PROOF_ROUTES: &[&str] = &[
    "auth_flows::accept_invite",
    "email_verification::confirm_verification",
    "password_reset::confirm_reset",
    "sso::callback",
    "users::login",
];

/// Exception routes that are genuinely anonymous reads or token-issuance
/// requests (no tenant data, no money movement).
pub const PUBLIC_READ_ROUTES: &[&str] = &[
    "email_verification::request_verification",
    "openapi::serve",
    "password_reset::request_reset",
    "pricing::get_pricing_catalog",
    "readiness::public",
    "sso::authorize",
    "status::get_service_status",
    "users::register",
];

/// Proof primitives accepted on `PUBLIC_PROOF_ROUTES`. Without one of these
/// the route cannot exchange a credential at all, so removing the check fails
/// closed here too.
pub const PUBLIC_PROOF_GATES: [&str; 4] = [
    "hash_token(",
    "verify_token(",
    "verify_password(",
    "verify_rs256(",
];

/// Authentication gates: tenant-scoped middleware, unscoped session lookup,
/// operator context helpers, and HMAC-verified provider webhooks.
const AUTH_GATES: [&str; 7] = [
    "authorize_request(",
    "authorize_mfa_enrollment_request(",
    "session_user(",
    "operator_context(",
    "operator_org(",
    "verify_webhook(",
    "verify_request(",
];

/// Brace-balanced body of `fn <name>(...) { ... }`, skipping string literals
/// and `//` comments so braces inside SQL or log text cannot desynchronize it.
fn fn_body<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("fn {name}(");
    let start = src.find(&needle)?;
    let open = src[start..].find('{')? + start;
    let bytes = src.as_bytes();
    let mut i = open;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[open..=i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn has_auth_gate(body: &str) -> bool {
    AUTH_GATES.iter().any(|gate| body.contains(gate))
        && (body.contains("deny_response(")
            || body.contains("UNAUTHORIZED")
            || body.contains("FORBIDDEN")
            || body.contains(".denied(")
            || body.contains("Err(d)")
            || body.contains("Err(denial)")
            || body.contains("Err(deny)")
            || body.contains("Err(response)"))
}

fn reaches_auth_gate(module_src: &str, body: &str) -> bool {
    if has_auth_gate(body) {
        return true;
    }
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        let Some(call) = rest.find('(') else { break };
        let name = rest[..call]
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if !name.is_empty()
            && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && !matches!(name, "if" | "match" | "while" | "return")
        {
            if let Some(helper_body) = fn_body(module_src, name) {
                if has_auth_gate(helper_body) {
                    return true;
                }
            }
        }
        i += call + 1;
    }
    false
}

fn is_ident(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    first.is_ascii_lowercase() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Balanced text of each `.route(...)` call, skipping `//` comment lines.
fn route_calls(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (pos, _) in src.match_indices(".route(") {
        let start = pos + ".route(".len();
        let bytes = src.as_bytes();
        let mut i = start;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        out.push(src[pos..i].to_string());
    }
    out
}

fn collect_handlers(
    routes_src: &str,
    self_module: Option<&str>,
    handler_modules: &[(&str, &str)],
) -> Vec<(String, String)> {
    let known: Vec<&str> = handler_modules.iter().map(|(name, _)| *name).collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for call in route_calls(routes_src) {
        for line in call.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for m in re_find_module_fn(trimmed) {
                let (module, handler) = m;
                if known.contains(&module.as_str()) && is_ident(&handler) && handler != "routes" {
                    let pair = (module, handler);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
            if let Some(module) = self_module {
                for method in ["get(", "post(", "put(", "patch(", "delete("] {
                    for (pos, _) in trimmed.match_indices(method) {
                        let handler: String = trimmed[pos + method.len()..]
                            .trim_start()
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if is_ident(&handler)
                            && !out.contains(&(module.to_string(), handler.clone()))
                        {
                            out.push((module.to_string(), handler));
                        }
                    }
                }
            }
        }
    }
    out
}

/// Minimal `module::handler` scanner, std-only (no regex dependency).
fn re_find_module_fn(line: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let Some(pos) = rest.find("::") else { break };
        let before = &rest[..pos];
        let module = before
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        let handler: String = rest[pos + 2..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !module.is_empty() && !handler.is_empty() {
            out.push((module.to_string(), handler));
        }
        i += pos + 2;
    }
    out
}

/// Verify every merged SaaS router module and every mounted handler.
/// Returns the number of verified handlers.
pub const API_ROUTER_SOURCE: &str = include_str!("../api.rs");

pub fn verify_with_modules(
    routes_src: &str,
    api_src: &str,
    main_src: &str,
    handler_modules: &[(&str, &str)],
) -> Result<usize, SaasAuthViolation> {
    if !api_src.contains("tenant_rls_request_scope") {
        return Err(SaasAuthViolation::MissingContract(
            "tenant_rls_request_scope",
        ));
    }
    if !routes_src.contains("pub fn routes() -> Router<ApiState>") {
        return Err(SaasAuthViolation::MissingContract(
            "pub fn routes() -> Router<ApiState>",
        ));
    }
    for (pos, _) in routes_src.match_indices(".merge(") {
        let after = &routes_src[pos + ".merge(".len()..];
        let module: String = after
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if after
            .trim_start()
            .starts_with(&format!("{module}::routes()"))
            && !handler_modules.iter().any(|(name, _)| *name == module)
        {
            return Err(SaasAuthViolation::MissingModuleSource(module));
        }
    }
    let mut all_handlers = collect_handlers(routes_src, None, handler_modules);
    for (module, src) in handler_modules {
        for pair in collect_handlers(src, Some(module), handler_modules) {
            if !all_handlers.contains(&pair) {
                all_handlers.push(pair);
            }
        }
    }
    for (module, handler) in &all_handlers {
        let full = format!("{module}::{handler}");
        let Some(module_src) = handler_modules
            .iter()
            .find(|(name, _)| *name == module)
            .map(|(_, src)| *src)
        else {
            return Err(SaasAuthViolation::MissingHandlerDefinition(full));
        };
        let Some(body) = fn_body(module_src, handler) else {
            return Err(SaasAuthViolation::MissingHandlerDefinition(full));
        };
        if reaches_auth_gate(module_src, body) {
            continue;
        }
        if PUBLIC_READ_ROUTES.contains(&full.as_str())
            || PUBLIC_PROOF_ROUTES.contains(&full.as_str())
        {
            continue;
        }
        return Err(SaasAuthViolation::MissingAuthCall(full));
    }
    for public in PUBLIC_PROOF_ROUTES {
        let (module, handler) = public
            .split_once("::")
            .expect("public proof route has module::handler");
        let module_src = handler_modules
            .iter()
            .find(|(name, _)| *name == module)
            .map(|(_, src)| *src)
            .ok_or_else(|| SaasAuthViolation::MissingModuleSource(module.to_string()))?;
        let body = fn_body(module_src, handler)
            .ok_or_else(|| SaasAuthViolation::UnexpectedPublicRoute((*public).into()))?;
        if !PUBLIC_PROOF_GATES.iter().any(|gate| body.contains(gate)) {
            return Err(SaasAuthViolation::MissingAuthCall((*public).into()));
        }
    }
    for public in PUBLIC_READ_ROUTES {
        let (module, handler) = public
            .split_once("::")
            .expect("public read route has module::handler");
        let module_src = handler_modules
            .iter()
            .find(|(name, _)| *name == module)
            .map(|(_, src)| *src)
            .ok_or_else(|| SaasAuthViolation::MissingModuleSource(module.to_string()))?;
        if fn_body(module_src, handler).is_none() {
            return Err(SaasAuthViolation::UnexpectedPublicRoute((*public).into()));
        }
    }
    if !main_src.contains("verify_saas_handler_auth(") {
        return Err(SaasAuthViolation::MissingContract(
            "verify_saas_handler_auth(",
        ));
    }
    Ok(all_handlers.len())
}

/// Production entrypoint used by the server startup assertion.
pub fn verify_saas_handler_auth(
    routes_src: &str,
    main_src: &str,
) -> Result<usize, SaasAuthViolation> {
    verify_with_modules(
        routes_src,
        API_ROUTER_SOURCE,
        main_src,
        SAAS_HANDLER_MODULES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn verify(modules: &[(&str, &str)]) -> Result<usize, SaasAuthViolation> {
        verify_with_modules(
            &root("saas/mod.rs"),
            &root("api.rs"),
            &root("main.rs"),
            modules,
        )
    }

    fn modules_with_override<'a>(target: &'a str, replacement: &'a str) -> Vec<(&'a str, &'a str)> {
        SAAS_HANDLER_MODULES
            .iter()
            .map(|(name, src)| (*name, if *name == target { replacement } else { *src }))
            .collect()
    }

    #[test]
    fn every_mounted_saas_handler_is_authenticated_or_explicitly_public() {
        let verified = verify_saas_handler_auth(&root("saas/mod.rs"), &root("main.rs"))
            .expect("production SaaS handlers authenticated");
        assert!(verified >= 120, "expected broad coverage, got {verified}");
    }

    #[test]
    fn removing_authorize_request_from_a_handler_fails_closed() {
        let bad = root("saas/reports.rs").replace("authorize_request(", "unauthorized_request(");
        let err = verify(&modules_with_override("reports", &bad)).expect_err("refused");
        assert!(
            matches!(err, SaasAuthViolation::MissingAuthCall(_)),
            "{err:?}"
        );
    }

    #[test]
    fn removing_the_proof_gate_from_a_public_exchange_fails_closed() {
        let bad_users = root("saas/users.rs").replace("verify_password(", "skip_password(");
        let err = verify(&modules_with_override("users", &bad_users)).expect_err("refused");
        assert!(
            matches!(err, SaasAuthViolation::MissingAuthCall(ref name) if name == "users::login"),
            "{err:?}"
        );
    }

    #[test]
    fn a_merged_module_without_embedded_source_fails_closed() {
        let reduced: Vec<(&str, &str)> = SAAS_HANDLER_MODULES
            .iter()
            .filter(|(name, _)| *name != "reports")
            .copied()
            .collect();
        assert_eq!(
            verify(&reduced),
            Err(SaasAuthViolation::MissingModuleSource("reports".into()))
        );
    }

    #[test]
    fn a_new_unauthenticated_route_fails_closed() {
        let bad_users = format!(
            "{}\npub async fn unauthenticated_probe() -> axum::response::Response {{\n    ().into_response()\n}}\n",
            root("saas/users.rs")
        );
        let bad_routes = root("saas/mod.rs").replace(
            ".route(\"/api/saas/openapi.json\", get(openapi::serve))",
            ".route(\"/api/saas/openapi.json\", get(openapi::serve))\n        .route(\"/api/saas/new\", get(users::unauthenticated_probe))",
        );
        assert_ne!(bad_routes, root("saas/mod.rs"));
        assert_eq!(
            verify_with_modules(
                &bad_routes,
                &root("api.rs"),
                &root("main.rs"),
                &modules_with_override("users", &bad_users),
            ),
            Err(SaasAuthViolation::MissingAuthCall(
                "users::unauthenticated_probe".into()
            ))
        );
    }

    #[test]
    fn missing_startup_assert_or_middleware_fails_closed() {
        let bad_main = root("main.rs").replace("verify_saas_handler_auth(", "");
        assert_eq!(
            verify_with_modules(
                &root("saas/mod.rs"),
                &root("api.rs"),
                &bad_main,
                SAAS_HANDLER_MODULES,
            ),
            Err(SaasAuthViolation::MissingContract(
                "verify_saas_handler_auth("
            ))
        );
        let bad_api = root("api.rs").replace("tenant_rls_request_scope", "");
        assert_eq!(
            verify_with_modules(
                &root("saas/mod.rs"),
                &bad_api,
                &root("main.rs"),
                SAAS_HANDLER_MODULES,
            ),
            Err(SaasAuthViolation::MissingContract(
                "tenant_rls_request_scope"
            ))
        );
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(SaasAuthViolation::MissingAuthCall("reports::list".into())
            .to_string()
            .contains("authentication"));
        assert!(SaasAuthViolation::UnexpectedPublicRoute("x".into())
            .to_string()
            .contains("unauthenticated"));
    }
}

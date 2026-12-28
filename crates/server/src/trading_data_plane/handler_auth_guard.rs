//! Static authorization coverage guard for every `/api/tenant/*` route handler
//! (`docs/KNOWN-LIMITATIONS.md` #17/#54).
//!
//! The PostgreSQL RLS pool hooks (`saas/rls_rollout_guard.rs`) protect the
//! connection layer, but a handler that forgets the six-step
//! `authorization_chain::guard` (authenticate → org → plane → lifecycle →
//! entitlement → module family) would still silently read with no tenant
//! bound. This `std`-only guard enumerates EVERY handler mounted in the three
//! trading data-plane router files and verifies that its body — or a
//! module-local helper it calls — reaches the authorization chain. A newly
//! mounted, unauthorized route therefore fails closed at server startup.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerAuthViolation {
    /// A handler mounted in a router could not be located in its module.
    MissingHandlerDefinition(String),
    /// A mounted handler does not reach the authorization chain.
    MissingGuardCall(String),
    /// A required step in `authorization_chain::guard_with` was removed.
    MissingChainStep(&'static str),
    /// Startup assertion pinning this guard is absent.
    MissingStartupAssert,
}

impl fmt::Display for HandlerAuthViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHandlerDefinition(name) => {
                write!(f, "mounted data-plane handler has no definition: {name}")
            }
            Self::MissingGuardCall(name) => {
                write!(f, "data-plane handler bypasses authorization chain: {name}")
            }
            Self::MissingChainStep(step) => {
                write!(f, "authorization chain step missing: {step}")
            }
            Self::MissingStartupAssert => {
                f.write_str("data-plane handler authorization guard is not asserted at startup")
            }
        }
    }
}

impl std::error::Error for HandlerAuthViolation {}

/// Production handler module sources embedded at compile time; no runtime
/// filesystem dependency, so the guard works in a deployed binary too.
pub const HANDLER_MODULES: &[(&str, &str)] = &[
    ("analytics", include_str!("analytics.rs")),
    ("backtests", include_str!("backtests.rs")),
    ("bots", include_str!("bots.rs")),
    ("copy", include_str!("copy.rs")),
    ("dca", include_str!("dca.rs")),
    ("discovery", include_str!("discovery.rs")),
    ("executions", include_str!("executions.rs")),
    ("integrations", include_str!("integrations.rs")),
    ("limit_orders", include_str!("limit_orders.rs")),
    ("markets", include_str!("markets.rs")),
    ("onboarding", include_str!("onboarding.rs")),
    ("orders", include_str!("orders.rs")),
    ("polymarket", include_str!("polymarket.rs")),
    ("positions", include_str!("positions.rs")),
    ("recovery", include_str!("recovery.rs")),
    ("sniper", include_str!("sniper.rs")),
    ("strategies", include_str!("strategies.rs")),
    ("telegram", include_str!("telegram.rs")),
    ("token_detail", include_str!("token_detail.rs")),
    ("wallet_tracker", include_str!("wallet_tracker.rs")),
];

const CHAIN_STEPS: [&str; 6] = [
    "authorize_request(state, headers, level(permission))",
    "state.trading.as_ref()",
    "check_lifecycle(",
    "entitlements_of(",
    "check_module_entitlement(",
    "AuthorizedTradingPlane::organization_id(",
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

/// Either the full six-step chain or the equivalent `authorize_request` +
/// `deny_response` pair used by a small number of legacy read handlers.
fn has_authorization(body: &str) -> bool {
    body.contains("guard(")
        || body.contains("guard_manage(")
        || (body.contains("authorize_request(") && body.contains("deny_response("))
}

/// A handler may delegate to one module-local async helper (`dca::transition`,
/// for example); that helper must itself reach the chain.
fn reaches_authorization(module_src: &str, body: &str) -> bool {
    if has_authorization(body) {
        return true;
    }
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        let Some(call) = rest.find('(') else { break };
        let before = &rest[..call];
        let name = before
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if !name.is_empty()
            && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && name != "if"
            && name != "match"
            && name != "while"
        {
            if let Some(helper_body) = fn_body(module_src, name) {
                if has_authorization(helper_body) {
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

fn collect_route_handlers(
    route_src: &str,
    self_module: Option<&str>,
    handler_modules: &[(&str, &str)],
) -> Vec<(String, String)> {
    let known: Vec<&str> = handler_modules.iter().map(|(name, _)| *name).collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for line in route_src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let mut i = 0;
        while i < trimmed.len() {
            let rest = &trimmed[i..];
            let Some(pos) = rest.find("::") else { break };
            let before = &rest[..pos];
            let module = before
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            let after = &rest[pos + 2..];
            let handler: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if known.contains(&module) && is_ident(&handler) && handler != "routes" {
                let pair = (module.to_string(), handler);
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
            i += pos + 2;
        }
        // Nested routers (`dca.rs`, `limit_orders.rs`) mount bare `get(list)`.
        if let Some(module) = self_module {
            for method in ["get(", "post(", "put(", "patch(", "delete("] {
                for (pos, _) in trimmed.match_indices(method) {
                    let after = &trimmed[pos + method.len()..];
                    let handler: String = after
                        .trim_start()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if is_ident(&handler) && !out.contains(&(module.to_string(), handler.clone())) {
                        out.push((module.to_string(), handler));
                    }
                }
            }
        }
    }
    out
}

/// Verify every route-mounted handler against the authorization chain.
/// Returns the number of verified handlers so callers can pin coverage.
pub fn verify_with_modules(
    routes_src: &str,
    dca_src: &str,
    limit_orders_src: &str,
    chain_src: &str,
    main_src: &str,
    handler_modules: &[(&str, &str)],
) -> Result<usize, HandlerAuthViolation> {
    for step in CHAIN_STEPS {
        if !chain_src.contains(step) {
            return Err(HandlerAuthViolation::MissingChainStep(step));
        }
    }
    let mut all_handlers = Vec::new();
    for (route_src, self_module) in [
        (routes_src, None),
        (dca_src, Some("dca")),
        (limit_orders_src, Some("limit_orders")),
    ] {
        for pair in collect_route_handlers(route_src, self_module, handler_modules) {
            if !all_handlers.contains(&pair) {
                all_handlers.push(pair);
            }
        }
    }
    for (module, handler) in &all_handlers {
        let Some(module_src) = handler_modules
            .iter()
            .find(|(name, _)| *name == module)
            .map(|(_, src)| *src)
        else {
            return Err(HandlerAuthViolation::MissingHandlerDefinition(format!(
                "{module}::{handler}"
            )));
        };
        let Some(body) = fn_body(module_src, handler) else {
            return Err(HandlerAuthViolation::MissingHandlerDefinition(format!(
                "{module}::{handler}"
            )));
        };
        if !reaches_authorization(module_src, body) {
            return Err(HandlerAuthViolation::MissingGuardCall(format!(
                "{module}::{handler}"
            )));
        }
    }
    if !main_src.contains("verify_data_plane_handler_auth(") {
        return Err(HandlerAuthViolation::MissingStartupAssert);
    }
    Ok(all_handlers.len())
}

/// Production entrypoint used by the server startup assertion.
pub fn verify_data_plane_handler_auth(
    routes_src: &str,
    dca_src: &str,
    limit_orders_src: &str,
    chain_src: &str,
    main_src: &str,
) -> Result<usize, HandlerAuthViolation> {
    verify_with_modules(
        routes_src,
        dca_src,
        limit_orders_src,
        chain_src,
        main_src,
        HANDLER_MODULES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn modules_with_override<'a>(target: &'a str, replacement: &'a str) -> Vec<(&'a str, &'a str)> {
        HANDLER_MODULES
            .iter()
            .map(|(name, src)| (*name, if *name == target { replacement } else { *src }))
            .collect()
    }

    fn verify_with(modules: &[(&str, &str)]) -> Result<usize, HandlerAuthViolation> {
        verify_with_modules(
            &root("trading_data_plane/mod.rs"),
            &root("trading_data_plane/dca.rs"),
            &root("trading_data_plane/limit_orders.rs"),
            &root("trading_data_plane/authorization_chain.rs"),
            &root("main.rs"),
            modules,
        )
    }

    #[test]
    fn every_mounted_data_plane_handler_reaches_authorization() {
        let verified = verify_data_plane_handler_auth(
            &root("trading_data_plane/mod.rs"),
            &root("trading_data_plane/dca.rs"),
            &root("trading_data_plane/limit_orders.rs"),
            &root("trading_data_plane/authorization_chain.rs"),
            &root("main.rs"),
        )
        .expect("production handlers authorized");
        assert!(verified >= 70, "expected broad coverage, got {verified}");
    }

    #[test]
    fn handler_without_authorization_chain_fails_closed() {
        let bad_positions = root("trading_data_plane/positions.rs")
            .replace("authorization_chain::guard", "authorization_chain::skip");
        let err = verify_with(&modules_with_override("positions", &bad_positions))
            .expect_err("unauthorized handler refused");
        assert!(
            matches!(err, HandlerAuthViolation::MissingGuardCall(_)),
            "{err:?}"
        );
    }

    #[test]
    fn delegating_helper_without_authorization_is_refused() {
        let bad_dca = root("trading_data_plane/dca.rs").replace(
            "authorize_request(\n        state,",
            "unauthorized(\n        state,",
        );
        let err = verify_with(&modules_with_override("dca", &bad_dca))
            .expect_err("unauthorized helper refused");
        assert!(
            matches!(err, HandlerAuthViolation::MissingGuardCall(_)),
            "{err:?}"
        );
    }

    #[test]
    fn removing_a_chain_step_fails_closed() {
        let bad_chain = root("trading_data_plane/authorization_chain.rs")
            .replace("check_module_entitlement(", "");
        assert_eq!(
            verify_with_modules(
                &root("trading_data_plane/mod.rs"),
                &root("trading_data_plane/dca.rs"),
                &root("trading_data_plane/limit_orders.rs"),
                &bad_chain,
                &root("main.rs"),
                HANDLER_MODULES,
            ),
            Err(HandlerAuthViolation::MissingChainStep(
                "check_module_entitlement("
            ))
        );
    }

    #[test]
    fn missing_startup_assert_fails_closed() {
        let bad_main = root("main.rs").replace("verify_data_plane_handler_auth(", "");
        assert_eq!(
            verify_with_modules(
                &root("trading_data_plane/mod.rs"),
                &root("trading_data_plane/dca.rs"),
                &root("trading_data_plane/limit_orders.rs"),
                &root("trading_data_plane/authorization_chain.rs"),
                &bad_main,
                HANDLER_MODULES,
            ),
            Err(HandlerAuthViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(
            HandlerAuthViolation::MissingGuardCall("copy::status".into())
                .to_string()
                .contains("authorization chain")
        );
        assert!(HandlerAuthViolation::MissingStartupAssert
            .to_string()
            .contains("startup"));
    }
}

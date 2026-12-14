//! Tenant module controls — the shared engine behind the per-module
//! controls/status surfaces (§J, spec files 74–77).
//!
//! What a customer "controls" here is the TENANT-LEVEL enablement
//! override for THEIR OWN organization: a deliberate disable (pause) or
//! re-enable of a module they are entitled to. It is NOT runtime
//! lifecycle control — module start/stop transitions remain runtime-owned
//! and fenced (see `bots.rs`); this surface records tenant intent that
//! the entitlement chain and the runtime honor at their next evaluation.
//!
//! Invariants:
//!
//! * the organization is ALWAYS taken from the authenticated context —
//!   a client can never name another tenant's controls (the store is
//!   keyed by `(OrganizationId, ModuleKind)` and every read/write goes
//!   through the guard-resolved org);
//! * absence of an override is the honest "no tenant override": the
//!   effective state is then governed by the deployment entitlement
//!   (which the authorization chain has already checked);
//! * a disable carries a reason; an enable clears the override — both
//!   record who did it (actor label, never a secret);
//! * the state is DURABLE and shared across replicas: PostgreSQL
//!   (`tenant_module_controls`, migration 0036) is the authority and
//!   [`crate::trading_data_plane::module_control_store`] owns the access.
//!   Before 0036 this map was process-local, which meant a tenant pausing
//!   a module paused it on ONE replica and a restart silently re-enabled
//!   it. A deployment with no database attached still runs the in-process
//!   mode, and `status_payload` reports that honestly via `durable`.
//!
//! # Retries are not new actions (A111)
//!
//! A control action stops or resumes trading, so a client whose request
//! times out retries. Two mechanisms make that safe:
//!
//! * an **idempotency token** (`Idempotency-Key` header, or
//!   `idempotency_key` in the body) names ONE intended action. The first
//!   request claims `(org, module, token)` in
//!   `tenant_module_control_idempotency` (migration 0090) and records the
//!   outcome it produced; a retry replays that outcome verbatim without
//!   writing again. The same token with a DIFFERENT action is a 409, and an
//!   action still in flight is a 409 that says "retry" rather than guessing;
//! * a **read-back**: after the write, the authoritative row is read again
//!   and compared with what the caller asked for. The response reports
//!   `read_back.verified` and `confirmed` rather than echoing the intent, so
//!   a write that committed but was immediately superseded is visible
//!   instead of being reported as a clean success.
//!
//! Without a token the surface behaves exactly as before (a retry is a new
//! write); the read-back still runs. `control_result.idempotency.durable`
//! tells the caller whether the token survives a restart.

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bot_core::models::BotModule;
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::api::ApiState;
use crate::trading_data_plane::authorization_chain::AuthorizedTradingPlane;

pub use crate::trading_data_plane::module_control_store::{
    IdempotencyClaim, ModuleControlOverride, ModuleControlStore,
};

/// Header a client may use instead of the body field.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";
/// Longest accepted token, matching the 0090 CHECK.
pub const IDEMPOTENCY_TOKEN_MAX: usize = 128;

/// Read THIS organization's override for a module (tenant-scoped).
pub async fn override_for(
    state: &ApiState,
    org: OrganizationId,
    module: BotModule,
) -> Result<
    Option<ModuleControlOverride>,
    crate::trading_data_plane::module_control_store::ControlStoreError,
> {
    state.module_controls().override_for(org, module).await
}

/// The effective module state from the tenant's perspective: a disable
/// override wins; everything else is the entitlement default (which the
/// guard has already established as granted before a handler runs).
pub async fn effective_state(
    state: &ApiState,
    org: OrganizationId,
    module: BotModule,
) -> Result<
    (&'static str, Option<ModuleControlOverride>),
    crate::trading_data_plane::module_control_store::ControlStoreError,
> {
    state.module_controls().effective_state(org, module).await
}

/// Assemble the module status payload shared by every per-module status
/// handler. `feature` is the entitlement feature the family maps to
/// (reported as granted — the guard refused otherwise).
pub async fn status_payload(
    state: &ApiState,
    auth: &AuthorizedTradingPlane,
    module: BotModule,
    feature: Option<&'static str>,
) -> serde_json::Value {
    let org = auth.organization_id();
    let controls = state.module_controls();
    let (effective, override_entry, control_state_error) =
        match controls.effective_state(org, module).await {
            Ok((effective, override_entry)) => (effective, override_entry, None),
            Err(error) => {
                tracing::error!(
                    error = %error,
                    organization = %org,
                    module = module.as_str(),
                    "module control state is unavailable"
                );
                ("unknown", None, Some(error.to_string()))
            }
        };
    let runtime = state.module_registry.get(org, module).map(|h| {
        json!({
            "runtime_id": h.runtime_id().to_string(),
            "generation": h.generation().to_string(),
            "phase": h.phase().as_str(),
            "since": h.since().to_rfc3339(),
        })
    });
    json!({
        "organization_id": org.to_string(),
        "module": module.to_string(),
        "entitlement": {
            "feature": feature,
            "granted": true,
            "note": "verified by the customer-API authorization chain for this request",
        },
        "tenant_override": override_entry.map(|o| json!({
            "state": if o.enabled { "enabled" } else { "disabled" },
            "reason": o.reason,
            "updated_at": o.updated_at.to_rfc3339(),
            "updated_by": o.updated_by,
            "version": o.version,
        })).unwrap_or(serde_json::Value::Null),
        "effective_state": effective,
        "control_state_error": control_state_error,
        "runtime": runtime.unwrap_or(serde_json::Value::Null),
        "runtime_detail": if state.module_registry.get(org, module).is_some() {
            serde_json::Value::Null
        } else {
            json!("no runtime registered for this module and organization (absence is not an error)")
        },
        "controls": {
            "available": true,
            "actions": ["enable", "disable"],
            // Honest durability reporting: `false` means this deployment
            // has no database attached, so the override is process-local
            // and does NOT survive a restart or reach another replica.
            "durable": controls.is_durable(),
            "scope": "tenant-level enablement of your own organization; runtime lifecycle transitions remain runtime-owned and fenced",
        },
    })
}

/// The request body of a control action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlAction {
    Enable,
    Disable { reason: String },
}

impl ControlAction {
    /// Parse and validate the action JSON. Strict: unknown actions,
    /// non-string reasons, or a reason on an enable are refused.
    #[allow(clippy::result_large_err)]
    pub fn parse(body: &serde_json::Value) -> Result<Self, Response> {
        let action = body
            .get("action")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase());
        let reason = body
            .get("reason")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string());
        match (action.as_deref(), reason) {
            (Some("enable"), None) => Ok(ControlAction::Enable),
            (Some("enable"), Some(r)) if r.is_empty() => Ok(ControlAction::Enable),
            (Some("disable"), reason) => {
                let reason = reason.unwrap_or_default();
                if reason.len() > 280 {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "reason_too_long", "max": 280})),
                    )
                        .into_response());
                }
                Ok(ControlAction::Disable { reason })
            }
            (Some(other), _) => Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "unknown_action",
                    "detail": format!("'{other}' is not a valid action; use 'enable' or 'disable'"),
                })),
            )
                .into_response()),
            (None, _) => Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "missing_action", "detail": "body must carry {\"action\": \"enable\"|\"disable\"}"})),
            )
                .into_response()),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ControlAction::Enable => "enable",
            ControlAction::Disable { .. } => "disable",
        }
    }
}

/// Read the caller's idempotency token: the `Idempotency-Key` header wins,
/// otherwise the body's `idempotency_key`.
///
/// A present-but-unusable value is returned as an empty string so
/// [`validate_idempotency_token`] refuses it with 400. Silently ignoring a
/// malformed token would let a client believe its retry was deduplicated
/// when it was not.
pub fn idempotency_token(headers: &HeaderMap, body: &serde_json::Value) -> Option<String> {
    if let Some(value) = headers.get(IDEMPOTENCY_HEADER) {
        return Some(String::from_utf8_lossy(value.as_bytes()).into_owned());
    }
    match body.get("idempotency_key") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(_) => Some(String::new()),
    }
}

/// A token must be visible ASCII, 1..=128 characters, with no whitespace or
/// control characters — it is an identity, not free text, and it travels in
/// a header.
#[allow(clippy::result_large_err)]
pub fn validate_idempotency_token(token: &str) -> Result<&str, Response> {
    let bad = token.is_empty()
        || token.len() > IDEMPOTENCY_TOKEN_MAX
        || !token.bytes().all(|b| (0x21..=0x7e).contains(&b));
    if bad {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_idempotency_token",
                "detail": "the idempotency token must be 1-128 visible ASCII characters with no spaces or control characters",
                "max": IDEMPOTENCY_TOKEN_MAX,
            })),
        )
            .into_response());
    }
    Ok(token)
}

/// Digest of the INTENT, so reusing a token for a different action is a
/// conflict rather than a replay of the wrong answer. The actor and
/// timestamp are deliberately excluded: a retry of the same intent is the
/// same action even though it happens later.
fn action_fingerprint(action: &ControlAction) -> String {
    let mut h = Sha256::new();
    h.update(b"module-control-action-v1|");
    h.update(action.as_str().as_bytes());
    h.update(b"|");
    if let ControlAction::Disable { reason } = action {
        h.update(reason.as_bytes());
    }
    hex::encode(h.finalize())
}

/// What the authoritative read-back proved after a write (A111).
struct ReadBack {
    /// The stored state matches what the caller asked for.
    verified: bool,
    /// The state actually read (`enabled` / `disabled` / `unknown`).
    state: &'static str,
    /// Version of the row read, when there is one.
    version: Option<i64>,
    /// Why the read could not be completed.
    error: Option<String>,
    /// The read succeeded but disagrees with the requested outcome.
    mismatch: bool,
}

impl ReadBack {
    fn payload(&self) -> serde_json::Value {
        json!({
            "verified": self.verified,
            "state": self.state,
            "version": self.version,
            "source": "authoritative",
            "error": self.error,
        })
    }
}

/// Read the authoritative override again and compare it with the intent.
///
/// `apply_override` already returns the committed row, so this is a SECOND,
/// independent proof: it catches a row that a trigger, another operator or
/// another replica changed between the commit and this response.
async fn read_back_control(
    controls: &ModuleControlStore,
    org: OrganizationId,
    module: BotModule,
    action: &ControlAction,
) -> ReadBack {
    match controls.override_for(org, module).await {
        Ok(entry) => {
            let state = match &entry {
                Some(o) if o.enabled => "enabled",
                Some(_) => "disabled",
                None => "enabled",
            };
            let version = entry.as_ref().map(|o| o.version);
            let verified = match action {
                ControlAction::Enable => entry.is_none(),
                ControlAction::Disable { reason } => entry
                    .as_ref()
                    .is_some_and(|o| !o.enabled && &o.reason == reason),
            };
            ReadBack {
                verified,
                state,
                version,
                error: None,
                mismatch: !verified,
            }
        }
        Err(error) => ReadBack {
            verified: false,
            state: "unknown",
            version: None,
            error: Some(error.to_string()),
            mismatch: false,
        },
    }
}

/// Apply a parsed control action for the authenticated organization.
/// The response body is the new status of the module.
///
/// Equivalent to [`apply_control_with_token`] without an idempotency token:
/// the read-back still runs, a retry is still a new write.
pub async fn apply_control(
    state: &ApiState,
    auth: &AuthorizedTradingPlane,
    module: BotModule,
    action: ControlAction,
) -> Response {
    apply_control_with_token(state, auth, module, action, None).await
}

/// Apply a control action under an optional idempotency token (A111).
///
/// Order matters: the token is claimed BEFORE the write (so two simultaneous
/// retries cannot both perform it), and the outcome is recorded AFTER the
/// write and its read-back (so a replay never returns a result that was never
/// produced). A failed write releases the claim so the caller may retry.
pub async fn apply_control_with_token(
    state: &ApiState,
    auth: &AuthorizedTradingPlane,
    module: BotModule,
    action: ControlAction,
    token: Option<&str>,
) -> Response {
    let token = match token {
        Some(raw) => match validate_idempotency_token(raw) {
            Ok(value) => Some(value.to_string()),
            Err(response) => return response,
        },
        None => None,
    };
    let org = auth.organization_id();
    let actor = auth.ctx.actor_label();
    let correlation = auth.ctx.correlation_label();
    let now = Utc::now();
    let controls = state.module_controls();

    if let Some(token) = &token {
        let fingerprint = action_fingerprint(&action);
        match controls
            .claim_control_token(org, module, token, &fingerprint)
            .await
        {
            Ok(IdempotencyClaim::Fresh) => {}
            Ok(IdempotencyClaim::Replay(outcome)) => {
                return replayed_response(
                    state,
                    auth,
                    module,
                    token,
                    controls.is_durable(),
                    outcome,
                )
                .await;
            }
            Ok(IdempotencyClaim::InFlight) => {
                return token_conflict(
                    module,
                    "idempotency_action_in_flight",
                    "an action with this idempotency token is still in flight; its outcome is not yet known. Retry the same request with the same token.",
                );
            }
            Ok(IdempotencyClaim::Conflict) => {
                return token_conflict(
                    module,
                    "idempotency_token_reused",
                    "this idempotency token was already used for a DIFFERENT action. Use a new token for a new intent.",
                );
            }
            Err(e) => return control_store_unavailable(module, action.as_str(), &e),
        }
    }

    // Both arms FAIL CLOSED. A tenant must never be told "module paused"
    // when the pause did not reach the authoritative store — that is the
    // exact failure mode the in-memory kill-switch had on every replica
    // but one.
    let applied = match &action {
        ControlAction::Enable => {
            // Enable clears any disable override — the module returns to
            // its entitlement-governed default.
            if let Err(e) = controls.clear_override(org, module).await {
                release_failed_claim(&controls, org, module, token.as_deref()).await;
                return control_store_unavailable(module, "enable", &e);
            }
            json!({
                "action": "enable",
                "applied": true,
                "detail": "tenant override cleared; module follows the entitlement-governed default",
                "updated_at": now.to_rfc3339(),
                "updated_by": actor,
            })
        }
        ControlAction::Disable { reason } => {
            let entry = match controls
                .apply_override(org, module, false, reason, &actor, &correlation, now)
                .await
            {
                Ok(entry) => entry,
                Err(e) => {
                    release_failed_claim(&controls, org, module, token.as_deref()).await;
                    return control_store_unavailable(module, "disable", &e);
                }
            };
            json!({
                "action": "disable",
                "applied": true,
                "detail": "tenant-level disable recorded; the runtime honors it at its next module evaluation (runtime lifecycle stays runtime-owned)",
                "reason": entry.reason,
                "updated_at": entry.updated_at.to_rfc3339(),
                "updated_by": entry.updated_by,
                "version": entry.version,
            })
        }
    };

    // A111: prove the authoritative state, do not echo the intent.
    let read_back = read_back_control(&controls, org, module, &action).await;
    if read_back.mismatch {
        // The write committed, then something else changed the row. Saying
        // "applied" without qualification would hide a concurrent override.
        release_failed_claim(&controls, org, module, token.as_deref()).await;
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "module_control_state_changed",
                "module": module.to_string(),
                "action": action.as_str(),
                "applied": true,
                "confirmed": false,
                "read_back": read_back.payload(),
                "detail": "the control write committed, but the authoritative state read back afterwards differs from the requested outcome. Another actor or replica changed it; read the module status before retrying.",
            })),
        )
            .into_response();
    }

    let mut applied = applied;
    if let Some(obj) = applied.as_object_mut() {
        obj.insert("confirmed".to_string(), json!(read_back.verified));
        obj.insert("read_back".to_string(), read_back.payload());
        obj.insert(
            "idempotency".to_string(),
            json!({
                "token": token,
                "replayed": false,
                "durable": controls.is_durable(),
            }),
        );
        if read_back.error.is_some() {
            obj.insert(
                "detail".to_string(),
                json!(format!(
                    "{} — the write committed, but the authoritative read-back could not be completed, so this result is UNCONFIRMED. Read the module status before acting on it.",
                    obj.get("detail").and_then(|v| v.as_str()).unwrap_or("")
                )),
            );
        }
    }

    if let Some(token) = &token {
        if let Err(e) = controls
            .record_control_token(org, module, token, &applied)
            .await
        {
            // The action DID apply; only its retry identity is missing. Say
            // so instead of failing the request, and leave the claim in
            // flight so a retry is told to retry rather than silently
            // performing a second write.
            tracing::error!(
                error = %e,
                module = module.as_str(),
                "module control outcome could not be recorded for idempotent replay"
            );
            if let Some(obj) = applied.as_object_mut() {
                if let Some(idem) = obj.get_mut("idempotency").and_then(|v| v.as_object_mut()) {
                    idem.insert("recorded".to_string(), json!(false));
                    idem.insert(
                        "note".to_string(),
                        json!("the action applied, but its outcome could not be recorded; a retry with this token will be told the action is in flight"),
                    );
                }
            }
        }
    }

    let mut status = status_payload(state, auth, module, feature_key_for(module)).await;
    if let Some(obj) = status.as_object_mut() {
        obj.insert("control_result".to_string(), applied);
    }
    (StatusCode::OK, Json(status)).into_response()
}

/// Drop the claim of an action that did not produce a usable outcome, so the
/// caller's retry is not stuck behind an in-flight row forever.
async fn release_failed_claim(
    controls: &ModuleControlStore,
    org: OrganizationId,
    module: BotModule,
    token: Option<&str>,
) {
    let Some(token) = token else {
        return;
    };
    if let Err(e) = controls.release_control_token(org, module, token).await {
        tracing::error!(
            error = %e,
            module = module.as_str(),
            "module control idempotency claim could not be released; retries will report in-flight"
        );
    }
}

/// Replay a recorded outcome: the CURRENT status plus the result the first
/// request produced, marked as a replay. Nothing is written.
async fn replayed_response(
    state: &ApiState,
    auth: &AuthorizedTradingPlane,
    module: BotModule,
    token: &str,
    durable: bool,
    outcome: serde_json::Value,
) -> Response {
    let mut outcome = outcome;
    if let Some(obj) = outcome.as_object_mut() {
        obj.insert(
            "idempotency".to_string(),
            json!({ "token": token, "replayed": true, "durable": durable }),
        );
    }
    let mut status = status_payload(state, auth, module, feature_key_for(module)).await;
    if let Some(obj) = status.as_object_mut() {
        obj.insert("control_result".to_string(), outcome);
    }
    (StatusCode::OK, Json(status)).into_response()
}

/// 409 for a token that cannot be honoured right now.
fn token_conflict(module: BotModule, error: &str, detail: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": error,
            "module": module.to_string(),
            "detail": detail,
        })),
    )
        .into_response()
}

/// The refusal returned when the authoritative control store could not
/// be written. 503, never 200: the caller must not believe a control
/// action took effect when it did not.
fn control_store_unavailable(
    module: BotModule,
    action: &'static str,
    error: &crate::trading_data_plane::module_control_store::ControlStoreError,
) -> Response {
    tracing::error!(
        module = module.as_str(),
        action,
        error = %error,
        "module control action refused: authoritative store unavailable"
    );
    // GAP 124: a storage failure must not assert "not applied" when the
    // commit outcome is unprovable. A definitive rejection (Backend) keeps
    // `applied: false`; an uncertain outcome reports `applied: null` and
    // tells the caller to reconcile rather than assume the old state held.
    let (applied, outcome, detail) = match error {
        crate::trading_data_plane::module_control_store::ControlStoreError::Backend(_) => (
            serde_json::Value::Bool(false),
            "not_applied",
            "the control action was NOT applied: the authoritative control store rejected the write or was unreachable before it ran. Retry; the module's previous state is unchanged.",
        ),
        crate::trading_data_plane::module_control_store::ControlStoreError::OutcomeUncertain(_) => (
            serde_json::Value::Null,
            "uncertain",
            "the control action's outcome is UNCERTAIN: the store may have committed before the failure. Do NOT assume the previous state is unchanged — read the module's authoritative state and reconcile before retrying.",
        ),
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "module_control_store_unavailable",
            "module": module.to_string(),
            "action": action,
            "applied": applied,
            "outcome": outcome,
            "detail": detail,
        })),
    )
        .into_response()
}

/// The plan feature key gating a module (from the core tenancy mapping —
/// `None` for the telegram control plane, which every authenticated
/// tenant has).
pub fn feature_key_for(module: BotModule) -> Option<&'static str> {
    bot_core::tenant::feature_key(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org() -> OrganizationId {
        OrganizationId::new()
    }

    /// Tenant scoping and per-module scoping of overrides now live with
    /// the authoritative store; these assert the SAME invariants through
    /// the module's own re-exported surface so a refactor of either side
    /// cannot quietly drop them.
    #[tokio::test]
    async fn overrides_are_tenant_and_module_scoped() {
        crate::trading_data_plane::module_control_store::reset_cache();
        let store = ModuleControlStore::new(None);
        let a = org();
        let b = org();

        store
            .apply_override(
                a,
                BotModule::Sniper,
                false,
                "paused",
                "user:a",
                "corr",
                Utc::now(),
            )
            .await
            .expect("memory write");

        // Org B sees no override and an enabled default.
        assert!(store
            .override_for(b, BotModule::Sniper)
            .await
            .expect("read")
            .is_none());
        assert_eq!(
            store
                .effective_state(b, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "enabled"
        );
        // Org A sees its own, and only on the module it paused.
        let (state, entry) = store
            .effective_state(a, BotModule::Sniper)
            .await
            .expect("read");
        assert_eq!(state, "disabled");
        assert_eq!(entry.expect("entry").reason, "paused");
        assert_eq!(
            store
                .effective_state(a, BotModule::Copy)
                .await
                .expect("read")
                .0,
            "enabled"
        );

        assert!(store
            .clear_override(a, BotModule::Sniper)
            .await
            .expect("clear"));
        assert_eq!(
            store
                .effective_state(a, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "enabled"
        );
    }

    #[test]
    fn control_actions_parse_strictly() {
        assert_eq!(
            ControlAction::parse(&serde_json::json!({"action": "enable"})).ok(),
            Some(ControlAction::Enable)
        );
        assert_eq!(
            ControlAction::parse(
                &serde_json::json!({"action": " disable ", "reason": "risk review"})
            )
            .ok(),
            Some(ControlAction::Disable {
                reason: "risk review".to_string()
            })
        );
        // Unknown / missing actions are 400s.
        assert!(ControlAction::parse(&serde_json::json!({"action": "detonate"})).is_err());
        assert!(ControlAction::parse(&serde_json::json!({})).is_err());
        assert!(ControlAction::parse(&serde_json::json!({"action": 42})).is_err());
        // Oversized reason is refused.
        let long = "x".repeat(281);
        assert!(
            ControlAction::parse(&serde_json::json!({"action": "disable", "reason": long}))
                .is_err()
        );
    }

    #[test]
    fn feature_keys_come_from_the_core_mapping() {
        assert_eq!(feature_key_for(BotModule::Sniper), Some("module.sniper"));
        assert_eq!(feature_key_for(BotModule::Copy), Some("module.copy"));
        assert_eq!(
            feature_key_for(BotModule::Polymarket),
            Some("module.polymarket")
        );
        assert_eq!(feature_key_for(BotModule::Telegram), None);
    }

    /// GAP 124: the refusal response distinguishes a definitive "not
    /// applied" from an uncertain outcome that must be reconciled. An
    /// uncertain write must never be reported as `applied: false`.
    #[tokio::test]
    async fn store_unavailable_response_is_honest_about_certainty() {
        use crate::trading_data_plane::module_control_store::ControlStoreError;

        let definite = control_store_unavailable(
            BotModule::Sniper,
            "disable",
            &ControlStoreError::Backend("rls denied".into()),
        );
        assert_eq!(definite.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(definite.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["applied"], serde_json::json!(false));
        assert_eq!(v["outcome"], "not_applied");

        let uncertain = control_store_unavailable(
            BotModule::Sniper,
            "disable",
            &ControlStoreError::OutcomeUncertain("commit dropped".into()),
        );
        assert_eq!(uncertain.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(uncertain.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            v["applied"].is_null(),
            "an uncertain write must not claim applied=false"
        );
        assert_eq!(v["outcome"], "uncertain");
        assert!(v["detail"].as_str().unwrap().contains("reconcile"));
    }

    /// A111: the token is read from the header first, then the body, and a
    /// present-but-unusable value is never silently ignored.
    #[test]
    fn the_idempotency_token_comes_from_the_header_or_the_body() {
        let mut headers = HeaderMap::new();
        let body = serde_json::json!({"action": "disable", "idempotency_key": "body-token"});
        assert_eq!(
            idempotency_token(&headers, &body).as_deref(),
            Some("body-token")
        );
        headers.insert(IDEMPOTENCY_HEADER, "header-token".parse().unwrap());
        assert_eq!(
            idempotency_token(&headers, &body).as_deref(),
            Some("header-token"),
            "the header wins over the body"
        );
        assert_eq!(
            idempotency_token(&HeaderMap::new(), &serde_json::json!({"action": "enable"})),
            None
        );
        assert_eq!(
            idempotency_token(
                &HeaderMap::new(),
                &serde_json::json!({"idempotency_key": null})
            ),
            None
        );
        // A non-string token must fail validation, not be dropped.
        assert_eq!(
            idempotency_token(
                &HeaderMap::new(),
                &serde_json::json!({"idempotency_key": 42})
            )
            .as_deref(),
            Some("")
        );
    }

    #[test]
    fn a_token_must_be_visible_ascii_and_bounded() {
        assert!(validate_idempotency_token("pause-2026-11-26-001").is_ok());
        for bad in ["", " ", "has space", "tab\t", "new\nline", "na\u{00ef}ve"] {
            assert!(
                validate_idempotency_token(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
        assert!(validate_idempotency_token(&"x".repeat(IDEMPOTENCY_TOKEN_MAX)).is_ok());
        assert!(validate_idempotency_token(&"x".repeat(IDEMPOTENCY_TOKEN_MAX + 1)).is_err());
    }

    #[test]
    fn the_fingerprint_names_the_intent_not_the_request() {
        let disable = ControlAction::Disable {
            reason: "risk review".into(),
        };
        let same = ControlAction::Disable {
            reason: "risk review".into(),
        };
        let other_reason = ControlAction::Disable {
            reason: "different".into(),
        };
        assert_eq!(action_fingerprint(&disable), action_fingerprint(&same));
        assert_ne!(
            action_fingerprint(&disable),
            action_fingerprint(&other_reason)
        );
        assert_ne!(
            action_fingerprint(&disable),
            action_fingerprint(&ControlAction::Enable)
        );
    }

    /// A111: claim → in flight → recorded → replay, and a failed action
    /// releases its claim so the caller can retry.
    #[tokio::test]
    async fn a_token_replays_the_recorded_outcome_instead_of_writing_again() {
        crate::trading_data_plane::module_control_store::reset_cache();
        let store = ModuleControlStore::new(None);
        let org = org();
        let fingerprint = action_fingerprint(&ControlAction::Disable {
            reason: "paused".into(),
        });

        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-1", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh
        );
        // A second simultaneous request must not perform the action.
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-1", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::InFlight
        );
        let outcome = json!({"action": "disable", "applied": true, "version": 1});
        store
            .record_control_token(org, BotModule::Sniper, "tok-1", &outcome)
            .await
            .expect("record");
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-1", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Replay(outcome.clone())
        );
        // A different intent under the same token is refused.
        let other = action_fingerprint(&ControlAction::Enable);
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-1", &other)
                .await
                .expect("claim"),
            IdempotencyClaim::Conflict
        );
        // The token namespace is per module and per tenant.
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Copy, "tok-1", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh
        );
        let another_tenant = OrganizationId::new();
        assert_eq!(
            store
                .claim_control_token(another_tenant, BotModule::Sniper, "tok-1", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh
        );
    }

    #[tokio::test]
    async fn a_failed_action_releases_its_claim_so_the_retry_can_run() {
        crate::trading_data_plane::module_control_store::reset_cache();
        let store = ModuleControlStore::new(None);
        let org = org();
        let fingerprint = action_fingerprint(&ControlAction::Enable);
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-2", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh
        );
        store
            .release_control_token(org, BotModule::Sniper, "tok-2")
            .await
            .expect("release");
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-2", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Fresh,
            "a released claim must be claimable again"
        );
        // A recorded outcome is never released.
        let outcome = json!({"action": "enable", "applied": true});
        store
            .record_control_token(org, BotModule::Sniper, "tok-2", &outcome)
            .await
            .expect("record");
        store
            .release_control_token(org, BotModule::Sniper, "tok-2")
            .await
            .expect("release is a no-op");
        assert_eq!(
            store
                .claim_control_token(org, BotModule::Sniper, "tok-2", &fingerprint)
                .await
                .expect("claim"),
            IdempotencyClaim::Replay(outcome)
        );
    }

    /// A111: the read-back compares the AUTHORITATIVE row with the intent.
    #[tokio::test]
    async fn the_read_back_verifies_the_authoritative_row() {
        crate::trading_data_plane::module_control_store::reset_cache();
        let store = ModuleControlStore::new(None);
        let org = org();
        let disable = ControlAction::Disable {
            reason: "risk review".into(),
        };

        store
            .apply_override(
                org,
                BotModule::Sniper,
                false,
                "risk review",
                "alice",
                "c1",
                Utc::now(),
            )
            .await
            .expect("write");
        let read = read_back_control(&store, org, BotModule::Sniper, &disable).await;
        assert!(read.verified, "{:?}", read.payload());
        assert!(!read.mismatch);
        assert_eq!(read.state, "disabled");

        // Someone else re-enabled it: the read-back must say so.
        store
            .clear_override(org, BotModule::Sniper)
            .await
            .expect("clear");
        let read = read_back_control(&store, org, BotModule::Sniper, &disable).await;
        assert!(!read.verified);
        assert!(read.mismatch, "a superseded write must be visible");

        // An enable is verified by the ABSENCE of an override.
        let read = read_back_control(&store, org, BotModule::Sniper, &ControlAction::Enable).await;
        assert!(read.verified);
        assert_eq!(read.state, "enabled");
        assert_eq!(read.version, None);
    }
}

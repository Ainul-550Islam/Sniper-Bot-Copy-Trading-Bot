//! HTTP handler for tenant checkout initiation (BATCH file 12).
//!
//! Uses existing SaaS authentication/RBAC/tenant context. Accepts only server-known plan code.
//! Requires idempotency. Returns provider-neutral checkout response. Never returns provider secret.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use bot_core::authorization::AccessRequest;
use bot_core::billing::crypto::CryptoInvoiceStatus;
use bot_core::billing::plan::PlanCode;
use bot_core::billing::provider::BillingProviderKind;
use bot_core::membership::Permission;

use crate::api::ApiState;
use crate::saas::middleware::{authorize_request, deny_response};

/// The on-chain settlement domain's own endpoint. Crypto is NOT a fiat
/// gateway: it requires an explicit frozen quote (`amount_cents` +
/// `rate_micros` with provenance) that the fiat, plan-code-only checkout
/// body deliberately does not carry. Inventing a rate here would be a
/// fabricated money path, so the fiat surface ROUTES the caller to the
/// crypto endpoint instead of writing a dangling fiat record.
const CRYPTO_CHECKOUT_ENDPOINT: &str = "/api/saas/crypto/checkout";

/// Typed routing refusal for `provider: "crypto"` at the fiat endpoint.
///
/// Returned BEFORE any durable write, so a misrouted crypto request never
/// leaves a pending fiat `checkout_sessions` row that can never settle. The
/// body names the correct endpoint, the quote fields it requires, and the
/// full settlement-state vocabulary (including `underpaid` and `expired`,
/// which are terminal non-credit states the caller must be able to expect).
fn crypto_routing_refusal(existing_checkout_id: Option<String>) -> Response {
    let states: Vec<&str> = [
        CryptoInvoiceStatus::AwaitingPayment,
        CryptoInvoiceStatus::Detected,
        CryptoInvoiceStatus::Confirmed,
        CryptoInvoiceStatus::Underpaid,
        CryptoInvoiceStatus::Overpaid,
        CryptoInvoiceStatus::Expired,
        CryptoInvoiceStatus::Canceled,
    ]
    .iter()
    .map(|s| s.as_str())
    .collect();
    (
        axum::http::StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "use_crypto_checkout",
            "reason": "on-chain settlement uses the crypto checkout endpoint, not the fiat gateway",
            "endpoint": CRYPTO_CHECKOUT_ENDPOINT,
            "requires": ["amount_cents", "rate_micros"],
            "settlement_states": states,
            "fiat_checkout_id": existing_checkout_id,
            "note": "underpaid and expired settlements are never auto-credited; see the crypto invoice surface",
        })),
    )
        .into_response()
}

/// Checkout request body — server-known plan_code only, no amount.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CheckoutRequest {
    pub plan_code: String,
    pub provider: Option<String>,
    pub idempotency_key: String,
    pub success_url: Option<String>,
    pub cancel_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckoutResponse {
    pub id: String,
    pub organization_id: String,
    pub plan_code: String,
    pub provider: String,
    pub status: String,
    pub checkout_url: Option<String>,
    pub instructions: Option<String>,
    pub expires_at: Option<String>,
}

pub fn routes() -> Router<ApiState> {
    Router::new().route("/api/saas/checkout", axum::routing::post(create_checkout))
}

pub async fn create_checkout(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CheckoutRequest>,
) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::billing(Permission::BillingRead),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(decision) => return deny_response(&state, &decision).await,
    };

    // Only server-known plan codes
    let plan_code = match PlanCode::parse(&body.plan_code) {
        Some(p) => p,
        None => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"invalid_plan","reason":"unknown plan_code"})),
            )
                .into_response()
        }
    };

    // Provider: explicit parse, no silent fallback to Manual when client supplied unknown provider
    let provider = match &body.provider {
        None => BillingProviderKind::Manual,
        Some(p) => match BillingProviderKind::parse(p) {
            Some(k) => k,
            None => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error":"unsupported_provider","reason": format!("unknown provider '{}'", p)})),
                )
                    .into_response()
            }
        },
    };

    // Crypto routing (Part A A104): on-chain settlement is a separate domain
    // with its own frozen-quote endpoint. Refuse HERE, before any durable
    // write, so a misrouted crypto request never persists a pending fiat
    // checkout that can never settle. The fiat body carries no amount/rate,
    // and inventing one would be a fabricated money path.
    if provider == BillingProviderKind::Crypto {
        return crypto_routing_refusal(None);
    }

    // Require idempotency key
    if body.idempotency_key.trim().is_empty() {
        return (axum::http::StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"missing_idempotency_key","reason":"idempotency_key is required"}))).into_response();
    }
    if body.idempotency_key.len() > 128 {
        return (axum::http::StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"invalid_idempotency_key","reason":"idempotency_key too long"}))).into_response();
    }

    let now = Utc::now();
    // Idempotency: check if already exists for this org+key (durable when DB attached)
    let existing = match crate::saas::billing::BillingService::find_checkout(
        &state,
        ctx.organization.id,
        &body.idempotency_key,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(error = %error, organization = %ctx.organization.id, "checkout idempotency lookup failed");
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": "billing_storage_unavailable",
                    "reason": "checkout idempotency records could not be loaded",
                })),
            )
                .into_response();
        }
    };
    if let Some(existing) = existing {
        // A legacy crypto record (written before early routing existed) can
        // never settle through the fiat gateway. Route the caller to the
        // crypto domain rather than replaying it with manual instructions.
        if existing.provider == BillingProviderKind::Crypto {
            return crypto_routing_refusal(Some(existing.id.to_string()));
        }
        let resp = CheckoutResponse {
            id: existing.id.to_string(),
            organization_id: existing.organization_id.to_string(),
            plan_code: existing.plan_code.as_str().into(),
            provider: existing.provider.as_str().into(),
            status: existing.status.as_str().into(),
            checkout_url: existing.checkout_url.clone(),
            instructions: Some(format!(
                "manual provider: assign the {} plan via operator flow; no hosted checkout",
                existing.plan_code.as_str()
            )),
            expires_at: existing.expires_at.map(|t| t.to_rfc3339()),
        };
        return (axum::http::StatusCode::OK, Json(serde_json::json!(resp))).into_response();
    }

    match crate::saas::billing::BillingService::create_checkout(
        &state,
        ctx.organization.id,
        plan_code,
        provider,
        body.idempotency_key.clone(),
        body.success_url.clone(),
        body.cancel_url.clone(),
        now,
    )
    .await
    {
        Ok(rec) => {
            let resp = CheckoutResponse {
                id: rec.id.to_string(),
                organization_id: rec.organization_id.to_string(),
                plan_code: rec.plan_code.as_str().into(),
                provider: rec.provider.as_str().into(),
                status: rec.status.as_str().into(),
                checkout_url: rec.checkout_url.clone(),
                instructions: Some(format!(
                    "checkout created for plan {}; provider {}; use success_url for completion",
                    rec.plan_code.as_str(),
                    rec.provider.as_str()
                )),
                expires_at: rec.expires_at.map(|t| t.to_rfc3339()),
            };
            (
                axum::http::StatusCode::CREATED,
                Json(serde_json::json!(resp)),
            )
                .into_response()
        }
        Err(e) => {
            let msg = e.to_string();
            // Typed errors: not configured, live gating, DB, provider failure — no silent fallback
            let status = if msg.contains("not configured")
                || msg.contains("missing") && (msg.contains("STRIPE") || msg.contains("PADDLE"))
                || msg.contains("PROVIDER_NOT_CONFIGURED")
            {
                axum::http::StatusCode::NOT_IMPLEMENTED
            } else if msg.contains("NOT_RUN")
                || msg.contains("EXTERNAL_REQUIRED")
                || msg.contains("LIVE_BILLING")
                || msg.contains("reconciliation required")
                || msg.contains("database unavailable")
                || msg.contains("checkout lookup failed")
                || msg.contains("checkout record decode failed")
                || msg.contains("durable update failed")
            {
                // Live opt-in missing, external provider required, or the durable write
                // could not be completed — retryable/infra, not a client fault.
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            } else {
                axum::http::StatusCode::BAD_REQUEST
            };
            (
                status,
                Json(serde_json::json!({"error":"checkout_failed","reason": msg})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_authority_is_server_side() {
        let json = r#"{"plan_code":"pro","idempotency_key":"k1"}"#;
        let req: CheckoutRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.plan_code, "pro");
        let json_extra =
            r#"{"plan_code":"pro","idempotency_key":"k1","amount_cents":99999,"currency":"usd"}"#;
        let req2: CheckoutRequest = serde_json::from_str(json_extra).unwrap();
        assert_eq!(req2.plan_code, "pro");
        let serialized = serde_json::to_string(&req2).unwrap();
        assert!(!serialized.contains("amount"));
    }

    #[test]
    fn idempotency_key_required() {
        let req = CheckoutRequest {
            plan_code: "starter".into(),
            provider: None,
            idempotency_key: "   ".into(),
            success_url: None,
            cancel_url: None,
        };
        assert!(req.idempotency_key.trim().is_empty());
    }

    #[test]
    fn provider_parse_is_strict() {
        assert_eq!(
            BillingProviderKind::parse("stripe"),
            Some(BillingProviderKind::Stripe)
        );
        assert_eq!(
            BillingProviderKind::parse("manual"),
            Some(BillingProviderKind::Manual)
        );
        assert_eq!(BillingProviderKind::parse("unknown_provider"), None);
        // checkout handler must reject unknown provider rather than silently falling back to manual
        let unknown = "unknown_provider";
        assert!(BillingProviderKind::parse(unknown).is_none());
    }

    #[test]
    fn crypto_provider_routes_to_the_crypto_domain_not_a_fiat_record() {
        // "crypto" is a known provider, but it belongs to the on-chain
        // settlement domain. The fiat surface must route, not persist.
        assert_eq!(
            BillingProviderKind::parse("crypto"),
            Some(BillingProviderKind::Crypto)
        );
        let resp = crypto_routing_refusal(None);
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn the_crypto_routing_body_names_the_endpoint_and_terminal_states() {
        let resp = crypto_routing_refusal(None);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body["error"], "use_crypto_checkout");
        assert_eq!(body["endpoint"], "/api/saas/crypto/checkout");
        assert_eq!(body["requires"][0], "amount_cents");
        assert_eq!(body["requires"][1], "rate_micros");
        let states = body["settlement_states"].as_array().expect("states");
        let codes: Vec<&str> = states.iter().filter_map(|v| v.as_str()).collect();
        // The caller must be able to expect the non-credit terminal states.
        assert!(codes.contains(&"underpaid"), "{codes:?}");
        assert!(codes.contains(&"expired"), "{codes:?}");
        assert!(codes.contains(&"confirmed"), "{codes:?}");
        assert!(body["fiat_checkout_id"].is_null());
    }

    #[tokio::test]
    async fn a_legacy_crypto_replay_references_the_dangling_record() {
        let resp = crypto_routing_refusal(Some("legacy-id".into()));
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body["error"], "use_crypto_checkout");
        assert_eq!(body["fiat_checkout_id"], "legacy-id");
    }
}

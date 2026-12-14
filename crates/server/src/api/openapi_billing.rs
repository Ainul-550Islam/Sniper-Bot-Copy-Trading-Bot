//! OpenAPI schema definitions for billing endpoints (BATCH 2 file 17).
//!
//! Defines request/response/error schemas for checkout, invoices,
//! billing state, payment reconciliation, webhook behavior. Does not
//! expose internal DB structs directly.

use serde_json::{json, Value};

fn error_ref() -> Value {
    json!({ "$ref": "#/components/schemas/Error" })
}
fn ok_ref(schema: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{}", schema) })
}

/// Shared billing schemas.
pub fn billing_schemas() -> Value {
    json!({
        "CheckoutRequest": {
            "type": "object",
            "required": ["plan_code", "idempotency_key"],
            "properties": {
                "plan_code": { "type": "string", "enum": ["starter", "pro", "business", "enterprise"] },
                "provider": { "type": "string", "enum": ["manual", "stripe", "paddle"], "default": "manual" },
                "idempotency_key": { "type": "string", "minLength": 1, "maxLength": 128 },
                "success_url": { "type": "string", "format": "uri" },
                "cancel_url": { "type": "string", "format": "uri" }
            },
            "additionalProperties": false,
            "description": "Client supplies only plan_code + idempotency, never amount/currency."
        },
        "CheckoutResponse": {
            "type": "object",
            "required": ["id", "organization_id", "plan_code", "provider", "status"],
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "organization_id": { "type": "string", "format": "uuid" },
                "plan_code": { "type": "string" },
                "provider": { "type": "string" },
                "status": { "type": "string", "enum": ["pending", "open", "completed", "expired", "canceled"] },
                "checkout_url": { "type": ["string", "null"], "format": "uri" },
                "instructions": { "type": ["string", "null"] },
                "expires_at": { "type": ["string", "null"], "format": "date-time" }
            }
        },
        "CryptoRoutingRefusal": {
            "type": "object",
            "required": ["error", "reason", "endpoint", "requires", "settlement_states"],
            "properties": {
                "error": { "type": "string", "enum": ["use_crypto_checkout"] },
                "reason": { "type": "string" },
                "endpoint": { "type": "string", "enum": ["/api/saas/crypto/checkout"], "description": "The on-chain settlement domain's own endpoint." },
                "requires": { "type": "array", "items": { "type": "string" }, "description": "Frozen-quote fields the crypto endpoint requires (amount_cents, rate_micros)." },
                "settlement_states": { "type": "array", "items": { "type": "string", "enum": ["awaiting_payment", "detected", "confirmed", "underpaid", "overpaid", "expired", "canceled"] } },
                "fiat_checkout_id": { "type": ["string", "null"], "format": "uuid", "description": "A legacy dangling fiat checkout record, when replaying one; null for a fresh misroute." },
                "note": { "type": ["string", "null"] }
            },
            "description": "409 returned BEFORE any durable write when provider=crypto hits the fiat endpoint. Crypto is a separate domain; no fiat record is created and no rate is invented."
        },
        "InvoiceView": {
            "type": "object",
            "required": ["id", "organization_id", "provider", "status", "amount_cents", "currency"],
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "organization_id": { "type": "string", "format": "uuid" },
                "provider": { "type": "string", "enum": ["manual", "stripe", "paddle", "crypto"] },
                "provider_invoice_id": { "type": ["string", "null"] },
                "status": { "type": "string", "enum": ["draft", "open", "paid", "void", "uncollectible", "refunded"] },
                "amount_cents": { "type": "integer", "minimum": 0 },
                "amount_paid_cents": { "type": "integer" },
                "amount_due_cents": { "type": "integer" },
                "currency": { "type": "string", "pattern": "^[a-z]{3}$" },
                "period_start": { "type": ["string", "null"], "format": "date-time" },
                "period_end": { "type": ["string", "null"], "format": "date-time" },
                "hosted_url": { "type": ["string", "null"], "format": "uri" },
                "crypto_settlement": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/CryptoSettlementSummary" },
                        { "type": "null" }
                    ],
                    "description": "Newest linked on-chain settlement (A105), or null when none exists. Surfaces underpaid/expired terminal non-credit states. Tenant-scoped; never a cross-tenant oracle."
                }
            }
        },
        "CryptoSettlementSummary": {
            "type": "object",
            "required": ["status", "amount_raw", "amount_received_raw", "required_confirmations", "observed_confirmations", "expires_at", "reference", "linked_settlements"],
            "properties": {
                "status": { "type": "string", "enum": ["awaiting_payment", "detected", "confirmed", "underpaid", "overpaid", "expired", "canceled"] },
                "amount_raw": { "type": "string", "description": "Expected raw units as a STRING (avoids JS rounding past 2^53)." },
                "amount_received_raw": { "type": "string", "description": "Observed raw units as a STRING. Never assumed." },
                "required_confirmations": { "type": "integer", "minimum": 1 },
                "observed_confirmations": { "type": "integer", "minimum": 0 },
                "expires_at": { "type": "string", "format": "date-time" },
                "detected_at": { "type": ["string", "null"], "format": "date-time" },
                "confirmed_at": { "type": ["string", "null"], "format": "date-time" },
                "tx_signature": { "type": ["string", "null"] },
                "reference": { "type": "string" },
                "note": { "type": ["string", "null"], "description": "Human explanation for non-credit states (underpaid/expired/overpaid)." },
                "linked_settlements": { "type": "integer", "minimum": 1, "description": "How many crypto invoices link to this fiat invoice; the newest is shown." }
            },
            "description": "underpaid and expired are terminal and NEVER auto-credited; confirmed credits the linked fiat invoice in the same transaction as the observation."
        },
        "BillingState": {
            "type": "object",
            "required": ["organization_id", "subscription_status", "entitlement_active"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "subscription_status": { "type": ["string", "null"], "enum": ["active", "trialing", "past_due", "canceled", "suspended", "expired", null] },
                "provider": { "type": ["string", "null"] },
                "entitlement_active": { "type": "boolean" },
                "as_of": { "type": "string", "format": "date-time" }
            }
        },
        "ReconcileRequest": {
            "type": "object",
            "properties": {
                "provider": { "type": "string", "enum": ["stripe", "paddle", "manual"] },
                "provider_event_id": { "type": "string" },
                "event_kind": { "type": "string", "enum": ["payment_succeeded","payment_failed","subscription_created","subscription_updated","subscription_canceled","invoice_created","invoice_paid","invoice_failed","refund_created","unknown"] },
                "dry_run": { "type": "boolean", "default": false }
            },
            "additionalProperties": false
        },
        "ReconcileResponse": {
            "type": "object",
            "required": ["organization_id", "action", "reason"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "action": { "type": "string", "enum": ["no_op","update","suspend","restore","investigate"] },
                "reason": { "type": "string" },
                "idempotent": { "type": "boolean" },
                "decided_at": { "type": "string", "format": "date-time" },
                "internal_subscription_status": { "type": ["string","null"] },
                "provider_event_kind": { "type": "string" }
            }
        },
        // NOTE: `WebhookAck` is declared identically in the base document
        // and is kept there, so the two cannot drift apart.

        // --- Crypto (on-chain) settlement (batch 9) ---------------------
        "CryptoCheckoutRequest": {
            "type": "object",
            "required": ["amount_cents", "rate_micros"],
            "properties": {
                "amount_cents": { "type": "integer", "minimum": 1, "description": "Fiat amount in cents (integer money)." },
                "rate_micros": { "type": "integer", "minimum": 1, "description": "Frozen rate: fiat cents per WHOLE asset ×1e6. Provenance is stamped from billing.crypto.rate_source." },
                "invoice_id": { "type": ["string", "null"], "format": "uuid", "description": "Optional fiat invoice this settlement settles." }
            },
            "additionalProperties": false,
            "description": "Operator-supplied frozen quote. Integer money only; the rate is frozen at creation and never re-priced."
        },
        "CryptoInvoiceView": {
            "type": "object",
            "required": ["id", "organization_id", "chain", "asset", "asset_mint", "decimals", "pay_to", "amount_raw", "amount_received_raw", "reference", "status", "required_confirmations", "observed_confirmations", "expires_at", "created_at", "updated_at"],
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "organization_id": { "type": "string", "format": "uuid" },
                "invoice_id": { "type": ["string", "null"], "format": "uuid" },
                "checkout_session_id": { "type": ["string", "null"], "format": "uuid" },
                "chain": { "type": "string", "enum": ["solana"] },
                "asset": { "type": "string", "enum": ["SOL", "USDC"] },
                "asset_mint": { "type": "string" },
                "decimals": { "type": "integer", "minimum": 0, "maximum": 18 },
                "pay_to": { "type": "string", "description": "Receiving address (base58)." },
                "amount_raw": { "type": "string", "description": "Exact expected transfer in raw base units, as a STRING (avoids JS rounding past 2^53)." },
                "amount_received_raw": { "type": "string", "description": "Observed raw units, as a STRING. Never assumed." },
                "reference": { "type": "string", "description": "Unique payer memo/reference; globally unique so one payment cannot settle two invoices." },
                "status": { "type": "string", "enum": ["awaiting_payment", "detected", "confirmed", "underpaid", "overpaid", "expired", "canceled"] },
                "required_confirmations": { "type": "integer", "minimum": 1 },
                "observed_confirmations": { "type": "integer", "minimum": 0 },
                "tx_signature": { "type": ["string", "null"], "description": "Chain transaction that settled; globally unique when present." },
                "rate_micros": { "type": ["string", "null"], "description": "Frozen rate as a STRING." },
                "rate_source": { "type": ["string", "null"], "description": "Provenance of the frozen rate." },
                "expires_at": { "type": "string", "format": "date-time" },
                "detected_at": { "type": ["string", "null"], "format": "date-time" },
                "confirmed_at": { "type": ["string", "null"], "format": "date-time" },
                "created_at": { "type": "string", "format": "date-time" },
                "updated_at": { "type": "string", "format": "date-time" }
            },
            "description": "detected is NOT confirmed: credit requires required depth + exact amount + a named tx_signature."
        },
        "CryptoObserveRequest": {
            "type": "object",
            "required": ["tx_signature", "amount_received_raw", "confirmations"],
            "properties": {
                "tx_signature": { "type": "string", "minLength": 1 },
                "amount_received_raw": { "type": "integer", "minimum": 0, "description": "Observed raw base units (integer)." },
                "confirmations": { "type": "integer", "minimum": 0 },
                "observed_at": { "type": ["string", "null"], "format": "date-time" }
            },
            "additionalProperties": false,
            "description": "Owner-only live intake, gated behind billing.crypto.live_env. The observation is supplied by the caller, never fabricated."
        },
        "CryptoObserveResponse": {
            "type": "object",
            "required": ["outcome", "invoice"],
            "properties": {
                "outcome": { "type": "string", "enum": ["detected", "confirmed", "underpaid", "overpaid", "expired"] },
                "invoice": ok_ref("CryptoInvoiceView")
            }
        },
        "CryptoInvoiceList": {
            "type": "object",
            "required": ["organization_id", "invoices", "count"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "invoices": { "type": "array", "items": ok_ref("CryptoInvoiceView") },
                "count": { "type": "integer", "minimum": 0 }
            }
        },
    })
}

/// Paths contributed by billing.
pub fn billing_paths() -> Value {
    json!({
        // NOTE: `/api/saas/checkout` lives in the base document
        // (`saas::openapi`), which declares the full request body and the
        // 409/422 cases. One path, one source of truth.

        // NOTE: `/api/saas/invoices` lives in the base document, which also
        // declares 403/429. One path, one source of truth.
        "/api/saas/billing/reconcile": {
            "post": {
                "operationId": "saas.reconcileBilling",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "requestBody": { "required": true, "content": { "application/json": { "schema": ok_ref("ReconcileRequest") } } },
                "responses": {
                    "200": { "description": "Reconciliation decision (idempotent)", "content": { "application/json": { "schema": ok_ref("ReconcileResponse") } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" }
                }
            }
        },
        // NOTE: `/api/saas/billing/webhooks/{provider}` is deliberately NOT
        // declared here. The base document in `saas::openapi` already
        // declares it with a richer contract (422 and 501 responses, a
        // typed request body). Declaring it in both places made the
        // merge fail loudly rather than silently pick a winner; the base
        // document is the single source of truth for this path.

        // --- Crypto (on-chain) settlement (batch 9) ---------------------
        "/api/saas/crypto/checkout": {
            "post": {
                "operationId": "saas.cryptoCheckout",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "requestBody": { "required": true, "content": { "application/json": { "schema": ok_ref("CryptoCheckoutRequest") } } },
                "responses": {
                    "201": { "description": "Frozen crypto quote persisted (awaiting_payment).", "content": { "application/json": { "schema": ok_ref("CryptoInvoiceView") } } },
                    "400": { "description": "Bad quote input (zero/overflow/invalid rate or decimals).", "content": { "application/json": { "schema": error_ref() } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "409": { "description": "Crypto settlement is disabled.", "content": { "application/json": { "schema": error_ref() } } },
                    "503": { "description": "Adapter unverified or storage unavailable.", "content": { "application/json": { "schema": error_ref() } } }
                }
            }
        },
        "/api/saas/crypto/invoices": {
            "get": {
                "operationId": "saas.listCryptoInvoices",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "responses": {
                    "200": { "description": "Tenant-scoped crypto invoices (bounded).", "content": { "application/json": { "schema": ok_ref("CryptoInvoiceList") } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "503": { "description": "Storage unavailable.", "content": { "application/json": { "schema": error_ref() } } }
                }
            }
        },
        "/api/saas/crypto/invoices/{id}": {
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } }],
            "get": {
                "operationId": "saas.getCryptoInvoice",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "responses": {
                    "200": { "description": "Crypto invoice detail.", "content": { "application/json": { "schema": ok_ref("CryptoInvoiceView") } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Missing or cross-tenant (no existence oracle).", "content": { "application/json": { "schema": error_ref() } } },
                    "503": { "description": "Storage unavailable.", "content": { "application/json": { "schema": error_ref() } } }
                }
            }
        },
        "/api/saas/crypto/invoices/{id}/cancel": {
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } }],
            "post": {
                "operationId": "saas.cancelCryptoInvoice",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "responses": {
                    "200": { "description": "Invoice canceled.", "content": { "application/json": { "schema": ok_ref("CryptoInvoiceView") } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Missing or cross-tenant.", "content": { "application/json": { "schema": error_ref() } } },
                    "409": { "description": "Already in a terminal state.", "content": { "application/json": { "schema": error_ref() } } },
                    "503": { "description": "Storage unavailable.", "content": { "application/json": { "schema": error_ref() } } }
                }
            }
        },
        "/api/saas/crypto/invoices/{id}/observe": {
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } }],
            "post": {
                "operationId": "saas.observeCryptoInvoice",
                "tags": ["billing"],
                "security": [{"bearerAuth": []}],
                "requestBody": { "required": true, "content": { "application/json": { "schema": ok_ref("CryptoObserveRequest") } } },
                "responses": {
                    "200": { "description": "Observation applied by the pure state machine (detected/confirmed/underpaid/overpaid/expired).", "content": { "application/json": { "schema": ok_ref("CryptoObserveResponse") } } },
                    "400": { "description": "Malformed observation.", "content": { "application/json": { "schema": error_ref() } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "403": { "description": "Owner-only and live_env opt-in required.", "content": { "application/json": { "schema": error_ref() } } },
                    "404": { "description": "Missing or cross-tenant.", "content": { "application/json": { "schema": error_ref() } } },
                    "409": { "description": "Already in a terminal state.", "content": { "application/json": { "schema": error_ref() } } },
                    "503": { "description": "Adapter unverified or storage unavailable.", "content": { "application/json": { "schema": error_ref() } } }
                }
            }
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_do_not_expose_internal_db_structs() {
        let s = billing_schemas().to_string();
        for banned in ["secret_hash", "password_hash", "token_hash", "private_key"] {
            assert!(!s.contains(banned));
        }
        assert!(s.contains("CheckoutRequest"));
        assert!(s.contains("ReconcileResponse"));
    }

    #[test]
    fn checkout_request_has_no_amount_field() {
        let schema = &billing_schemas()["CheckoutRequest"];
        let props = schema["properties"].as_object().unwrap();
        assert!(!props.contains_key("amount_cents"));
        assert!(!props.contains_key("currency"));
        assert!(props.contains_key("plan_code"));
        assert!(props.contains_key("idempotency_key"));
    }
}

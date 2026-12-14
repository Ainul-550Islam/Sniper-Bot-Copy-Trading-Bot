//! HTTP handlers for on-chain (crypto) SaaS settlement (Part A batch 9).
//!
//! Crypto settlement is a SEPARATE domain from the fiat gateway: it watches
//! for a transfer carrying a unique reference and credits only at the
//! required confirmation depth. These routes expose the durable
//! `crypto_invoices` rows (migration 0086) through the pure
//! [`bot_core::billing::crypto`] state machine.
//!
//! Fail-closed rules enforced here:
//! * crypto is OFF by default — a disabled/unverified config is a typed
//!   refusal, never a silent manual checkout;
//! * every query is tenant-scoped (`WHERE organization_id = $1`) AND runs
//!   under RLS (`bot_app` + `app.org_id`); cross-tenant reads answer 404, not
//!   403, so the API is not an existence oracle;
//! * amounts are INTEGER raw units, serialized as STRINGS so a JavaScript
//!   client cannot round them past 2^53;
//! * applying a chain observation (the live-money intake) is OWNER-ONLY and
//!   gated behind the configured `live_env` opt-in — default off. Nothing
//!   here fabricates a chain read; the observation is supplied by the
//!   authenticated caller and applied by the pure state machine.
//!
//! A `confirmed` settlement is recorded durably; activating the linked fiat
//! invoice / entitlement is a downstream credit step that is deliberately
//! NOT wired in this batch (no new money path is invented here).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use bot_core::authorization::AccessRequest;
use bot_core::billing::crypto::{
    ChainObservation, CryptoError, CryptoInvoice, CryptoInvoiceStatus, CryptoSettlementAdapter,
    SolanaSettlementAdapter,
};
use bot_core::config::CryptoBillingConfig;
use bot_core::membership::{MembershipRole, Permission};
use bot_core::tenant::rls_context::TenantScope;

use crate::api::ApiState;
use crate::saas::middleware::{authorize_request, deny_response};

/// Columns selected for every crypto-invoice read (one source of truth).
const SELECT_COLS: &str = "id, organization_id, invoice_id, checkout_session_id, chain, asset, \
     asset_mint, decimals, pay_to, amount_raw, amount_received_raw, reference, status, \
     required_confirmations, observed_confirmations, tx_signature, rate_micros, rate_source, \
     expires_at, detected_at, confirmed_at, created_at, updated_at";

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/saas/crypto/checkout",
            axum::routing::post(create_checkout),
        )
        .route(
            "/api/saas/crypto/invoices",
            axum::routing::get(list_invoices),
        )
        .route(
            "/api/saas/crypto/invoices/:id",
            axum::routing::get(get_invoice),
        )
        .route(
            "/api/saas/crypto/invoices/:id/cancel",
            axum::routing::post(cancel_invoice),
        )
        .route(
            "/api/saas/crypto/invoices/:id/observe",
            axum::routing::post(observe_invoice),
        )
}

// ---------------------------------------------------------------------------
// Request bodies
// ---------------------------------------------------------------------------

/// Operator-supplied frozen quote. Integer money only: the fiat amount in
/// cents and the frozen rate (fiat cents per whole asset ×1e6). The rate
/// provenance is stamped from `billing.crypto.rate_source`, never guessed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CryptoCheckoutRequest {
    amount_cents: u64,
    rate_micros: u64,
    #[serde(default)]
    invoice_id: Option<Uuid>,
}

/// One observed chain payment, supplied by the authenticated owner intake.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CryptoObserveRequest {
    tx_signature: String,
    amount_received_raw: u64,
    confirmations: u32,
    #[serde(default)]
    observed_at: Option<chrono::DateTime<Utc>>,
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

async fn crypto_config(state: &ApiState) -> CryptoBillingConfig {
    state.shared.config_snapshot().await.billing.crypto
}

fn no_database() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "storage_unavailable", "reason": "no database attached"})),
    )
        .into_response()
}

fn storage_error(reason: impl Into<String>) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "storage_unavailable", "reason": reason.into()})),
    )
        .into_response()
}

fn bad_request(error: &str, reason: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": error, "reason": reason.into()})),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "not_found", "reason": "crypto invoice not found"})),
    )
        .into_response()
}

/// Map a domain refusal to an honest HTTP status.
fn crypto_error_response(e: CryptoError) -> Response {
    let (status, error, reason) = match e {
        CryptoError::NotConfigured => (
            StatusCode::CONFLICT,
            "crypto_billing_disabled",
            "crypto settlement is not enabled".to_string(),
        ),
        CryptoError::UnverifiedAdapter(msg) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "crypto_adapter_unverified",
            msg,
        ),
        CryptoError::InvalidRate => (
            StatusCode::BAD_REQUEST,
            "invalid_rate",
            "rate_micros must be positive and carry provenance".to_string(),
        ),
        CryptoError::InvalidDecimals => (
            StatusCode::BAD_REQUEST,
            "invalid_decimals",
            "decimals must be 0..=18".to_string(),
        ),
        CryptoError::Overflow => (
            StatusCode::BAD_REQUEST,
            "overflow",
            "the quoted raw amount does not fit a 64-bit integer".to_string(),
        ),
        CryptoError::ZeroAmount => (
            StatusCode::BAD_REQUEST,
            "zero_amount",
            "the quoted raw amount is zero".to_string(),
        ),
        CryptoError::InvalidObservation => (
            StatusCode::BAD_REQUEST,
            "invalid_observation",
            "the observation is malformed".to_string(),
        ),
        CryptoError::AlreadySettled => (
            StatusCode::CONFLICT,
            "already_settled",
            "the invoice is already in a terminal state".to_string(),
        ),
    };
    (status, Json(json!({"error": error, "reason": reason}))).into_response()
}

/// Build the verified adapter or return the typed refusal response.
fn verified_adapter(cfg: &CryptoBillingConfig) -> Result<SolanaSettlementAdapter, Response> {
    SolanaSettlementAdapter::from_config(cfg).map_err(crypto_error_response)
}

/// Serialize a row to JSON. BIGINT money/rate fields become STRINGS so a
/// JavaScript client cannot round them past 2^53.
fn map_crypto_row(row: &sqlx::postgres::PgRow) -> Result<Value, sqlx::Error> {
    let amount_raw: i64 = row.try_get("amount_raw")?;
    let amount_received_raw: i64 = row.try_get("amount_received_raw")?;
    let rate_micros: Option<i64> = row.try_get("rate_micros")?;
    Ok(json!({
        "id": row.try_get::<Uuid, _>("id")?.to_string(),
        "organization_id": row.try_get::<Uuid, _>("organization_id")?.to_string(),
        "invoice_id": row.try_get::<Option<Uuid>, _>("invoice_id")?.map(|v| v.to_string()),
        "checkout_session_id": row.try_get::<Option<Uuid>, _>("checkout_session_id")?.map(|v| v.to_string()),
        "chain": row.try_get::<String, _>("chain")?,
        "asset": row.try_get::<String, _>("asset")?,
        "asset_mint": row.try_get::<String, _>("asset_mint")?,
        "decimals": row.try_get::<i32, _>("decimals")?,
        "pay_to": row.try_get::<String, _>("pay_to")?,
        "amount_raw": amount_raw.to_string(),
        "amount_received_raw": amount_received_raw.to_string(),
        "reference": row.try_get::<String, _>("reference")?,
        "status": row.try_get::<String, _>("status")?,
        "required_confirmations": row.try_get::<i32, _>("required_confirmations")?,
        "observed_confirmations": row.try_get::<i32, _>("observed_confirmations")?,
        "tx_signature": row.try_get::<Option<String>, _>("tx_signature")?,
        "rate_micros": rate_micros.map(|v| v.to_string()),
        "rate_source": row.try_get::<Option<String>, _>("rate_source")?,
        "expires_at": row.try_get::<chrono::DateTime<Utc>, _>("expires_at")?,
        "detected_at": row.try_get::<Option<chrono::DateTime<Utc>>, _>("detected_at")?,
        "confirmed_at": row.try_get::<Option<chrono::DateTime<Utc>>, _>("confirmed_at")?,
        "created_at": row.try_get::<chrono::DateTime<Utc>, _>("created_at")?,
        "updated_at": row.try_get::<chrono::DateTime<Utc>, _>("updated_at")?,
    }))
}

/// Rebuild the pure settlement state from a durable row.
fn invoice_from_row(row: &sqlx::postgres::PgRow) -> Result<CryptoInvoice, String> {
    let amount_raw = u64::try_from(
        row.try_get::<i64, _>("amount_raw")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|_| "amount_raw out of range".to_string())?;
    let amount_received_raw = u64::try_from(
        row.try_get::<i64, _>("amount_received_raw")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|_| "amount_received_raw out of range".to_string())?;
    let required_confirmations = u32::try_from(
        row.try_get::<i32, _>("required_confirmations")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|_| "required_confirmations out of range".to_string())?;
    let observed_confirmations = u32::try_from(
        row.try_get::<i32, _>("observed_confirmations")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|_| "observed_confirmations out of range".to_string())?;
    let status_str: String = row.try_get("status").map_err(|e| e.to_string())?;
    let status = CryptoInvoiceStatus::parse(&status_str)
        .ok_or_else(|| format!("unknown status {status_str}"))?;
    Ok(CryptoInvoice {
        reference: row.try_get("reference").map_err(|e| e.to_string())?,
        amount_raw,
        required_confirmations,
        status,
        amount_received_raw,
        observed_confirmations,
        tx_signature: row.try_get("tx_signature").map_err(|e| e.to_string())?,
        expires_at: row.try_get("expires_at").map_err(|e| e.to_string())?,
        detected_at: row.try_get("detected_at").map_err(|e| e.to_string())?,
        confirmed_at: row.try_get("confirmed_at").map_err(|e| e.to_string())?,
    })
}

/// Pure interpretation of a live-gate env value. Default off: an
/// absent/empty/`0`/`false`/`off` value refuses live intake. Kept pure so
/// the test never mutates the process environment (which would race the
/// other env-sensitive tests in this binary).
fn live_gate_value_open(value: Option<&str>) -> bool {
    match value {
        Some(v) => {
            let t = v.trim().to_ascii_lowercase();
            !t.is_empty() && t != "0" && t != "false" && t != "off"
        }
        None => false,
    }
}

/// Whether the live-money opt-in (`live_env`) is explicitly enabled.
fn live_gate_open(cfg: &CryptoBillingConfig) -> bool {
    live_gate_value_open(std::env::var(&cfg.live_env).ok().as_deref())
}

/// Owner-only gate for the live settlement intake.
fn is_owner(ctx: &crate::saas::middleware::SaasContext) -> bool {
    ctx.authorization.platform_admin || ctx.authorization.role == MembershipRole::OrgOwner
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Create a frozen crypto quote and persist an awaiting-payment invoice.
async fn create_checkout(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CryptoCheckoutRequest>,
) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::manage(Permission::BillingManage),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(d) => return deny_response(&state, &d).await,
    };

    let cfg = crypto_config(&state).await;
    let adapter = match verified_adapter(&cfg) {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    if body.amount_cents == 0 {
        return bad_request("zero_amount", "amount_cents must be positive");
    }
    let quote = match adapter.quote(body.amount_cents, body.rate_micros, &cfg.rate_source) {
        Ok(q) => q,
        Err(e) => return crypto_error_response(e),
    };
    let amount_raw = match i64::try_from(quote.amount_raw) {
        Ok(v) => v,
        Err(_) => return crypto_error_response(CryptoError::Overflow),
    };
    let rate_micros = match i64::try_from(quote.rate_micros) {
        Ok(v) => v,
        Err(_) => return crypto_error_response(CryptoError::Overflow),
    };

    let Some(db) = state.db.clone() else {
        return no_database();
    };

    let org = ctx.organization_id();
    let id = Uuid::new_v4();
    let reference = format!("crypto-{}", Uuid::new_v4().simple());
    let now = Utc::now();
    let expires_at = now + Duration::seconds(cfg.invoice_ttl_secs as i64);
    let required_confirmations = i32::try_from(cfg.required_confirmations).unwrap_or(i32::MAX);

    let mut scope = match TenantScope::begin(db.pool(), org.as_uuid()).await {
        Ok(s) => s,
        Err(e) => return storage_error(format!("begin failed: {e}")),
    };
    // Batch 17: the caller-supplied link is a CLAIM, not an authority. Refuse
    // a checkout whose quoted cents disagree with the linked invoice before
    // any row is written — otherwise a one-cent quote could later credit a
    // thousand-dollar invoice.
    if let Err(refusal) = crate::saas::crypto_credit::check_checkout_link(
        scope.transaction(),
        org.as_uuid(),
        body.invoice_id,
        body.amount_cents,
    )
    .await
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "invoice_link_refused",
                "reason": refusal.as_str(),
            })),
        )
            .into_response();
    }
    let insert = sqlx::query(
        "INSERT INTO crypto_invoices \
         (id, organization_id, invoice_id, chain, asset, asset_mint, decimals, pay_to, \
          amount_raw, reference, status, required_confirmations, rate_micros, rate_source, expires_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'awaiting_payment',$11,$12,$13,$14)",
    )
    .bind(id)
    .bind(org.as_uuid())
    .bind(body.invoice_id)
    .bind(adapter.chain().as_str())
    .bind(adapter.asset().as_str())
    .bind(adapter.asset_mint())
    .bind(i32::from(adapter.decimals()))
    .bind(adapter.pay_to())
    .bind(amount_raw)
    .bind(&reference)
    .bind(required_confirmations)
    .bind(rate_micros)
    .bind(&quote.rate_source)
    .bind(expires_at)
    .execute(&mut **scope.transaction())
    .await;
    if let Err(e) = insert {
        return storage_error(format!("insert failed: {e}"));
    }
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLS} FROM crypto_invoices WHERE id=$1 AND organization_id=$2"
    ))
    .bind(id)
    .bind(org.as_uuid())
    .fetch_optional(&mut **scope.transaction())
    .await;
    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return storage_error(format!("readback failed: {e}")),
    };
    if let Err(e) = scope.commit().await {
        return storage_error(format!("commit failed: {e}"));
    }
    match map_crypto_row(&row) {
        Ok(val) => (StatusCode::CREATED, Json(val)).into_response(),
        Err(e) => storage_error(format!("decode failed: {e}")),
    }
}

/// List the tenant's crypto invoices (tenant-scoped, bounded).
async fn list_invoices(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::read(Permission::BillingRead),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(d) => return deny_response(&state, &d).await,
    };
    let Some(db) = state.db.clone() else {
        return no_database();
    };
    let org = ctx.organization_id();
    let rows = sqlx::query(&format!(
        "SELECT {SELECT_COLS} FROM crypto_invoices WHERE organization_id=$1 \
         ORDER BY created_at DESC, id DESC LIMIT 200"
    ))
    .bind(org.as_uuid())
    .fetch_all(db.pool())
    .await;
    let rows = match rows {
        Ok(r) => r,
        Err(e) => return storage_error(format!("list failed: {e}")),
    };
    let mut invoices = Vec::with_capacity(rows.len());
    for r in &rows {
        match map_crypto_row(r) {
            Ok(v) => invoices.push(v),
            Err(e) => return storage_error(format!("decode failed: {e}")),
        }
    }
    let count = invoices.len();
    (
        StatusCode::OK,
        Json(json!({
            "organization_id": org.to_string(),
            "invoices": invoices,
            "count": count,
        })),
    )
        .into_response()
}

/// Fetch one crypto invoice. 404 for both missing and cross-tenant.
async fn get_invoice(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::read(Permission::BillingRead),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(d) => return deny_response(&state, &d).await,
    };
    let Ok(invoice_id) = Uuid::parse_str(&id) else {
        return bad_request("invalid_invoice_id", "invoice id must be a uuid");
    };
    let Some(db) = state.db.clone() else {
        return no_database();
    };
    let org = ctx.organization_id();
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLS} FROM crypto_invoices WHERE id=$1 AND organization_id=$2"
    ))
    .bind(invoice_id)
    .bind(org.as_uuid())
    .fetch_optional(db.pool())
    .await;
    match row {
        Ok(Some(r)) => match map_crypto_row(&r) {
            Ok(val) => (StatusCode::OK, Json(val)).into_response(),
            Err(e) => storage_error(format!("decode failed: {e}")),
        },
        Ok(None) => not_found(),
        Err(e) => storage_error(format!("fetch failed: {e}")),
    }
}

/// Cancel an awaiting/detected invoice (operator action). Terminal states
/// are refused with 409.
async fn cancel_invoice(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::manage(Permission::BillingManage),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(d) => return deny_response(&state, &d).await,
    };
    let Ok(invoice_id) = Uuid::parse_str(&id) else {
        return bad_request("invalid_invoice_id", "invoice id must be a uuid");
    };
    let Some(db) = state.db.clone() else {
        return no_database();
    };
    let org = ctx.organization_id();
    let mut scope = match TenantScope::begin(db.pool(), org.as_uuid()).await {
        Ok(s) => s,
        Err(e) => return storage_error(format!("begin failed: {e}")),
    };
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLS} FROM crypto_invoices WHERE id=$1 AND organization_id=$2"
    ))
    .bind(invoice_id)
    .bind(org.as_uuid())
    .fetch_optional(&mut **scope.transaction())
    .await;
    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return storage_error(format!("fetch failed: {e}")),
    };
    let mut invoice = match invoice_from_row(&row) {
        Ok(i) => i,
        Err(e) => return storage_error(format!("decode failed: {e}")),
    };
    if !invoice.cancel() {
        return crypto_error_response(CryptoError::AlreadySettled);
    }
    let now = Utc::now();
    let update = sqlx::query(
        "UPDATE crypto_invoices SET status='canceled', updated_at=$3 \
         WHERE id=$1 AND organization_id=$2",
    )
    .bind(invoice_id)
    .bind(org.as_uuid())
    .bind(now)
    .execute(&mut **scope.transaction())
    .await;
    if let Err(e) = update {
        return storage_error(format!("update failed: {e}"));
    }
    if let Err(e) = scope.commit().await {
        return storage_error(format!("commit failed: {e}"));
    }
    let mut val = match map_crypto_row(&row) {
        Ok(v) => v,
        Err(e) => return storage_error(format!("decode failed: {e}")),
    };
    val["status"] = json!("canceled");
    val["updated_at"] = json!(now);
    (StatusCode::OK, Json(val)).into_response()
}

/// Apply one chain observation (the live-money intake). OWNER-ONLY and
/// gated behind the `live_env` opt-in. The observation is supplied by the
/// caller and applied by the pure state machine — never fabricated.
async fn observe_invoice(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CryptoObserveRequest>,
) -> Response {
    let ctx = match authorize_request(
        &state,
        &headers,
        AccessRequest::manage(Permission::BillingManage),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(d) => return deny_response(&state, &d).await,
    };
    // Owner-only: a non-owner billing admin may quote/cancel but may not
    // drive the live settlement intake.
    if !is_owner(&ctx) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "owner_only", "reason": "live settlement intake requires the organization owner"})),
        )
            .into_response();
    }
    let cfg = crypto_config(&state).await;
    if !live_gate_open(&cfg) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "live_billing_not_enabled",
                "reason": format!("set {} to opt into live settlement intake", cfg.live_env),
            })),
        )
            .into_response();
    }
    if let Err(resp) = verified_adapter(&cfg) {
        return resp;
    }
    let Ok(invoice_id) = Uuid::parse_str(&id) else {
        return bad_request("invalid_invoice_id", "invoice id must be a uuid");
    };
    let Some(db) = state.db.clone() else {
        return no_database();
    };
    let org = ctx.organization_id();
    let mut scope = match TenantScope::begin(db.pool(), org.as_uuid()).await {
        Ok(s) => s,
        Err(e) => return storage_error(format!("begin failed: {e}")),
    };
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLS} FROM crypto_invoices WHERE id=$1 AND organization_id=$2"
    ))
    .bind(invoice_id)
    .bind(org.as_uuid())
    .fetch_optional(&mut **scope.transaction())
    .await;
    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return storage_error(format!("fetch failed: {e}")),
    };
    let mut invoice = match invoice_from_row(&row) {
        Ok(i) => i,
        Err(e) => return storage_error(format!("decode failed: {e}")),
    };
    let now = Utc::now();
    let obs = ChainObservation {
        tx_signature: body.tx_signature.clone(),
        amount_received_raw: body.amount_received_raw,
        confirmations: body.confirmations,
        observed_at: body.observed_at.unwrap_or(now),
    };
    let outcome = match invoice.apply_observation(&obs, now) {
        Ok(o) => o,
        Err(e) => return crypto_error_response(e),
    };
    let received = match i64::try_from(invoice.amount_received_raw) {
        Ok(v) => v,
        Err(_) => return crypto_error_response(CryptoError::Overflow),
    };
    let observed_conf = i32::try_from(invoice.observed_confirmations).unwrap_or(i32::MAX);
    let update = sqlx::query(
        "UPDATE crypto_invoices SET status=$3, amount_received_raw=$4, observed_confirmations=$5, \
         tx_signature=$6, detected_at=$7, confirmed_at=$8, updated_at=$9 \
         WHERE id=$1 AND organization_id=$2",
    )
    .bind(invoice_id)
    .bind(org.as_uuid())
    .bind(invoice.status.as_str())
    .bind(received)
    .bind(observed_conf)
    .bind(&invoice.tx_signature)
    .bind(invoice.detected_at)
    .bind(invoice.confirmed_at)
    .bind(now)
    .execute(&mut **scope.transaction())
    .await;
    if let Err(e) = update {
        return storage_error(format!("update failed: {e}"));
    }
    // Batch 17: a confirmed settlement credits its linked fiat invoice in the
    // SAME transaction, so "confirmed" and "paid" commit together. A refusal
    // is reported and leaves the fiat row untouched (the observation is still
    // a fact); a database error rolls the whole observation back rather than
    // committing a confirmation whose credit silently failed.
    let credit = match crate::saas::crypto_credit::credit_in_transaction(
        scope.transaction(),
        org.as_uuid(),
        &row,
        &invoice,
    )
    .await
    {
        Ok(report) => report,
        Err(e) => return storage_error(format!("credit failed: {e}")),
    };
    if let Err(e) = scope.commit().await {
        return storage_error(format!("commit failed: {e}"));
    }
    let mut val = match map_crypto_row(&row) {
        Ok(v) => v,
        Err(e) => return storage_error(format!("decode failed: {e}")),
    };
    val["status"] = json!(invoice.status.as_str());
    val["amount_received_raw"] = json!(received.to_string());
    val["observed_confirmations"] = json!(observed_conf);
    val["tx_signature"] = json!(invoice.tx_signature);
    val["detected_at"] = json!(invoice.detected_at);
    val["confirmed_at"] = json!(invoice.confirmed_at);
    val["updated_at"] = json!(now);
    (
        StatusCode::OK,
        Json(json!({
            "outcome": outcome.as_str(),
            "invoice": val,
            "credit": credit.to_json(),
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_cfg() -> CryptoBillingConfig {
        CryptoBillingConfig {
            enabled: true,
            chain: "solana".into(),
            asset: "USDC".into(),
            pay_to: bs58::encode([3u8; 32]).into_string(),
            asset_mint: bs58::encode([7u8; 32]).into_string(),
            decimals: 6,
            required_confirmations: 2,
            invoice_ttl_secs: 3_600,
            rate_source: "fixture:usdc=1.00".into(),
            live_env: "LIVE_BILLING_TEST_CRYPTO".into(),
        }
    }

    #[test]
    fn disabled_config_is_a_typed_refusal_not_a_manual_checkout() {
        let mut cfg = enabled_cfg();
        cfg.enabled = false;
        let resp = verified_adapter(&cfg).unwrap_err();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn unverified_pay_to_is_refused() {
        let mut cfg = enabled_cfg();
        cfg.pay_to = "not-base58".into();
        let resp = verified_adapter(&cfg).unwrap_err();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn live_gate_is_off_by_default_and_refuses_falsy_values() {
        // Pure: no process-env mutation, so this cannot race the other
        // env-sensitive tests in the binary.
        assert!(!live_gate_value_open(None));
        for falsy in ["", "0", "false", "off", "OFF", "  "] {
            assert!(
                !live_gate_value_open(Some(falsy)),
                "{falsy:?} must not open the gate"
            );
        }
        for truthy in ["1", "true", "on", "yes", "LIVE"] {
            assert!(
                live_gate_value_open(Some(truthy)),
                "{truthy:?} must open the gate"
            );
        }
    }

    #[test]
    fn checkout_request_rejects_unknown_fields_and_requires_integers() {
        let ok: CryptoCheckoutRequest =
            serde_json::from_str(r#"{"amount_cents":15000,"rate_micros":100000000}"#).unwrap();
        assert_eq!(ok.amount_cents, 15000);
        assert!(ok.invoice_id.is_none());
        // Unknown field is refused (deny_unknown_fields).
        assert!(serde_json::from_str::<CryptoCheckoutRequest>(
            r#"{"amount_cents":1,"rate_micros":1,"currency":"usd"}"#
        )
        .is_err());
        // A float amount is refused — integer money only.
        assert!(serde_json::from_str::<CryptoCheckoutRequest>(
            r#"{"amount_cents":1.5,"rate_micros":1}"#
        )
        .is_err());
    }

    #[test]
    fn observe_request_requires_a_signature_and_integer_amount() {
        let ok: CryptoObserveRequest = serde_json::from_str(
            r#"{"tx_signature":"sig","amount_received_raw":1000000,"confirmations":2}"#,
        )
        .unwrap();
        assert_eq!(ok.amount_received_raw, 1_000_000);
        assert!(ok.observed_at.is_none());
        assert!(serde_json::from_str::<CryptoObserveRequest>(
            r#"{"tx_signature":"sig","amount_received_raw":1.5,"confirmations":2}"#
        )
        .is_err());
    }

    #[test]
    fn crypto_error_statuses_are_honest() {
        assert_eq!(
            crypto_error_response(CryptoError::NotConfigured).status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            crypto_error_response(CryptoError::AlreadySettled).status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            crypto_error_response(CryptoError::InvalidRate).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            crypto_error_response(CryptoError::UnverifiedAdapter("x".into())).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

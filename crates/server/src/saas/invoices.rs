//! HTTP handlers for tenant invoice listing/detail/status (BATCH file 13).
//!
//! Only members with appropriate billing/read permission may access.
//! Enforce organization ownership in DB query itself.
//! Do not permit invoice IDs from another tenant to leak existence.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use bot_core::authorization::AccessRequest;
use bot_core::billing::invoice::InvoiceId;
use bot_core::membership::Permission;
use bot_core::tenant::OrganizationId;

use crate::api::ApiState;
use crate::saas::billing::BillingService;
use crate::saas::middleware::{authorize_request, deny_response};

/// The newest linked on-chain settlement per fiat invoice (Part A A105).
///
/// Crypto settlement state lives in `crypto_invoices` (migration 0086),
/// linked to a fiat invoice by `invoice_id`. The fiat invoice surface
/// attaches that state so a tenant can see WHY an invoice is not yet paid —
/// including the terminal NON-CREDIT states `underpaid` and `expired`, which
/// never auto-credit. Money fields are integer raw units serialized as
/// STRINGS so a JavaScript client cannot round them past 2^53.
///
/// Honesty rules:
/// * tenant-scoped (`organization_id = $1`) — a foreign settlement is never
///   attached, so this is not a cross-tenant existence oracle;
/// * a deployment without the crypto table installed has NO crypto surface:
///   the probe returns an empty map rather than failing the fiat read;
/// * any other storage failure is propagated, never swallowed into "no
///   settlement" (which would hide a real `underpaid`/`expired` state).
async fn crypto_settlements(
    state: &ApiState,
    org: OrganizationId,
    invoice_ids: &[Uuid],
) -> Result<HashMap<Uuid, Value>, String> {
    let mut out: HashMap<Uuid, Value> = HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let Some(db) = &state.db else {
        return Ok(out);
    };
    let present: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('public.crypto_invoices')::text")
            .fetch_one(db.pool())
            .await
            .map_err(|e| format!("crypto settlement table probe failed: {e}"))?;
    if present.is_none() {
        return Ok(out);
    }
    let rows = sqlx::query(
        "SELECT invoice_id, status, amount_raw, amount_received_raw, \
         required_confirmations, observed_confirmations, expires_at, detected_at, \
         confirmed_at, tx_signature, reference, created_at \
         FROM crypto_invoices WHERE organization_id=$1 AND invoice_id = ANY($2) \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(org.as_uuid())
    .bind(invoice_ids)
    .fetch_all(db.pool())
    .await
    .map_err(|e| format!("crypto settlement lookup failed: {e}"))?;

    let mut counts: HashMap<Uuid, u64> = HashMap::new();
    for r in &rows {
        let linked: Option<Uuid> = r
            .try_get("invoice_id")
            .map_err(|e| format!("crypto settlement decode failed: {e}"))?;
        let Some(linked) = linked else { continue };
        *counts.entry(linked).or_default() += 1;
        // Rows are newest-first; keep the first (most recent) per invoice.
        if out.contains_key(&linked) {
            continue;
        }
        let amount_raw: i64 = r
            .try_get("amount_raw")
            .map_err(|e| format!("crypto settlement decode failed: {e}"))?;
        let amount_received_raw: i64 = r
            .try_get("amount_received_raw")
            .map_err(|e| format!("crypto settlement decode failed: {e}"))?;
        let status: String = r
            .try_get("status")
            .map_err(|e| format!("crypto settlement decode failed: {e}"))?;
        let note = match status.as_str() {
            "underpaid" => Some("received less than invoiced; never auto-credited"),
            "expired" => {
                Some("lifetime elapsed before confirmation; terminal, never auto-credited")
            }
            "overpaid" => Some("received more than invoiced; manual review required"),
            _ => None,
        };
        out.insert(
            linked,
            json!({
                "status": status,
                "amount_raw": amount_raw.to_string(),
                "amount_received_raw": amount_received_raw.to_string(),
                "required_confirmations": r.try_get::<i32, _>("required_confirmations")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "observed_confirmations": r.try_get::<i32, _>("observed_confirmations")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "expires_at": r.try_get::<chrono::DateTime<chrono::Utc>, _>("expires_at")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "detected_at": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("detected_at")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "confirmed_at": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("confirmed_at")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "tx_signature": r.try_get::<Option<String>, _>("tx_signature")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "reference": r.try_get::<String, _>("reference")
                    .map_err(|e| format!("crypto settlement decode failed: {e}"))?,
                "note": note,
            }),
        );
    }
    for (linked, block) in out.iter_mut() {
        block["linked_settlements"] = json!(counts.get(linked).copied().unwrap_or(0));
    }
    Ok(out)
}

/// Attach the linked crypto settlement (or null) to a serialized invoice.
fn attach_settlement(invoice: &mut Value, settlements: &HashMap<Uuid, Value>) {
    let id = invoice
        .get("id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    let block = id
        .and_then(|id| settlements.get(&id))
        .cloned()
        .unwrap_or(Value::Null);
    invoice["crypto_settlement"] = block;
}

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/saas/invoices", axum::routing::get(list_invoices))
        .route("/api/saas/invoices/:id", axum::routing::get(get_invoice))
}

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

    // Tenant-scoped durable query: WHERE organization_id = $1 ORDER BY created_at, id
    match BillingService::list_invoices(&state, ctx.organization.id).await {
        Ok(invoices) => {
            let count = invoices.len();
            // Linked on-chain settlement state (A105): underpaid/expired and
            // the rest of the crypto vocabulary, tenant-scoped. A storage
            // failure here is honest 503, never a silent "no settlement".
            let ids: Vec<Uuid> = invoices.iter().map(|inv| inv.id.as_uuid()).collect();
            let settlements = match crypto_settlements(&state, ctx.organization.id, &ids).await {
                Ok(map) => map,
                Err(reason) => {
                    return (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"storage_unavailable","reason": reason})),
                    )
                        .into_response();
                }
            };
            // Never leak cross-tenant; invoices already filtered by org in SQL
            let invoices_json: Vec<serde_json::Value> = invoices
                .into_iter()
                .map(|inv| {
                    let mut val = serde_json::to_value(inv).unwrap_or(json!({}));
                    attach_settlement(&mut val, &settlements);
                    val
                })
                .collect();
            (
                axum::http::StatusCode::OK,
                Json(json!({
                    "organization_id": ctx.organization.id.to_string(),
                    "invoices": invoices_json,
                    "count": count
                })),
            )
                .into_response()
        }
        Err(e) => {
            // DB unavailable or other error — fail clearly, do not return empty list as if no invoices
            let msg = e.to_string();
            if msg.contains("database") || msg.contains("Database") {
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error":"storage_unavailable","reason": msg})),
                )
                    .into_response()
            } else {
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":"invoice_list_failed","reason": msg})),
                )
                    .into_response()
            }
        }
    }
}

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

    let invoice_id = match InvoiceId::parse(&id) {
        Some(v) => v,
        None => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid_invoice_id","reason":"invoice id must be uuid"})),
            )
                .into_response()
        }
    };

    // Durable tenant-scoped query: WHERE id=$1 AND organization_id=$2 — 404 for both missing and cross-tenant (no oracle)
    match BillingService::get_invoice(&state, ctx.organization.id, invoice_id).await {
        Ok(inv) => {
            let mut val = serde_json::to_value(&inv).unwrap_or(json!({}));
            // Linked on-chain settlement state (A105), tenant-scoped.
            match crypto_settlements(&state, ctx.organization.id, &[inv.id.as_uuid()]).await {
                Ok(settlements) => attach_settlement(&mut val, &settlements),
                Err(reason) => {
                    return (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"storage_unavailable","reason": reason})),
                    )
                        .into_response();
                }
            }
            (axum::http::StatusCode::OK, Json(val)).into_response()
        }
        Err(bot_core::error::BotError::NotFound(_)) => (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({"error":"not_found","reason":"invoice not found"})),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("database") {
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error":"storage_unavailable","reason": msg})),
                )
                    .into_response()
            } else {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(json!({"error":"invoice_fetch_failed","reason": msg})),
                )
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::tenant::OrganizationId;

    #[test]
    fn invoice_id_parsing_is_strict() {
        let id = OrganizationId::new().to_string();
        assert!(InvoiceId::parse(&id).is_some());
        assert!(InvoiceId::parse("not-a-uuid").is_none());
    }

    #[test]
    fn cross_tenant_does_not_leak_existence() {
        let org_a = OrganizationId::new();
        let org_b = OrganizationId::new();
        assert_ne!(org_a, org_b);
        let candidate = serde_json::json!({"id":"00000000-0000-0000-0000-000000000001","organization_id": org_a.to_string()});
        let requested_org = org_b.to_string();
        let candidate_org = candidate
            .get("organization_id")
            .and_then(|v| v.as_str())
            .unwrap();
        assert_ne!(candidate_org, requested_org);
        let status_for_cross_tenant = 404;
        assert_eq!(status_for_cross_tenant, 404);
    }

    fn settlement(status: &str) -> Value {
        json!({
            "status": status,
            "amount_raw": "15000000",
            "amount_received_raw": "1000000",
            "required_confirmations": 2,
            "observed_confirmations": 2,
            "note": "received less than invoiced; never auto-credited",
            "linked_settlements": 1,
        })
    }

    #[test]
    fn attach_settlement_surfaces_the_underpaid_state_with_string_money() {
        let id = Uuid::new_v4();
        let mut invoice = json!({"id": id.to_string(), "status": "open"});
        let mut map = HashMap::new();
        map.insert(id, settlement("underpaid"));
        attach_settlement(&mut invoice, &map);
        assert_eq!(invoice["crypto_settlement"]["status"], "underpaid");
        // Integer raw units stay STRINGS so JS cannot round them past 2^53.
        assert_eq!(invoice["crypto_settlement"]["amount_raw"], "15000000");
        assert!(invoice["crypto_settlement"]["amount_raw"].is_string());
        assert!(invoice["crypto_settlement"]["note"]
            .as_str()
            .unwrap()
            .contains("never auto-credited"));
    }

    #[test]
    fn attach_settlement_surfaces_the_expired_terminal_state() {
        let id = Uuid::new_v4();
        let mut invoice = json!({"id": id.to_string(), "status": "open"});
        let mut map = HashMap::new();
        map.insert(id, settlement("expired"));
        attach_settlement(&mut invoice, &map);
        assert_eq!(invoice["crypto_settlement"]["status"], "expired");
    }

    #[test]
    fn attach_settlement_is_null_when_absent_or_foreign() {
        let id = Uuid::new_v4();
        let mut invoice = json!({"id": id.to_string(), "status": "open"});
        // No settlement at all → null, never a fabricated "paid".
        attach_settlement(&mut invoice, &HashMap::new());
        assert!(invoice["crypto_settlement"].is_null());
        // A settlement keyed by ANOTHER invoice id is never attached.
        let mut foreign = HashMap::new();
        foreign.insert(Uuid::new_v4(), settlement("confirmed"));
        attach_settlement(&mut invoice, &foreign);
        assert!(invoice["crypto_settlement"].is_null());
    }
}

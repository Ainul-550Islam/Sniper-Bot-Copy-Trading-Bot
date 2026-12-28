//! Operator read of STRICT fee projections (KNOWN-LIMITATIONS #49).
//!
//! Unlike `/api/saas/platform-revenue` (the realized revenue ledger), this
//! surface reports the assessed projection journal ONLY when the whole
//! tenant/mode/asset scope passes the strict intent-link gate in ONE
//! `REPEATABLE READ READ ONLY` snapshot. Any legacy unlinked row in the scope
//! makes the entire scope a 409 refusal — there is deliberately no permissive
//! fallback and no silent partial total. The response says plainly that these
//! figures are projections, NOT settled revenue or cash receipts.

use axum::http::StatusCode;
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
    Json, Router,
};
use bot_core::trading_repository::platform_fee::TenantFeeProjectionStore;
use bot_core::trading_repository::TradingQueryScope;
use serde_json::json;

use super::platform_revenue::{
    bad_request, mode_label, operator_context, surface_label, RevenueQuery,
};
use super::strict_fee_projection_guard::{classify_strict_report_error, StrictReportErrorPolicy};
use crate::api::ApiState;

pub fn routes() -> Router<ApiState> {
    Router::new().route(
        "/api/saas/fee-projections/strict",
        axum::routing::get(strict_projection_totals),
    )
}

/// Strict per-surface projected fee totals for one tenant/mode/asset.
pub async fn strict_projection_totals(
    State(state): State<ApiState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<RevenueQuery>,
) -> Response {
    // Operator-only + explicit tenant + explicit mode, shared with the
    // realized revenue surface so the two cannot drift in authorization.
    let (org, mode) = match operator_context(&state, &headers, &q).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    let asset = match q.asset.as_deref().map(str::trim) {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => return bad_request("invalid_asset", "asset is required (e.g. SOL, USDC)"),
    };
    let Some(db) = state.db.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "storage_unavailable", "reason": "no database attached"})),
        )
            .into_response();
    };
    let store = TenantFeeProjectionStore::new(db).with_strict_intent_link();
    match store
        .totals_by_surface_strict(&TradingQueryScope::new(org), mode, &asset)
        .await
    {
        Ok(rows) => {
            let surfaces: Vec<_> = rows
                .iter()
                .map(|r| {
                    json!({
                        "surface": surface_label(r.0),
                        // i128 as a STRING: a JSON number would be rounded by
                        // a JavaScript client past 2^53.
                        "fee_micros": r.1.to_string(),
                    })
                })
                .collect();
            Json(json!({
                "organization_id": org.to_string(),
                "mode": mode_label(mode),
                "asset": asset,
                "evidence": "projection_only_not_settlement",
                "strict_intent_link": true,
                "surfaces": surfaces,
            }))
            .into_response()
        }
        Err(e) => match classify_strict_report_error(e.as_str()) {
            StrictReportErrorPolicy::ConflictUnlinked => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "unlinked_fee_projection",
                    "reason": "strict projection scope refused: a legacy unlinked row exists in this tenant/mode/asset scope"
                })),
            )
                .into_response(),
            StrictReportErrorPolicy::ValidationRejected => bad_request(
                "invalid_asset",
                "asset is required (e.g. SOL, USDC)",
            ),
            StrictReportErrorPolicy::StorageUnavailable
            | StrictReportErrorPolicy::NeverPublish => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "storage_error", "reason": e.to_string()})),
            )
                .into_response(),
        },
    }
}

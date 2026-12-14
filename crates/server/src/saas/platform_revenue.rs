//! Operator read of REALIZED platform revenue (migration 0081).
//!
//! What this surface is: a platform-scope operator asking "what did this
//! tenant actually pay us, proven by a confirmed fill or a realized
//! settlement?". What it is not: a projection of assessed fees, a forecast,
//! or a payout instruction.
//!
//! Rules enforced here:
//! * **Operator only.** A tenant session is refused with `operator_only`;
//!   revenue is the operator's book, not a tenant-visible number.
//! * **Explicit tenant.** The organization is a required parameter; there is
//!   no "all tenants" aggregate that could leak one tenant's economics into
//!   another's view.
//! * **Paper is labelled.** `mode` is required, so a paper model can never be
//!   read as live money by omission.
//! * **Bounded export.** `csv_max_rows = 0` refuses the export outright; a
//!   requested limit above the ceiling is clamped, and the response says what
//!   was clamped.
//! * **CSV is escaped and defanged.** Fields are quoted, and a value that
//!   would start a spreadsheet formula is prefixed, so an intent id or a
//!   reference cannot execute in Excel.

use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
    Json, Router,
};
use bot_core::authorization::AccessRequest;
use bot_core::membership::Permission;
use bot_core::models::ExecutionMode;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::platform_revenue::{RealizedRevenue, TenantRevenueLedger};
use bot_core::trading_repository::TradingQueryScope;
use serde::Deserialize;
use serde_json::json;

use crate::api::ApiState;
use crate::saas::middleware::{authorize_request, deny_response};

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/saas/platform-revenue", axum::routing::get(totals))
        .route(
            "/api/saas/platform-revenue/export",
            axum::routing::get(export),
        )
}

#[derive(Debug, Deserialize)]
pub struct RevenueQuery {
    /// The tenant whose realized revenue is being read. Required.
    pub organization_id: Option<String>,
    /// `paper` | `simulate` | `live`. Required: no implicit mode.
    pub mode: Option<String>,
    /// Quote asset the micros are denominated in (totals only).
    pub asset: Option<String>,
    /// Export row count; clamped to `[platform_revenue].csv_max_rows`.
    pub limit: Option<i64>,
}

fn parse_mode(raw: Option<&str>) -> Result<ExecutionMode, &'static str> {
    match raw.map(str::trim) {
        Some("paper") => Ok(ExecutionMode::Paper),
        Some("simulate") => Ok(ExecutionMode::Simulate),
        Some("live") => Ok(ExecutionMode::Live),
        Some(_) => Err("mode must be paper, simulate or live"),
        None => Err("mode is required (paper, simulate or live)"),
    }
}

fn bad_request(error: &str, reason: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": error, "reason": reason})),
    )
        .into_response()
}

/// Authorize an operator and resolve the explicit tenant + mode.
async fn operator_context(
    state: &ApiState,
    headers: &HeaderMap,
    q: &RevenueQuery,
) -> Result<(OrganizationId, ExecutionMode), Response> {
    let ctx = match authorize_request(state, headers, AccessRequest::read(Permission::TenantRead))
        .await
    {
        Ok(ctx) => ctx,
        Err(denial) => return Err(deny_response(state, &denial).await),
    };
    if !ctx.authorization.is_platform_scope() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "operator_only"})),
        )
            .into_response());
    }
    let org = match q.organization_id.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => match OrganizationId::parse(raw) {
            Some(org) => org,
            None => {
                return Err(bad_request(
                    "invalid_organization",
                    "organization_id must be a UUID",
                ))
            }
        },
        _ => {
            return Err(bad_request(
                "missing_organization",
                "organization_id is required: revenue is read per tenant",
            ))
        }
    };
    let mode = match parse_mode(q.mode.as_deref()) {
        Ok(mode) => mode,
        Err(reason) => return Err(bad_request("invalid_mode", reason)),
    };
    Ok((org, mode))
}

/// Realized totals per surface for one tenant/mode/asset.
pub async fn totals(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<RevenueQuery>,
) -> Response {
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
    let ledger = TenantRevenueLedger::new(db);
    match ledger
        .totals_by_surface(&TradingQueryScope::new(org), mode, &asset)
        .await
    {
        Ok(rows) => {
            let surfaces: Vec<_> = rows
                .iter()
                .map(|r| {
                    json!({
                        "surface": surface_label(r.surface),
                        // i128 as a STRING: a JSON number would be rounded by
                        // a JavaScript client past 2^53.
                        "fee_micros": r.fee_micros.to_string(),
                        "rows": r.rows,
                    })
                })
                .collect();
            Json(json!({
                "organization_id": org.to_string(),
                "mode": mode_label(mode),
                "asset": asset,
                "evidence": "realized",
                "surfaces": surfaces,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "storage_error", "reason": e.to_string()})),
        )
            .into_response(),
    }
}

/// Bounded CSV of realized rows for one tenant.
pub async fn export(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<RevenueQuery>,
) -> Response {
    let (org, mode) = match operator_context(&state, &headers, &q).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    let ceiling = state
        .shared
        .initial_config
        .raw
        .platform_revenue
        .csv_max_rows;
    if ceiling == 0 {
        return bad_request(
            "export_disabled",
            "platform_revenue.csv_max_rows = 0 refuses the export",
        );
    }
    let ceiling = i64::try_from(ceiling).unwrap_or(i64::MAX);
    let requested = q.limit.unwrap_or(ceiling);
    if requested <= 0 {
        return bad_request("invalid_limit", "limit must be positive");
    }
    let limit = requested.min(ceiling);
    let Some(db) = state.db.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "storage_unavailable", "reason": "no database attached"})),
        )
            .into_response();
    };
    let ledger = TenantRevenueLedger::new(db);
    let rows = match ledger
        .list(&TradingQueryScope::new(org), Some(mode), limit)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "storage_error", "reason": e.to_string()})),
            )
                .into_response()
        }
    };
    let body = csv_document(&rows);
    let mut response = (StatusCode::OK, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename=\"platform-revenue-{}-{}.csv\"",
        org,
        mode_label(mode)
    )) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = HeaderValue::from_str(&limit.to_string()) {
        headers.insert("x-revenue-row-limit", value);
    }
    if let Ok(value) = HeaderValue::from_str(if requested > ceiling { "true" } else { "false" }) {
        headers.insert("x-revenue-limit-clamped", value);
    }
    response
}

const CSV_HEADER: &str = "organization_id,intent_id,surface,mode,evidence,reference_id,asset,\
                          fee_micros,notional_micros,fee_bps,wallet,trade_id,position_id,occurred_at";

/// Render realized rows as CSV. Integers stay integers (no float formatting).
fn csv_document(rows: &[RealizedRevenue]) -> String {
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for r in rows {
        let fields = [
            r.organization_id.to_string(),
            r.intent_id.clone(),
            surface_label(r.surface).to_string(),
            mode_label(r.mode).to_string(),
            r.evidence.as_str().to_string(),
            r.reference_id.clone(),
            r.asset.clone(),
            r.fee_micros.to_string(),
            r.notional_micros.to_string(),
            r.fee_bps.to_string(),
            r.wallet.clone().unwrap_or_default(),
            r.trade_id.clone().unwrap_or_default(),
            r.position_id.clone().unwrap_or_default(),
            r.occurred_at.to_rfc3339(),
        ];
        let escaped: Vec<String> = fields.iter().map(|f| csv_field(f)).collect();
        out.push_str(&escaped.join(","));
        out.push('\n');
    }
    out
}

/// Quote a CSV field and defang a leading spreadsheet formula.
fn csv_field(value: &str) -> String {
    let dangerous = value
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let guarded = if dangerous {
        format!("'{value}")
    } else {
        value.to_string()
    };
    if guarded.contains(',') || guarded.contains('"') || guarded.contains('\n') {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

fn surface_label(surface: bot_core::billing::platform_fee::FeeSurface) -> &'static str {
    use bot_core::billing::platform_fee::FeeSurface::*;
    match surface {
        Sniper => "sniper",
        Copy => "copy",
        TelegramSwap => "telegram_swap",
        Polymarket => "polymarket",
    }
}

fn mode_label(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::Paper => "paper",
        ExecutionMode::Simulate => "simulate",
        ExecutionMode::Live => "live",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::billing::platform_fee::FeeSurface;
    use bot_core::trading_repository::platform_revenue::RevenueEvidence;
    use chrono::Utc;

    fn row(intent: &str, reference: &str) -> RealizedRevenue {
        RealizedRevenue {
            organization_id: OrganizationId::new(),
            intent_id: intent.into(),
            surface: FeeSurface::Copy,
            mode: ExecutionMode::Live,
            evidence: RevenueEvidence::ConfirmedFill,
            reference_id: reference.into(),
            asset: "SOL".into(),
            fee_micros: 5_000_000,
            notional_micros: 1_000_000_000,
            fee_bps: 50,
            wallet: Some("wallet".into()),
            trade_id: None,
            position_id: None,
            occurred_at: Utc::now(),
        }
    }

    #[test]
    fn mode_is_required_and_closed() {
        assert!(parse_mode(None).is_err());
        assert!(parse_mode(Some("")).is_err());
        assert!(parse_mode(Some("all")).is_err());
        assert_eq!(parse_mode(Some("live")).unwrap(), ExecutionMode::Live);
        assert_eq!(parse_mode(Some(" paper ")).unwrap(), ExecutionMode::Paper);
        assert_eq!(
            parse_mode(Some("simulate")).unwrap(),
            ExecutionMode::Simulate
        );
    }

    #[test]
    fn csv_keeps_integers_and_a_header() {
        let doc = csv_document(&[row("int_1", "sig-1")]);
        let mut lines = doc.lines();
        assert_eq!(lines.next().unwrap(), CSV_HEADER);
        let first = lines.next().unwrap();
        assert!(first.contains(",5000000,1000000000,50,"), "{first}");
        assert!(first.contains(",copy,live,confirmed_fill,"), "{first}");
        // The money columns are integers; the RFC3339 timestamp may carry
        // fractional seconds, so the check is per-column, not per-line.
        let columns: Vec<&str> = first.split(',').collect();
        for idx in [7, 8, 9] {
            assert!(
                columns[idx].parse::<i64>().is_ok(),
                "column {idx} must be an integer: {}",
                columns[idx]
            );
        }
    }

    #[test]
    fn a_spreadsheet_formula_in_a_reference_is_defanged() {
        let doc = csv_document(&[row("int_1", "=HYPERLINK(\"http://evil\")")]);
        let line = doc.lines().nth(1).unwrap();
        assert!(line.contains("\"'=HYPERLINK("), "{line}");
        for prefix in ["+", "-", "@"] {
            assert!(csv_field(&format!("{prefix}cmd")).starts_with('\''));
        }
    }

    #[test]
    fn commas_and_quotes_are_escaped() {
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("plain"), "plain");
    }

    #[test]
    fn an_empty_export_is_still_a_valid_document() {
        let doc = csv_document(&[]);
        assert_eq!(doc.lines().count(), 1);
        assert!(doc.ends_with('\n'));
    }
}

//! Operator-only review of independently observed Polymarket builder fees
//! (KNOWN-LIMITATIONS #48).
//!
//! This surface does NOT fetch a payout, post an accounting entry or prove
//! collection. It takes explicitly attributed per-fill observations from the
//! operator, runs the real `builder_fill_revenue_decisions` →
//! `aggregate_verified_observed_fees` gate, and publishes a review-eligible
//! total ONLY when EVERY fill is an exact independent observation. Any
//! missing observation, unverified venue rounding, mismatch, duplicate/empty
//! fill id or overflow refuses the WHOLE total with 409 — no partial sum and
//! no estimated figure are ever published.

use axum::http::StatusCode;
use axum::{
    extract::{Json, Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Router,
};
use bot_core::authorization::AccessRequest;
use bot_core::membership::Permission;
use bot_core::tenant::OrganizationId;
use module_polymarket::builder_fee_revenue_gate::{
    aggregate_verified_observed_fees, is_settlement_proof, FeeRevenueItem, RevenueEvidence,
};
use module_polymarket::builder_revenue::{BuilderFeeRates, BuilderLiquidityRole};
use module_polymarket::reconcile::{builder_fill_revenue_decisions, BuilderFeeFill};
use serde::Deserialize;
use serde_json::json;

use super::builder_fee_review_guard::{classify_builder_review_deny, BuilderReviewHttpPolicy};
use super::platform_revenue::bad_request;
use crate::api::ApiState;
use crate::saas::middleware::{authorize_request, deny_response};

pub fn routes() -> Router<ApiState> {
    Router::new().route(
        "/api/saas/builder-fee-review",
        axum::routing::post(builder_fee_review),
    )
}

#[derive(Debug, Deserialize)]
pub struct BuilderFeeReviewQuery {
    /// Explicit tenant whose fills are being reviewed. Required.
    pub organization_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BuilderFeeReviewBody {
    pub fills: Vec<BuilderFeeReviewFill>,
}

#[derive(Debug, Deserialize)]
pub struct BuilderFeeReviewFill {
    pub fill_id: String,
    pub notional_micros: u64,
    /// `"maker"` or `"taker"` — liquidity side, not buy/sell direction.
    pub role: String,
    pub maker_bps: u16,
    pub taker_bps: u16,
    pub observed_fee_micros: Option<u64>,
}

/// Require a platform-scope operator and an explicit tenant. No "all tenants"
/// builder fee aggregate can leak one organization's economics into another.
async fn operator_org(
    state: &ApiState,
    headers: &HeaderMap,
    q: &BuilderFeeReviewQuery,
) -> Result<OrganizationId, Response> {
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
    match q.organization_id.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => match OrganizationId::parse(raw) {
            Some(org) => Ok(org),
            None => Err(bad_request(
                "invalid_organization",
                "organization_id must be a UUID",
            )),
        },
        _ => Err(bad_request(
            "missing_organization",
            "organization_id is required: builder fee review is per tenant",
        )),
    }
}

fn parse_fill(input: BuilderFeeReviewFill) -> Result<BuilderFeeFill, &'static str> {
    let role = match input.role.trim() {
        "maker" => BuilderLiquidityRole::Maker,
        "taker" => BuilderLiquidityRole::Taker,
        _ => return Err("role must be maker or taker"),
    };
    let rates = BuilderFeeRates::new(input.maker_bps, input.taker_bps)
        .map_err(|_| "builder fee rate exceeds documented limit")?;
    Ok(BuilderFeeFill {
        fill_id: input.fill_id,
        notional_micros: input.notional_micros,
        role,
        rates,
        observed_fee_micros: input.observed_fee_micros,
    })
}

/// Review-eligible observed builder fee total for one tenant's explicit fills.
pub async fn builder_fee_review(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<BuilderFeeReviewQuery>,
    Json(body): Json<BuilderFeeReviewBody>,
) -> Response {
    let org = match operator_org(&state, &headers, &q).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    let fills: Vec<BuilderFeeFill> = match body.fills.into_iter().map(parse_fill).collect() {
        Ok(fills) => fills,
        Err(reason) => return bad_request("invalid_fill", reason),
    };
    let decisions = match builder_fill_revenue_decisions(&fills) {
        Ok(decisions) => decisions,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "invalid_fill_set", "reason": e.to_string()})),
            )
                .into_response()
        }
    };
    let items: Vec<FeeRevenueItem<'_>> = decisions
        .iter()
        .map(|d| FeeRevenueItem {
            fill_id: d.fill_id.as_str(),
            observed_fee_micros: d.observed_fee_micros,
            outcome: d.outcome,
        })
        .collect();
    match aggregate_verified_observed_fees(&items) {
        Ok(total) => {
            // Defense in depth: a comparison-derived decision can never be a
            // settlement proof, even if a future edit changes the gate.
            if decisions
                .iter()
                .any(|d| is_settlement_proof(d.evidence_level))
                || is_settlement_proof(RevenueEvidence::EligibleForPostingReview)
            {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error": "settlement_proof_contract_violated"})),
                )
                    .into_response();
            }
            Json(json!({
                "organization_id": org.to_string(),
                "evidence": "review_only_not_settled_payout",
                "settled": false,
                "review_eligible_fee_micros": total.to_string(),
                "fills": decisions.len(),
            }))
            .into_response()
        }
        Err(deny) => match classify_builder_review_deny(deny.as_str()) {
            BuilderReviewHttpPolicy::ConflictRefusal => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "builder_fee_review_refused",
                    "reason": deny.as_str(),
                })),
            )
                .into_response(),
            BuilderReviewHttpPolicy::InvalidFillSet | BuilderReviewHttpPolicy::NeverPublish => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "review_unavailable", "reason": deny.as_str()})),
            )
                .into_response(),
        },
    }
}

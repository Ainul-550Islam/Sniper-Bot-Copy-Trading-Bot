//! Tenant-authenticated read surface over PUBLIC leader discovery scorecards
//! (Part A batch 11, migration 0085 `leader_stats`).
//!
//! These are realized-PnL scorecards about public wallets, identical for every
//! organization; the route is authenticated and copy-gated so a tenant only
//! reaches them through its own authorization chain. The surface is READ-ONLY:
//! it serves persisted scorecards and never recomputes, fetches, or proposes a
//! follow on its own. The chain observer / refresh job that WRITES these rows
//! is a separate, still-open piece — an empty list is the honest "no scored
//! leaders yet" state, never an invented ranking.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use bot_core::db::leader_stats::{LeaderStatsRepo, MAX_RANK_LIMIT, STAT_WINDOWS};
use bot_core::membership::Permission;

use super::authorization_chain::{guard, TradingModuleFamily};
use super::orders::unavailable;
use crate::api::ApiState;

fn bad_request(what: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": "validation", "what": what })),
    )
        .into_response()
}

fn store_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": "leader_stats_unavailable" })),
    )
        .into_response()
}

/// `GET /api/tenant/copy/discovery?window=&method_version=&limit=`
pub async fn ranked(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let auth = match guard(
        &state,
        &headers,
        Permission::BotRead,
        TradingModuleFamily::Copy,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    let Some(db) = state.db.clone() else {
        return unavailable();
    };
    let cfg = state.shared.config_snapshot().await;
    let disc = &cfg.copy.discovery;

    let window = params.get("window").map(String::as_str).unwrap_or("7d");
    if !STAT_WINDOWS.contains(&window) {
        return bad_request("window must be one of 7d|30d|90d|all");
    }
    let method = params
        .get("method_version")
        .map(String::as_str)
        .unwrap_or(disc.method_version.as_str());
    let limit = match params.get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => return bad_request("limit must be a positive integer"),
        },
        None => disc.max_candidates.max(1) as usize,
    }
    .min(MAX_RANK_LIMIT);

    let repo = LeaderStatsRepo::new(db);
    match repo.ranked(window, method, limit).await {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({
                "organization_id": auth.organization_id().to_string(),
                "window": window,
                "method_version": method,
                "count": items.len(),
                "items": items,
                "source": "leader_stats",
                "note": "public realized-PnL scorecards; proposals only, following still goes through copy configuration",
            })),
        )
            .into_response(),
        Err(_) => store_unavailable(),
    }
}

/// `GET /api/tenant/copy/discovery/:leader?window=&method_version=`
pub async fn one(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(leader): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let _auth = match guard(
        &state,
        &headers,
        Permission::BotRead,
        TradingModuleFamily::Copy,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    let Some(db) = state.db.clone() else {
        return unavailable();
    };
    let cfg = state.shared.config_snapshot().await;
    let window = params.get("window").map(String::as_str).unwrap_or("7d");
    if !STAT_WINDOWS.contains(&window) {
        return bad_request("window must be one of 7d|30d|90d|all");
    }
    let method = params
        .get("method_version")
        .map(String::as_str)
        .unwrap_or(cfg.copy.discovery.method_version.as_str());

    let repo = LeaderStatsRepo::new(db);
    match repo.get(&leader, window, method).await {
        Ok(Some(row)) => (StatusCode::OK, Json(json!({ "scorecard": row }))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "kind": "leader_scorecard" })),
        )
            .into_response(),
        Err(_) => store_unavailable(),
    }
}

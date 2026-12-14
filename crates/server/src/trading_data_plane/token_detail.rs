//! Tenant token detail + candle history (Part A batch 20, entry A113).
//!
//! Before this file a tenant could list markets (`/api/tenant/markets`, a
//! live provider catalog) but could not ask "what do we actually know about
//! THIS mint?" — persisted price history, the tenant's own position, holder
//! concentration and a risk verdict had no read surface at all.
//!
//! Routes:
//!
//! * `GET /api/tenant/tokens/:mint`         — the composed detail card;
//! * `GET /api/tenant/tokens/:mint/candles` — persisted OHLC buckets.
//!
//! ## What is served, and what is honestly refused
//!
//! | Block | Source | When absent |
//! |---|---|---|
//! | `market` | newest real 1m bucket in `market_candles` (0083) | `unavailable` + reason |
//! | `candles` | `market_candles`, keyset-paged | empty list = nothing persisted |
//! | `position` | the tenant's OWN `positions` row for this mint | `null` |
//! | `holders` | an attached [`TokenObservationSource`] | `unavailable` + reason |
//! | `risk` | an attached [`TokenObservationSource`] | `unavailable` + reason |
//!
//! Three rules the handlers enforce:
//!
//! 1. **A gap candle is not a price.** A bucket with `is_gap_fill` or zero
//!    trades never becomes a market figure, exactly as the Telegram panel
//!    source refuses it.
//! 2. **Stale is not current.** A bucket whose last trade is older than the
//!    freshness bound is refused with its age, not served as "the price".
//!    `max_age_secs=0` disables cached figures entirely.
//! 3. **No observation is not a clean bill of health.** Holder concentration
//!    and the external risk verdict are measured live by the sniper at entry
//!    time and are NOT persisted. Until an observation source is attached the
//!    blocks answer `unavailable` with a reason — never `0 holders`, never
//!    `risk: clear`. The seam is [`TokenObservationSource`]; the default
//!    deployment attaches none, and says so.
//!
//! No handler here moves money, places an order, or fetches a live provider.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use bot_core::market_data::ohlc::{Candle, Timeframe};
use bot_core::membership::Permission;
use bot_core::trading_repository::positions::TenantPosition;

use super::authorization_chain::{guard, TradingModuleFamily};
use super::orders::{plane_error, unavailable};
use crate::api::ApiState;

/// Default freshness bound for a cached market figure (seconds).
pub const DEFAULT_MAX_AGE_SECS: u64 = 300;
/// Longest freshness bound a caller may request (one day).
pub const MAX_ALLOWED_AGE_SECS: u64 = 86_400;
/// Default and ceiling for one candle page.
pub const DEFAULT_CANDLE_LIMIT: usize = 200;

/// Structural Solana mint check — the same base58 rule the limit-order and
/// wallet-tracker surfaces apply. The chain remains the authority on
/// existence; this only refuses obvious junk before SQL runs.
pub fn is_plausible_mint(mint: &str) -> bool {
    let len = mint.len();
    (32..=44).contains(&len)
        && mint
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// A measured holder-concentration observation. Basis points, never a
/// guessed percentage, and the exclusion set is named so a reader can tell
/// infrastructure accounts from real holders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderObservation {
    /// Total supply the measurement was taken against (base units).
    pub total_supply_raw: u64,
    /// Largest single holder, in basis points of supply.
    pub top_holder_bps: u16,
    /// Sum of the measured top-N holders, in basis points.
    pub top_ten_bps: u16,
    /// How many accounts were measured.
    pub sampled_accounts: u32,
    /// Infrastructure accounts excluded from the measurement.
    pub excluded_accounts: u32,
    /// Who measured it.
    pub source: String,
    /// When it was measured (Unix ms).
    pub as_of_ms: i64,
}

/// A persisted external risk verdict. `score` is provider-specific and is
/// only carried when the provider documents it; `labels` is the closed
/// vocabulary the provider actually returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskObservation {
    /// Provider name (e.g. `rugcheck`).
    pub provider: String,
    /// Provider's own verdict label, unmodified.
    pub verdict: String,
    /// Machine-readable flags the provider returned.
    pub labels: Vec<String>,
    /// When it was measured (Unix ms).
    pub as_of_ms: i64,
}

/// The seam a later batch wires to a real observation store.
///
/// It is deliberately NOT implemented by a live HTTP client here: the
/// sniper's provider gate runs at entry time, and a read API that quietly
/// fired paid provider calls on every page view would be a different
/// product. An unattached source is the honest default.
#[async_trait::async_trait]
pub trait TokenObservationSource: Send + Sync {
    /// The newest persisted holder measurement for `mint`, if any.
    async fn holders(&self, mint: &str) -> Option<HolderObservation>;
    /// The newest persisted risk verdict for `mint`, if any.
    async fn risk(&self, mint: &str) -> Option<RiskObservation>;
}

/// Why a block has no data. Stable machine-readable labels.
pub const REASON_NO_CANDLE: &str = "no_persisted_candle";
/// The newest bucket is a gap fill or carries no trades.
pub const REASON_GAP_ONLY: &str = "gap_or_zero_trade_bucket";
/// The newest real bucket is older than the requested freshness bound.
pub const REASON_STALE: &str = "stale_observation";
/// Cached figures were disabled by `max_age_secs=0`.
pub const REASON_DISABLED: &str = "cached_figures_disabled";
/// No observation source is attached to this deployment.
pub const REASON_NO_SOURCE: &str = "no_observation_source_attached";

fn validation_error(what: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": "validation", "what": what })),
    )
        .into_response()
}

fn candles_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": "market_candles_unavailable" })),
    )
        .into_response()
}

/// Parse the freshness bound. `0` is legal and means "no cached figures".
pub fn parse_max_age(raw: Option<&str>) -> Result<u64, &'static str> {
    match raw {
        None => Ok(DEFAULT_MAX_AGE_SECS),
        Some(text) => match text.trim().parse::<u64>() {
            Ok(n) if n <= MAX_ALLOWED_AGE_SECS => Ok(n),
            _ => Err("max_age_secs must be an integer between 0 and 86400"),
        },
    }
}

/// Parse a candle page size.
pub fn parse_candle_limit(raw: Option<&str>) -> Result<usize, &'static str> {
    match raw {
        None => Ok(DEFAULT_CANDLE_LIMIT),
        Some(text) => match text.trim().parse::<usize>() {
            Ok(n) if (1..=bot_core::db::market_candles::MAX_SERIES_LIMIT).contains(&n) => Ok(n),
            _ => Err("limit must be between 1 and 1000"),
        },
    }
}

/// Parse the exclusive upper bucket bound for keyset paging.
pub fn parse_before(raw: Option<&str>) -> Result<Option<i64>, &'static str> {
    match raw {
        None => Ok(None),
        Some(text) => match text.trim().parse::<i64>() {
            Ok(n) if n >= 0 => Ok(Some(n)),
            _ => Err("before must be a non-negative Unix millisecond timestamp"),
        },
    }
}

/// The market block: either exact integer figures with provenance, or an
/// explicit refusal. Pure so the honesty rules are unit-testable.
pub fn market_block(candle: Option<&Candle>, now_ms: i64, max_age_secs: u64) -> serde_json::Value {
    if max_age_secs == 0 {
        return json!({ "status": "unavailable", "reason": REASON_DISABLED });
    }
    let Some(candle) = candle else {
        return json!({ "status": "unavailable", "reason": REASON_NO_CANDLE });
    };
    if candle.is_gap_fill || candle.trade_count <= 0 {
        return json!({ "status": "unavailable", "reason": REASON_GAP_ONLY });
    }
    let Some(last) = candle.last_trade_ts_ms else {
        return json!({ "status": "unavailable", "reason": REASON_GAP_ONLY });
    };
    let bound = i64::try_from(max_age_secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(1_000);
    let age_ms = now_ms.saturating_sub(last);
    if last <= 0 || age_ms > bound {
        return json!({
            "status": "unavailable",
            "reason": REASON_STALE,
            "age_ms": age_ms,
            "max_age_ms": bound,
        });
    }
    json!({
        "status": "ok",
        // Exact integer quote MICROS per whole base token. No float, and no
        // quote asset is assumed: the candle's own source names the tape.
        "price_micros": candle.close_micros,
        "bucket_start_ms": candle.bucket_start_ms,
        "timeframe": candle.timeframe.as_str(),
        "trade_count": candle.trade_count,
        "source": candle.source,
        "as_of_ms": last,
        "age_ms": age_ms,
    })
}

/// The position block: the tenant's own row, unmodified. No PnL is computed
/// here — the repository owns those columns and this surface does not
/// re-derive money from them.
pub fn position_block(positions: &[TenantPosition], mint: &str) -> serde_json::Value {
    match positions
        .iter()
        .find(|p| p.symbol == mint && matches!(p.status.as_str(), "open" | "closing"))
    {
        Some(position) => json!({
            "status": "ok",
            "position": position,
            "source": "positions",
            "note": "the tenant's own position row; no figure is re-derived here",
        }),
        None => json!({ "status": "absent", "position": null }),
    }
}

/// Render an optional holder observation, or the honest refusal.
pub fn holders_block(observation: Option<&HolderObservation>) -> serde_json::Value {
    match observation {
        Some(o) => json!({
            "status": "ok",
            "total_supply_raw": o.total_supply_raw,
            "top_holder_bps": o.top_holder_bps,
            "top_ten_bps": o.top_ten_bps,
            "sampled_accounts": o.sampled_accounts,
            "excluded_accounts": o.excluded_accounts,
            "source": o.source,
            "as_of_ms": o.as_of_ms,
        }),
        None => json!({
            "status": "unavailable",
            "reason": REASON_NO_SOURCE,
            "detail": "holder concentration is measured by the sniper at entry time and is not persisted; no measurement exists for this mint",
        }),
    }
}

/// Render an optional risk verdict, or the honest refusal. An absent verdict
/// is NEVER rendered as "clear".
pub fn risk_block(observation: Option<&RiskObservation>) -> serde_json::Value {
    match observation {
        Some(o) => json!({
            "status": "ok",
            "provider": o.provider,
            "verdict": o.verdict,
            "labels": o.labels,
            "as_of_ms": o.as_of_ms,
        }),
        None => json!({
            "status": "unavailable",
            "reason": REASON_NO_SOURCE,
            "detail": "external risk providers are consulted by the sniper entry gate; no persisted verdict exists for this mint. Unavailable is not a pass.",
        }),
    }
}

/// `GET /api/tenant/tokens/:mint?max_age_secs=`
pub async fn detail(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(mint): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let auth = match guard(
        &state,
        &headers,
        Permission::BotRead,
        TradingModuleFamily::Sniper,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    if !is_plausible_mint(&mint) {
        return validation_error("mint must be a base58 Solana address");
    }
    let max_age = match parse_max_age(params.get("max_age_secs").map(String::as_str)) {
        Ok(n) => n,
        Err(reason) => return validation_error(reason),
    };
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let scope = plane.read_scope(org);
    let now_ms = chrono::Utc::now().timestamp_millis();

    // Public price history: one newest 1m bucket. A storage failure is a
    // 503 for the whole card rather than a silently missing price.
    let newest = match plane
        .candles()
        .series(&mint, Timeframe::Min1, None, 1)
        .await
    {
        Ok(rows) => rows,
        Err(_) => return candles_unavailable(),
    };
    let positions = match plane.positions_read().list_open(&scope).await {
        Ok(rows) => rows,
        Err(e) => return plane_error(e),
    };
    // No observation source is attached in this batch. The blocks below say
    // so explicitly; wiring a store is a separate, named piece of work.
    let holders = holders_block(None);
    let risk = risk_block(None);

    (
        StatusCode::OK,
        Json(json!({
            "organization_id": org.to_string(),
            "mint": mint,
            "as_of_ms": now_ms,
            "max_age_secs": max_age,
            "market": market_block(newest.last(), now_ms, max_age),
            "position": position_block(&positions, &mint),
            "holders": holders,
            "risk": risk,
            "note": "read-only; unavailable blocks are not zero and not a pass, and nothing here places an order",
        })),
    )
        .into_response()
}

/// `GET /api/tenant/tokens/:mint/candles?timeframe=&before=&limit=`
pub async fn candles(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(mint): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let auth = match guard(
        &state,
        &headers,
        Permission::BotRead,
        TradingModuleFamily::Sniper,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    if !is_plausible_mint(&mint) {
        return validation_error("mint must be a base58 Solana address");
    }
    let timeframe =
        match Timeframe::parse(params.get("timeframe").map(String::as_str).unwrap_or("1m")) {
            Some(tf) => tf,
            None => return validation_error("timeframe must be one of 1s|1m|5m|1h"),
        };
    let limit = match parse_candle_limit(params.get("limit").map(String::as_str)) {
        Ok(n) => n,
        Err(reason) => return validation_error(reason),
    };
    let before = match parse_before(params.get("before").map(String::as_str)) {
        Ok(value) => value,
        Err(reason) => return validation_error(reason),
    };
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    match plane
        .candles()
        .series(&mint, timeframe, before, limit)
        .await
    {
        Ok(rows) => {
            // The repository returns oldest → newest; the next page starts
            // strictly before the OLDEST bucket returned.
            let next_before = rows.first().map(|c| c.bucket_start_ms);
            let full_page = rows.len() == limit;
            (
                StatusCode::OK,
                Json(json!({
                    "organization_id": auth.organization_id().to_string(),
                    "mint": mint,
                    "timeframe": timeframe.as_str(),
                    "count": rows.len(),
                    "items": rows,
                    "next_before": if full_page { next_before } else { None },
                    "source": "market_candles",
                    "note": "persisted public buckets; a gap-fill bucket is marked is_gap_fill and is never evidence of activity",
                })),
            )
                .into_response()
        }
        Err(_) => candles_unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle() -> Candle {
        Candle {
            mint: "m".into(),
            timeframe: Timeframe::Min1,
            bucket_start_ms: 60_000,
            open_micros: 10,
            high_micros: 20,
            low_micros: 5,
            close_micros: 15,
            volume_base_raw: 1,
            volume_quote_micros: 1,
            trade_count: 3,
            is_gap_fill: false,
            source: "geyser".into(),
            first_trade_ts_ms: Some(60_000),
            last_trade_ts_ms: Some(65_000),
            correction_count: 0,
            updated_at_ms: 65_000,
        }
    }

    fn mint() -> String {
        "So11111111111111111111111111111111111111112".to_string()
    }

    #[test]
    fn mint_validation_refuses_junk_and_non_base58_characters() {
        assert!(is_plausible_mint(&mint()));
        for bad in ["", "abc", "0OIl", &"x".repeat(45)] {
            assert!(!is_plausible_mint(bad), "{bad:?}");
        }
        assert!(!is_plausible_mint(
            "0o11111111111111111111111111111111111111112"
        ));
    }

    #[test]
    fn a_fresh_real_bucket_serves_exact_integer_micros_with_provenance() {
        let block = market_block(Some(&candle()), 70_000, 300);
        assert_eq!(block["status"], "ok");
        assert_eq!(block["price_micros"], 15);
        assert_eq!(block["source"], "geyser");
        assert_eq!(block["as_of_ms"], 65_000);
        assert_eq!(block["age_ms"], 5_000);
        // No float price field is published.
        assert!(block.get("price").is_none());
    }

    #[test]
    fn gap_zero_trade_and_missing_timestamp_never_become_a_price() {
        let mut gap = candle();
        gap.is_gap_fill = true;
        assert_eq!(
            market_block(Some(&gap), 70_000, 300)["reason"],
            REASON_GAP_ONLY
        );
        let mut empty = candle();
        empty.trade_count = 0;
        assert_eq!(
            market_block(Some(&empty), 70_000, 300)["reason"],
            REASON_GAP_ONLY
        );
        let mut no_ts = candle();
        no_ts.last_trade_ts_ms = None;
        assert_eq!(
            market_block(Some(&no_ts), 70_000, 300)["reason"],
            REASON_GAP_ONLY
        );
    }

    #[test]
    fn stale_is_refused_with_its_age_and_zero_age_disables_figures() {
        let stale = market_block(Some(&candle()), 10_000_000, 300);
        assert_eq!(stale["status"], "unavailable");
        assert_eq!(stale["reason"], REASON_STALE);
        assert_eq!(stale["age_ms"], 10_000_000 - 65_000);
        assert_eq!(stale["max_age_ms"], 300_000);
        assert_eq!(
            market_block(Some(&candle()), 70_000, 0)["reason"],
            REASON_DISABLED
        );
    }

    #[test]
    fn no_bucket_is_unavailable_not_a_zero_price() {
        let block = market_block(None, 70_000, 300);
        assert_eq!(block["status"], "unavailable");
        assert_eq!(block["reason"], REASON_NO_CANDLE);
        assert!(block.get("price_micros").is_none());
    }

    #[test]
    fn holders_and_risk_refuse_rather_than_claiming_zero_or_clear() {
        let holders = holders_block(None);
        assert_eq!(holders["status"], "unavailable");
        assert_eq!(holders["reason"], REASON_NO_SOURCE);
        assert!(holders.get("top_holder_bps").is_none());
        let risk = risk_block(None);
        assert_eq!(risk["status"], "unavailable");
        assert_ne!(risk["verdict"], "clear");
        assert!(risk["detail"].as_str().unwrap().contains("not a pass"));
    }

    #[test]
    fn a_measured_observation_is_served_with_its_own_provenance() {
        let holders = holders_block(Some(&HolderObservation {
            total_supply_raw: 1_000_000,
            top_holder_bps: 1_250,
            top_ten_bps: 4_000,
            sampled_accounts: 20,
            excluded_accounts: 3,
            source: "rpc.getTokenLargestAccounts".into(),
            as_of_ms: 65_000,
        }));
        assert_eq!(holders["status"], "ok");
        assert_eq!(holders["top_holder_bps"], 1_250);
        assert_eq!(holders["excluded_accounts"], 3);
        let risk = risk_block(Some(&RiskObservation {
            provider: "rugcheck".into(),
            verdict: "warn".into(),
            labels: vec!["mint_authority_enabled".into()],
            as_of_ms: 65_000,
        }));
        assert_eq!(risk["provider"], "rugcheck");
        assert_eq!(risk["verdict"], "warn");
    }

    #[test]
    fn query_parsers_default_and_refuse_out_of_range() {
        assert_eq!(parse_max_age(None), Ok(DEFAULT_MAX_AGE_SECS));
        assert_eq!(parse_max_age(Some("0")), Ok(0));
        assert_eq!(parse_max_age(Some("86400")), Ok(86_400));
        assert!(parse_max_age(Some("86401")).is_err());
        assert!(parse_max_age(Some("-1")).is_err());
        assert!(parse_max_age(Some("abc")).is_err());

        assert_eq!(parse_candle_limit(None), Ok(DEFAULT_CANDLE_LIMIT));
        assert_eq!(parse_candle_limit(Some("1000")), Ok(1000));
        assert!(parse_candle_limit(Some("0")).is_err());
        assert!(parse_candle_limit(Some("1001")).is_err());

        assert_eq!(parse_before(None), Ok(None));
        assert_eq!(parse_before(Some("0")), Ok(Some(0)));
        assert!(parse_before(Some("-5")).is_err());
    }

    #[test]
    fn the_position_block_matches_only_this_mint_and_only_open_rows() {
        let org = bot_core::tenant::OrganizationId::new();
        let mut position: TenantPosition = serde_json::from_value(json!({
            "organization_id": org.to_string(),
            "id": "pos-1",
            "source": "sniper",
            "venue": "pumpfun",
            "mode": "paper",
            "status": "open",
            "symbol": mint(),
            "symbol_display": "TOKEN",
            "quote_symbol": "SOL",
            "qty": 1000.0,
            "avg_entry": 0.0000012,
            "cost_basis": 0.0012,
            "realized_quote": 0.0,
            "last_mark": 0.0000013,
            "opened_at": "2026-11-26T00:00:00Z",
            "updated_at": "2026-11-26T00:00:00Z"
        }))
        .expect("position fixture");
        assert_eq!(position_block(&[position.clone()], &mint())["status"], "ok");
        // A different mint is not this card's position.
        assert_eq!(
            position_block(&[position.clone()], &"x".repeat(43))["status"],
            "absent"
        );
        position.status = "closed".into();
        assert_eq!(position_block(&[position], &mint())["status"], "absent");
        assert!(position_block(&[], &mint())["position"].is_null());
    }
}

//! Tenant tracked-wallet watch list (Part A batch 20, entry A114).
//!
//! The authenticated REST surface over migration 0084 `wallet_tracker` and
//! the tenant's own copy-event history. Before this file the tracker existed
//! only inside `module-copy`'s feed: a tenant could not see, add, relabel or
//! pause the wallets it watches through the customer API.
//!
//! Routes (every one runs the full §H authorization chain first):
//!
//! * `GET    /api/tenant/copy/wallets`            — the watch list;
//! * `POST   /api/tenant/copy/wallets`            — add/refresh an entry;
//! * `GET    /api/tenant/copy/wallets/:wallet`    — one entry + its cursor;
//! * `PATCH  /api/tenant/copy/wallets/:wallet`    — label / notes / enabled;
//! * `DELETE /api/tenant/copy/wallets/:wallet`    — STOP watching (see below);
//! * `GET    /api/tenant/copy/wallets/:wallet/activity` — observed trades.
//!
//! Honesty rules this surface exists to enforce:
//!
//! * **A watch-list entry is not a follow.** Adding a wallet here records
//!   provenance and a replay cursor; it does not enable mirroring and it
//!   spends nothing. Mirroring is configured through the copy module.
//! * **DELETE disables, it does not erase.** 0084 keeps the row so the
//!   import audit trail and the durable cursor survive; the response says
//!   `retained: true` instead of pretending the row is gone.
//! * **Provenance and cursor are never rewritten by an edit.** The repository
//!   preserves `source`, `enabled` and the cursor on conflict; this handler
//!   never passes a caller-supplied `source`.
//! * **Activity is the tenant's own observation history.** It reads
//!   `copy_events` scoped to the authenticated organization — not a public
//!   scoreboard, and not another tenant's rows for the same leader.
//! * **An empty feed is empty.** No synthetic trades, no inferred volume.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use bot_core::membership::Permission;
use bot_core::trading_repository::wallet_tracker::{TrackedWallet, WalletSource};

use super::authorization_chain::{guard, guard_manage, TradingModuleFamily};
use super::orders::{plane_error, unavailable};
use crate::api::ApiState;

/// Longest operator label accepted by the API.
pub const MAX_LABEL_LEN: usize = 128;
/// Longest free-text note accepted by the API.
pub const MAX_NOTES_LEN: usize = 1_024;
/// Default and ceiling for the activity feed page.
pub const DEFAULT_ACTIVITY_LIMIT: i64 = 50;
/// Hard ceiling for one activity read (the repository clamps at 1000).
pub const MAX_ACTIVITY_LIMIT: i64 = 200;

/// Structural Solana address check: 32–44 characters of the base58 alphabet
/// (no `0`, `O`, `I`, `l`). Same rule the limit-order API applies to a mint.
///
/// This is deliberately STRUCTURAL. The chain is the authority on whether an
/// address exists; the API only refuses obvious junk before it reaches SQL,
/// and it never "corrects" a caller's address.
pub fn is_plausible_address(wallet: &str) -> bool {
    let len = wallet.len();
    (32..=44).contains(&len)
        && wallet
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// Validate an optional bounded text field. `None` passes through untouched.
fn validate_text(value: Option<&str>, max: usize, field: &'static str) -> Result<(), &'static str> {
    match value {
        None => Ok(()),
        Some(text) if text.len() <= max => Ok(()),
        Some(_) => Err(field),
    }
}

fn validation_error(what: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": "validation", "what": what })),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not_found", "kind": "wallet_tracker" })),
    )
        .into_response()
}

/// Public view of one watch-list row. The cursor is included because it is
/// the durable replay position the operator needs to reason about; it is
/// PUBLIC chain data (a signature and a slot), never key material.
fn wallet_view(row: &TrackedWallet) -> serde_json::Value {
    json!({
        "wallet": row.wallet,
        "label": row.label,
        "enabled": row.enabled,
        "source": row.source.as_str(),
        "notes": row.notes,
        "cursor": row.cursor.as_ref().map(|c| json!({
            "signature": c.signature,
            "slot": c.slot,
            "at": c.at,
        })),
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    /// When true, only enabled entries are returned.
    #[serde(default)]
    pub enabled_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    /// Public wallet address (base58).
    pub wallet: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchBody {
    /// Replace the label. Absent = leave unchanged.
    #[serde(default)]
    pub label: Option<String>,
    /// Replace the note. Absent = leave unchanged.
    #[serde(default)]
    pub notes: Option<String>,
    /// Start/stop watching. Absent = leave unchanged.
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ActivityQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Parse the activity page size. Unknown/absent falls back to the default;
/// out-of-range is refused rather than silently clamped, so a caller never
/// believes it received a full page it did not ask for.
pub fn activity_limit(raw: Option<i64>) -> Result<i64, &'static str> {
    match raw {
        None => Ok(DEFAULT_ACTIVITY_LIMIT),
        Some(n) if (1..=MAX_ACTIVITY_LIMIT).contains(&n) => Ok(n),
        Some(_) => Err("limit must be between 1 and 200"),
    }
}

/// `GET /api/tenant/copy/wallets?enabled_only=`
pub async fn list(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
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
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let scope = plane.read_scope(org);
    match plane
        .wallet_tracker()
        .list(&scope, query.enabled_only.unwrap_or(false))
        .await
    {
        Ok(rows) => {
            let items: Vec<serde_json::Value> = rows.iter().map(wallet_view).collect();
            (
                StatusCode::OK,
                Json(json!({
                    "organization_id": org.to_string(),
                    "count": items.len(),
                    "items": items,
                    "source": "wallet_tracker",
                    "note": "a watch-list entry records provenance and a replay cursor; it does not enable mirroring and spends nothing",
                })),
            )
                .into_response()
        }
        Err(e) => plane_error(e),
    }
}

/// `POST /api/tenant/copy/wallets` — add or refresh one entry.
///
/// The provenance is always `manual`: an HTTP caller cannot claim an entry
/// came from `import` or `discovery`. On conflict the repository refreshes
/// label/notes only, so an existing entry keeps its real origin and cursor.
pub async fn create(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CreateBody>,
) -> Response {
    let auth = match guard_manage(
        &state,
        &headers,
        Permission::BotConfigure,
        TradingModuleFamily::Copy,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    if !is_plausible_address(&body.wallet) {
        return validation_error("wallet must be a base58 Solana address");
    }
    if let Err(field) = validate_text(body.label.as_deref(), MAX_LABEL_LEN, "label") {
        return validation_error(field);
    }
    if let Err(field) = validate_text(body.notes.as_deref(), MAX_NOTES_LEN, "notes") {
        return validation_error(field);
    }
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let write = match plane.write_scope(org, &auth.ctx.actor_label()) {
        Ok(scope) => scope,
        Err(_) => return validation_error("actor"),
    };
    match plane
        .wallet_tracker()
        .upsert(
            &write,
            &body.wallet,
            body.label.as_deref(),
            WalletSource::Manual,
            body.notes.as_deref(),
        )
        .await
    {
        Ok(outcome) => {
            let inserted =
                outcome == bot_core::trading_repository::wallet_tracker::UpsertOutcome::Inserted;
            // Re-read so the response carries the row's REAL provenance and
            // cursor — an update must not look like a fresh manual entry.
            let scope = plane.read_scope(org);
            match plane.wallet_tracker().list(&scope, false).await {
                Ok(rows) => {
                    let row = rows.iter().find(|r| r.wallet == body.wallet);
                    let status = if inserted {
                        StatusCode::CREATED
                    } else {
                        StatusCode::OK
                    };
                    (
                        status,
                        Json(json!({
                            "organization_id": org.to_string(),
                            "outcome": if inserted { "inserted" } else { "updated" },
                            "wallet": row.map(wallet_view),
                        })),
                    )
                        .into_response()
                }
                Err(e) => plane_error(e),
            }
        }
        Err(e) => plane_error(e),
    }
}

/// `GET /api/tenant/copy/wallets/:wallet`
pub async fn get_one(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(wallet): Path<String>,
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
    if !is_plausible_address(&wallet) {
        return validation_error("wallet must be a base58 Solana address");
    }
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let scope = plane.read_scope(org);
    // The repository exposes the list and the cursor, not a single-row read.
    // Filtering the tenant's own list keeps ONE SQL path (and one RLS
    // predicate) instead of adding a second query that could drift.
    match plane.wallet_tracker().list(&scope, false).await {
        Ok(rows) => match rows.iter().find(|r| r.wallet == wallet) {
            Some(row) => (
                StatusCode::OK,
                Json(json!({
                    "organization_id": org.to_string(),
                    "wallet": wallet_view(row),
                })),
            )
                .into_response(),
            None => not_found(),
        },
        Err(e) => plane_error(e),
    }
}

/// `PATCH /api/tenant/copy/wallets/:wallet` — label / notes / enabled.
///
/// An edit never creates a row: the entry must already exist, so a typo in
/// the path cannot silently enrol a new wallet.
pub async fn update(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(wallet): Path<String>,
    Json(body): Json<PatchBody>,
) -> Response {
    let auth = match guard_manage(
        &state,
        &headers,
        Permission::BotConfigure,
        TradingModuleFamily::Copy,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    if !is_plausible_address(&wallet) {
        return validation_error("wallet must be a base58 Solana address");
    }
    if let Err(field) = validate_text(body.label.as_deref(), MAX_LABEL_LEN, "label") {
        return validation_error(field);
    }
    if let Err(field) = validate_text(body.notes.as_deref(), MAX_NOTES_LEN, "notes") {
        return validation_error(field);
    }
    if body.label.is_none() && body.notes.is_none() && body.enabled.is_none() {
        return validation_error("nothing to change");
    }
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let read = plane.read_scope(org);
    let existing = match plane.wallet_tracker().list(&read, false).await {
        Ok(rows) => match rows.into_iter().find(|r| r.wallet == wallet) {
            Some(row) => row,
            None => return not_found(),
        },
        Err(e) => return plane_error(e),
    };
    let write = match plane.write_scope(org, &auth.ctx.actor_label()) {
        Ok(scope) => scope,
        Err(_) => return validation_error("actor"),
    };
    if body.label.is_some() || body.notes.is_some() {
        // Absent fields keep their stored value: a label-only patch must not
        // erase the note. `source` is passed as the ROW's own provenance so
        // the insert branch (unreachable here) could never rewrite it.
        let label = body.label.as_deref().or(existing.label.as_deref());
        let notes = body.notes.as_deref().or(existing.notes.as_deref());
        if let Err(e) = plane
            .wallet_tracker()
            .upsert(&write, &wallet, label, existing.source, notes)
            .await
        {
            return plane_error(e);
        }
    }
    if let Some(enabled) = body.enabled {
        if let Err(e) = plane
            .wallet_tracker()
            .set_enabled(&write, &wallet, enabled)
            .await
        {
            return plane_error(e);
        }
    }
    match plane.wallet_tracker().list(&read, false).await {
        Ok(rows) => match rows.iter().find(|r| r.wallet == wallet) {
            Some(row) => (
                StatusCode::OK,
                Json(json!({
                    "organization_id": org.to_string(),
                    "wallet": wallet_view(row),
                })),
            )
                .into_response(),
            None => not_found(),
        },
        Err(e) => plane_error(e),
    }
}

/// `DELETE /api/tenant/copy/wallets/:wallet` — stop watching.
///
/// 0084 deliberately has no hard delete in the repository: disabling keeps
/// the provenance and the durable cursor so re-enabling resumes where the
/// feed left off. The response states that the row was RETAINED rather than
/// claiming a deletion that did not happen.
pub async fn disable(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(wallet): Path<String>,
) -> Response {
    let auth = match guard_manage(
        &state,
        &headers,
        Permission::BotConfigure,
        TradingModuleFamily::Copy,
    )
    .await
    {
        Ok(a) => a,
        Err(response) => return response,
    };
    if !is_plausible_address(&wallet) {
        return validation_error("wallet must be a base58 Solana address");
    }
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let write = match plane.write_scope(org, &auth.ctx.actor_label()) {
        Ok(scope) => scope,
        Err(_) => return validation_error("actor"),
    };
    match plane
        .wallet_tracker()
        .set_enabled(&write, &wallet, false)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "organization_id": org.to_string(),
                "wallet": wallet,
                "enabled": false,
                "retained": true,
                "note": "the row, its provenance and its replay cursor are retained; re-enable to resume where the feed left off",
            })),
        )
            .into_response(),
        Err(e) => plane_error(e),
    }
}

/// `GET /api/tenant/copy/wallets/:wallet/activity?limit=`
///
/// The tenant's OWN observed copy events for this wallet, newest first, plus
/// the watch-list lifecycle history. Two tenants watching the same wallet
/// see only their own rows (0029 tenant columns + RLS).
pub async fn activity(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(wallet): Path<String>,
    Query(query): Query<ActivityQuery>,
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
    if !is_plausible_address(&wallet) {
        return validation_error("wallet must be a base58 Solana address");
    }
    let limit = match activity_limit(query.limit) {
        Ok(n) => n,
        Err(reason) => return validation_error(reason),
    };
    let Some(plane) = state.trading.as_ref() else {
        return unavailable();
    };
    let org = auth.organization_id();
    let scope = plane.read_scope(org);
    // An untracked wallet is a 404, not an empty feed: "no activity" and
    // "you never watched this wallet" are different answers.
    match plane.wallet_tracker().list(&scope, false).await {
        Ok(rows) if rows.iter().any(|r| r.wallet == wallet) => {}
        Ok(_) => return not_found(),
        Err(e) => return plane_error(e),
    }
    let events = match plane
        .copy_read()
        .events_for_leader(&scope, &wallet, limit)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return plane_error(e),
    };
    let lifecycle = match plane
        .copy_read()
        .leader_events(&scope, &wallet, limit)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return plane_error(e),
    };
    (
        StatusCode::OK,
        Json(json!({
            "organization_id": org.to_string(),
            "wallet": wallet,
            "limit": limit,
            "count": events.len(),
            "events": events,
            "lifecycle": lifecycle,
            "source": "copy_events",
            "note": "this tenant's own observation history; an empty list means nothing was observed, never an invented trade",
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address() -> String {
        "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin".to_string()
    }

    #[test]
    fn a_plausible_address_passes_and_junk_is_refused() {
        assert!(is_plausible_address(&address()));
        for bad in [
            "",
            "short",
            "0xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin", // '0' is not base58
            "OxQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin", // 'O'
            "IxQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin", // 'I'
            "lxQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin", // 'l'
            " padded address value that is long enough xx",
        ] {
            assert!(!is_plausible_address(bad), "{bad:?} must be refused");
        }
        assert!(!is_plausible_address(&"x".repeat(45)));
    }

    #[test]
    fn text_fields_are_bounded_and_absent_is_allowed() {
        assert!(validate_text(None, MAX_LABEL_LEN, "label").is_ok());
        assert!(validate_text(Some("main"), MAX_LABEL_LEN, "label").is_ok());
        assert_eq!(
            validate_text(Some(&"x".repeat(MAX_LABEL_LEN + 1)), MAX_LABEL_LEN, "label"),
            Err("label")
        );
        assert_eq!(
            validate_text(Some(&"n".repeat(MAX_NOTES_LEN + 1)), MAX_NOTES_LEN, "notes"),
            Err("notes")
        );
    }

    #[test]
    fn activity_limit_defaults_and_refuses_out_of_range() {
        assert_eq!(activity_limit(None), Ok(DEFAULT_ACTIVITY_LIMIT));
        assert_eq!(activity_limit(Some(1)), Ok(1));
        assert_eq!(
            activity_limit(Some(MAX_ACTIVITY_LIMIT)),
            Ok(MAX_ACTIVITY_LIMIT)
        );
        assert!(activity_limit(Some(0)).is_err());
        assert!(activity_limit(Some(-1)).is_err());
        assert!(activity_limit(Some(MAX_ACTIVITY_LIMIT + 1)).is_err());
    }

    #[test]
    fn the_view_carries_provenance_and_cursor_but_no_key_material() {
        let org = bot_core::tenant::OrganizationId::new();
        let row = TrackedWallet {
            organization_id: org,
            wallet: address(),
            label: Some("main".into()),
            enabled: true,
            source: WalletSource::Discovery,
            notes: None,
            cursor: Some(bot_core::trading_repository::wallet_tracker::WalletCursor {
                signature: "sig".into(),
                slot: 42,
                at: chrono::Utc::now(),
            }),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let view = wallet_view(&row);
        assert_eq!(view["source"], "discovery");
        assert_eq!(view["cursor"]["slot"], 42);
        assert_eq!(view["enabled"], true);
        // The organization id is not echoed per row: the envelope carries it
        // once, from the authenticated context.
        assert!(view.get("organization_id").is_none());
        let text = view.to_string().to_lowercase();
        for banned in ["private", "secret", "mnemonic", "seed"] {
            assert!(!text.contains(banned), "{banned} leaked into the view");
        }
    }

    #[test]
    fn an_absent_cursor_renders_null_not_a_zero_slot() {
        let row = TrackedWallet {
            organization_id: bot_core::tenant::OrganizationId::new(),
            wallet: address(),
            label: None,
            enabled: false,
            source: WalletSource::Import,
            notes: None,
            cursor: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let view = wallet_view(&row);
        assert!(view["cursor"].is_null(), "never observed is not slot 0");
        assert_eq!(view["source"], "import");
    }
}

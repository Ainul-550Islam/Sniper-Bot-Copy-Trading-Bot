//! The SaaS control-plane boundary (TASK 7A file 21).
//!
//! Everything multi-tenant lives under `/api/saas/*` and behind
//! [`middleware::authorize_request`]. The existing trading API
//! (`/api/status`, `/api/orders`, `/api/ha`, …) is untouched: it keeps its
//! deployment-key gate, so an existing single-operator install upgrades
//! without changing a single call.
//!
//! | file | concern |
//! |---|---|
//! | `middleware.rs` | authenticate → resolve tenant → role → permission → entitlement; the DENY rules |
//! | `users.rs` | register, login, current user, safe profile updates, session inventory/revocation, logout |
//! | `organizations.rs` | create (through the provisioning state machine), read, update, members, suspension |
//! | `api_keys.rs` | tenant-scoped keys: create (secret shown once), list, revoke, restart-safe lookup |
//! | `postgres.rs` | PostgreSQL runtime-record repository and atomic plan assignment |
//! | `store.rs` | PostgreSQL-authoritative production store with an in-memory test mode |
//!
//! # What this boundary must never do
//!
//! It decides WHO may ask. It cannot approve a trade: after it allows a
//! request, the TASK 5 global risk engine still runs and the TASK 6 lease
//! fencing still applies. It also never becomes a second source of truth
//! for orders, fills, positions, risk, the ledger, HA leases or feed
//! cursors — those stay in TASK 1–6.

pub mod activity;
pub mod alerts;
pub mod api_keys;
pub mod audit_export;
pub mod auth_flows;
pub mod backup_status;
pub mod billing;
pub mod billing_reconciliation;
pub mod billing_status;
pub mod billing_view;
pub mod billing_webhook;
pub mod checkout;
pub mod commercial_state;
pub mod crypto_billing;
pub mod crypto_credit;
pub mod custody;
pub mod custody_health;
pub mod custody_rotation;
pub mod custody_rotation_store;
pub mod data_lifecycle;
pub mod email_verification;
pub mod export;
pub mod feature_catalog;
pub mod invoices;
pub mod ip_allowlist;
pub mod middleware;
pub mod notifications;
pub mod openapi;
pub mod organizations;
pub mod password_reset;
pub mod payment_webhooks;
pub mod platform_revenue;
pub mod portfolio;
pub mod postgres;
pub mod pricing;
pub mod provider;
pub mod rate_limit;
pub mod readiness;
pub mod referrals;
pub mod reports;
pub mod risk_dashboard;
pub mod security;
pub mod security_summary;
pub mod sso;
pub mod sso_state;
pub mod status;
pub mod store;
pub mod support;
pub mod team;
pub mod tenant_lifecycle;
pub mod trusted_proxy;
pub mod usage_limits;
pub mod users;
pub mod wallet_access;
pub mod wallet_pools;
pub mod webhook_delivery;
pub mod webhooks;
pub mod websocket_auth;
pub mod websocket_replay_store;

#[allow(unused_imports)]
pub use middleware::{authorize_request, deny_response, SaasContext, DEPLOYMENT_ORG_SLUG};
pub use store::SaasStore;

use axum::routing::{delete, get, patch, post};
use axum::Router;
use chrono::Utc;

use bot_core::billing::PlanCode;
use bot_core::error::BotResult;
use bot_core::membership::{Membership, MembershipRole};
use bot_core::session::hash_token;
use bot_core::tenant::{Organization, OrganizationId, User};

use crate::api::ApiState;

/// Mount the SaaS routes. Called by [`crate::api::router`], so the control
/// plane is part of the same server, rate limiter and audit trail.
pub fn routes() -> Router<ApiState> {
    Router::new()
        // --- identity (public entry points) -----------------------------
        .route("/api/saas/users", post(users::register))
        .route("/api/saas/sessions", post(users::login))
        .merge(auth_flows::routes())
        .merge(password_reset::routes())
        .merge(email_verification::routes())
        // --- authenticated user -----------------------------------------
        .route("/api/saas/users/me", get(users::current_user))
        .route("/api/saas/users/me", patch(users::update_profile))
        .route("/api/saas/users/me/logout", post(users::logout))
        .route("/api/saas/users/me/sessions", get(users::list_sessions))
        .route(
            "/api/saas/users/me/sessions/:id",
            delete(users::revoke_session),
        )
        // --- organizations ----------------------------------------------
        .route(
            "/api/saas/organizations",
            post(organizations::create_organization),
        )
        .route(
            "/api/saas/organizations/:id",
            get(organizations::get_organization),
        )
        .route(
            "/api/saas/organizations/:id",
            patch(organizations::update_organization),
        )
        .route(
            "/api/saas/organizations/:id/members",
            get(organizations::list_members),
        )
        .route(
            "/api/saas/organizations/:id/suspension",
            post(organizations::suspend_organization),
        )
        // --- tenant API keys ---------------------------------------------
        .route("/api/saas/api-keys", post(api_keys::create_key))
        .route("/api/saas/api-keys", get(api_keys::list_keys))
        .route("/api/saas/api-keys/:prefix", delete(api_keys::revoke_key))
        // --- TASK 7B: the public contract --------------------------------
        .route("/api/saas/openapi.json", get(openapi::serve))
        // --- TASK 7B: verified, idempotent provider webhooks -------------
        .merge(billing_webhook::routes())
        // --- TASK 7B: the tenant→wallet→strategy boundary ----------------
        .merge(wallet_access::routes())
        // --- TASK 7B: deterministic tenant-scoped exports ----------------
        .merge(export::routes())
        // --- TASK 7B: the authenticated tenant-scoped event stream -------
        .merge(crate::security::websocket::routes())
        // --- BATCH: billing, checkout, invoices, custody, lifecycle -----
        .merge(checkout::routes())
        .merge(invoices::routes())
        .merge(crypto_billing::routes())
        .merge(payment_webhooks::routes())
        .merge(custody::routes())
        .merge(tenant_lifecycle::routes())
        // --- BATCH 2: reconciliation, health, audit export, data lifecycle, WS auth ---
        .merge(billing_reconciliation::routes())
        .merge(custody_health::routes())
        .merge(audit_export::routes())
        .merge(platform_revenue::routes())
        .merge(data_lifecycle::routes())
        // --- BATCH 3: commercial, readiness, usage, rotation ---
        .merge(billing_status::routes())
        .merge(usage_limits::routes())
        .merge(custody_rotation::routes())
        .merge(readiness::routes())
        .merge(commercial_state::routes())
        // --- BATCH 4: security summary + backup status ---
        .merge(security_summary::routes())
        .merge(backup_status::routes())
        // --- SECOND.md §85-§89: team, security, webhooks, reports, support ---
        .merge(team::routes())
        .merge(security::routes())
        .merge(webhooks::routes())
        .merge(reports::routes())
        .merge(support::routes())
        // --- THIRD.md §133-§141: portfolio, risk, alerts, status, pricing, notifications, activity ---
        .merge(portfolio::routes())
        .merge(risk_dashboard::routes())
        .merge(alerts::routes())
        .merge(status::routes())
        .merge(pricing::routes())
        .merge(notifications::routes())
        .merge(activity::routes())
        // --- GAP-MAP v2 P2: referrals, wallet pools, SSO (OIDC + PKCE) ---
        .merge(referrals::routes())
        .merge(wallet_pools::routes())
        .merge(sso::routes())
}

/// Resolve the user behind a presented session token, without requiring a
/// tenant context.
///
/// Used by the two endpoints that exist BEFORE a tenant does: creating the
/// first organization, and reading one's own profile right after signup.
/// Everything else goes through [`middleware::authorize_request`].
pub async fn session_user(
    state: &ApiState,
    headers: &axum::http::HeaderMap,
) -> BotResult<Option<User>> {
    let presented = headers
        .get(middleware::AUTH_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let v = v.trim();
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
                .map(|s| s.trim().to_string())
        })
        .or_else(|| {
            headers
                .get(middleware::API_KEY_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim().to_string())
        })
        .filter(|v| !v.is_empty());
    let Some(presented) = presented else {
        return Ok(None);
    };

    let Some(record) = state.saas.session_by_hash(&hash_token(&presented)).await? else {
        return Ok(None);
    };
    let now = Utc::now();
    let Ok(validated) = bot_core::session::validate(Some(&record), None, now) else {
        return Ok(None);
    };
    // This helper is intentionally outside tenant-scoped middleware because
    // organization creation happens before a tenant exists. It must still
    // reject the restricted onboarding credential and stale MFA proofs; an
    // enrollment token is not a general account session.
    if record.mfa_enrollment_only {
        return Ok(None);
    }
    if let Some(organization_id) = validated.organization_id {
        match security::session_mfa_is_current(state, organization_id, record.mfa_policy_updated_at)
            .await
        {
            Ok(()) => {}
            Err(reason) if reason == "mfa_reauthentication_required" => return Ok(None),
            Err(reason) => {
                return Err(bot_core::error::BotError::db(format!(
                    "MFA policy could not be checked for the unscoped session endpoint: {reason}"
                )))
            }
        }
    } else if let Some(db) = state.db.as_deref() {
        // A legacy unscoped session cannot prove which organization's MFA
        // policy was satisfied. Refuse it when the user belongs to any
        // actively protected tenant and require tenant-scoped login.
        let protected = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM saas_runtime_records m JOIN tenant_security_policies p ON p.organization_id = m.organization_id WHERE m.kind = 'membership' AND m.user_id = $1 AND m.record->>'status' = 'active' AND p.mfa_enforced = true)",
        )
        .bind(validated.user_id.as_uuid())
        .fetch_one(db.pool())
        .await
        .map_err(|error| {
            bot_core::error::BotError::db(format!(
                "check MFA policies for the unscoped session endpoint: {error}"
            ))
        })?;
        if protected {
            return Ok(None);
        }
    }
    let Some(user) = state.saas.user(validated.user_id).await? else {
        return Ok(None);
    };
    Ok(user.can_authenticate().then_some(user))
}

/// Ensure the deployment organization exists.
///
/// A single-tenant install has no signup flow, but the SaaS API still needs
/// a tenant to resolve to. This creates (once) the organization a legacy
/// deployment key maps to, on the Business plan so every module the
/// operator already runs stays enabled. Idempotent: calling it twice
/// returns the existing row.
///
/// The Business plan is ensured for a PRE-EXISTING organization too:
/// migration 0024 backfills a legacy database by creating the deployment
/// organization from SQL (same slug `deployment`, same name `Deployment`,
/// active), and a deployment organization without a subscription would
/// fail every plan-entitlement check once the runtime entitlement gates
/// land. An operator's later plan change is never clobbered: the plan is
/// only assigned when the organization has no subscription at all.
pub async fn ensure_deployment_organization(store: &SaasStore) -> BotResult<Option<Organization>> {
    ensure_deployment_organization_with_id(store, None).await
}

/// Bootstrap the deployment organization, adopting `resolved_id` when the
/// schema has already created the row.
///
/// **Why the hint exists.** Migration 0024 installs
/// `public.deployment_organization_id()`, which CREATES the
/// `slug = 'deployment'` row with `gen_random_uuid()` when it is missing, and
/// that function is the column DEFAULT of every legacy tenant-keyed table. Any
/// deployment-global write during startup can therefore create the row before
/// this function runs. The identity lookup below reads the SaaS document
/// store's lookup table, which the SQL twin does not write, so it reports
/// "absent" and a second organization was minted with a different id: the
/// projection into `organizations` then violates
/// `organizations_slug_key` (`ON CONFLICT (id)` cannot absorb a slug
/// collision) and process startup aborted. Resolving the id through the SQL
/// twin first keeps one id for the deployment tenant across both layers.
pub async fn ensure_deployment_organization_with_id(
    store: &SaasStore,
    resolved_id: Option<OrganizationId>,
) -> BotResult<Option<Organization>> {
    let org = match store.organization_by_slug(DEPLOYMENT_ORG_SLUG).await? {
        Some(existing) => existing,
        None => {
            let now = Utc::now();
            let org = Organization::new(
                // `Default for OrganizationId` is `OrganizationId::new()`
                // (a fresh random uuid), so this is the same mint as before.
                resolved_id.unwrap_or_default(),
                DEPLOYMENT_ORG_SLUG,
                "Deployment",
                None,
                now,
            );
            store.create_organization(&org).await?;
            org
        }
    };
    // Business tier: the deployment operator already had every module.
    if store.subscription_of(org.id).await?.is_none() {
        store
            .assign_plan(org.id, PlanCode::Business, Utc::now())
            .await?;
    }
    Ok(Some(org))
}

/// Attach an owner membership for a bootstrap user (used by tests and by
/// operators seeding the first account).
pub async fn attach_owner(
    store: &SaasStore,
    organization_id: OrganizationId,
    user: &User,
) -> BotResult<Option<Membership>> {
    if let Some(existing) = store.membership(organization_id, user.id).await? {
        return Ok(Some(existing));
    }
    let m = Membership::new(
        organization_id,
        user.id,
        MembershipRole::OrgOwner,
        None,
        Utc::now(),
    );
    store.create_membership(&m).await?;
    Ok(Some(m))
}

// Existing authorization helpers take HeaderMap rather than Request parts.
// Scope the transport peer around the entire request future, preserving their
// API without inventing a trusted internal HTTP header or widening every
// handler signature. Tokio task-local scope follows polling across workers,
// isolates concurrent requests, and is NOT inherited by spawned tasks. An
// out-of-request authorization call therefore has no peer and fails closed
// when its tenant has an allowlist.
tokio::task_local! {
    static REQUEST_PEER: Option<std::net::IpAddr>;
}

pub(crate) fn request_peer() -> Option<std::net::IpAddr> {
    REQUEST_PEER.try_with(|peer| *peer).ok().flatten()
}

pub(crate) async fn scope_request_peer(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|peer| peer.0.ip());
    REQUEST_PEER.scope(peer, next.run(req)).await
}

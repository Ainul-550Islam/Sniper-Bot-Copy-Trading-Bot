//! Postgres-backed execution-ownership store (Prompt 3 §D/§L/§T) — the
//! AUTHORITATIVE [`ClaimStore`] whenever `[database]` is enabled, plus the
//! durable runtime-flag store backing kill-switch/module-gate propagation
//! (§Q).
//!
//! Acquisition is ONE atomic statement: `INSERT … ON CONFLICT DO UPDATE …
//! WHERE (lease expired | released | handoff grace elapsed) RETURNING …`.
//! Conflicting acquisitions for the same `(organization_id, execution_id)`
//! serialize and only one can hold the unexpired claim at a time. A released
//! or expired claim can be acquired again, so this is not event deduplication. Fencing (renew/verify/
//! release) is compare-and-set on `(execution_id, owner_id, claim_epoch,
//! status='claimed')`.
//!
//! VERIFIED (not asserted): [`crate::db::claims::CLAIM_ACQUIRE_SQL`] contains
//! no `SELECT …` prelude, no read-then-write window and no advisory lock —
//! the decision is taken by the upsert alone, and the `prev` CTE reads the
//! row inside the same statement (one snapshot), never before it. A unit
//! test pins that shape (`claim_acquire_is_a_single_statement`), so a future
//! refactor that reintroduces a read-then-write gap fails the suite instead
//! of racing silently. See [`claim_expiry_semantics`] for the exact meaning
//! of every timestamp.
//!
//! Fail-closed (§K/§L): any error/timeout surfaces as `Err` — the registry
//! converts it to `OwnershipUnavailable` and money paths must abort. A
//! failed release does NOT mean the claim is gone: the row keeps its lease
//! and expires on its own, and the audit history stays intact.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::postgres::PgRow;
use sqlx::Row;
use tracing::warn;

use crate::db::Database;
use crate::error::{BotError, BotResult};
use crate::models::BotModule;
use crate::ownership::{
    ClaimDecision, ClaimRequest, ClaimStatus, ClaimStore, ExecutionClaim, RuntimeFlag,
    RuntimeFlagsReader, RuntimeFlagsWriter, StoreContext,
};
use crate::risk::{GlobalRiskOracle, RealizedPnlRead};
use crate::tenant::OrganizationId;

/// The exact expiry semantics of a claim row, in one place so the SQL, the
/// docs and the tests cannot drift apart.
///
/// | column | written by | meaning |
/// |---|---|---|
/// | `claimed_at` | `claim` | when the CURRENT generation acquired the row (rewritten on every acquire/takeover) |
/// | `last_heartbeat` | `claim`, `renew`, `release` | last time the owner proved liveness; `renew` advances it and pushes `lease_until` by the SAME interval it granted last time (`lease_until - last_heartbeat`), so a renewal never inflates the lease |
/// | `lease_until` | `claim`, `renew` | expiry is enforced by `verify` and `renew`, which require `lease_until > now()`. `release` does not check expiry: the old owner may release an expired row if no takeover has changed its owner/epoch; after takeover its release is fenced |
/// | `updated_at` | every mutation | the clock the `handed_off` grace is measured from (a handed-off row is re-acquirable once `updated_at + handoff_grace <= now()`) |
///
/// Re-acquisition rules (the `WHERE` of the upsert): `status = 'released'`
/// is immediately re-acquirable; `status = 'claimed'` only once
/// `lease_until <= now()` (that path is a takeover and bumps
/// `takeover_count`); `status = 'handed_off'` only after the grace window.
/// Rows are never deleted, so the audit trail outlives every lease.
pub const fn claim_expiry_semantics() -> &'static str {
    "lease_until gates renew and verify; release can succeed after expiry \
     until a takeover changes owner/epoch; \
     handed_off re-acquirable after updated_at + handoff_grace; \
     released re-acquirable immediately; claimed re-acquirable only when \
     lease_until <= now() (takeover, epoch+1, takeover_count+1)"
}

/// The one atomic acquisition statement. Public so a test can pin its SHAPE
/// (single statement, no pre-read) — see [`claim_expiry_semantics`] and the
/// module docs.
pub const CLAIM_ACQUIRE_SQL: &str = r#"
WITH prev AS (
    SELECT status AS prev_status FROM execution_claims
     WHERE organization_id = $1 AND execution_id = $2
), ins AS (
    INSERT INTO execution_claims
        (organization_id, execution_id, kind, module, strategy, symbol, owner_id,
         claim_epoch, status, claimed_at, lease_until, last_heartbeat,
         takeover_count, previous_owner, updated_at)
    VALUES
        ($1, $2, $3, $4, $5, $6, $7, 1, 'claimed', now(),
         now() + $8::bigint * interval '1 millisecond', now(), 0, NULL, now())
    ON CONFLICT (organization_id, execution_id) DO UPDATE SET
        kind           = EXCLUDED.kind,
        module         = EXCLUDED.module,
        strategy       = EXCLUDED.strategy,
        symbol         = EXCLUDED.symbol,
        owner_id       = EXCLUDED.owner_id,
        claim_epoch    = execution_claims.claim_epoch + 1,
        status         = 'claimed',
        claimed_at     = now(),
        lease_until    = now() + $8::bigint * interval '1 millisecond',
        last_heartbeat = now(),
        takeover_count = execution_claims.takeover_count
                         + CASE WHEN execution_claims.status = 'claimed' THEN 1 ELSE 0 END,
        previous_owner = execution_claims.owner_id,
        updated_at     = now()
    WHERE execution_claims.status = 'released'
       OR (execution_claims.status = 'claimed'
           AND execution_claims.lease_until <= now())
       OR (execution_claims.status = 'handed_off'
           AND execution_claims.updated_at
               + $9::bigint * interval '1 millisecond' <= now())
    RETURNING execution_id, kind, module, strategy, symbol, owner_id,
              claim_epoch, status, claimed_at, lease_until, takeover_count,
              previous_owner
)
SELECT ins.*, COALESCE(prev.prev_status, '') AS prev_status
FROM ins LEFT JOIN prev ON TRUE
"#;

fn ms(d: std::time::Duration) -> BotResult<i64> {
    i64::try_from(d.as_millis().max(1))
        .map_err(|_| BotError::config("claim duration exceeds the signed millisecond range"))
}

fn claim_from_row(row: &PgRow) -> ExecutionClaim {
    let status_s: String = row.try_get("status").unwrap_or_default();
    ExecutionClaim {
        execution_id: row.try_get("execution_id").unwrap_or_default(),
        kind: row.try_get("kind").unwrap_or_default(),
        module: row.try_get("module").unwrap_or_default(),
        strategy: row.try_get("strategy").unwrap_or_default(),
        symbol: row.try_get("symbol").unwrap_or_default(),
        owner_id: row.try_get("owner_id").unwrap_or_default(),
        epoch: row.try_get("claim_epoch").unwrap_or(1),
        status: ClaimStatus::parse(&status_s).unwrap_or(ClaimStatus::Claimed),
        acquired_at: row.try_get("claimed_at").unwrap_or_else(|_| Utc::now()),
        lease_until: row
            .try_get("lease_until")
            .unwrap_or_else(|_| Utc::now() + ChronoDuration::seconds(45)),
        takeover_count: row.try_get("takeover_count").unwrap_or(0),
        previous_owner: row.try_get("previous_owner").ok().flatten(),
    }
}

/// Authoritative claim store: `execution_claims` (migration 0009).
pub struct PostgresClaimStore {
    db: Arc<Database>,
}

impl PostgresClaimStore {
    pub fn new(db: Arc<Database>) -> Self {
        PostgresClaimStore { db }
    }

    /// Append-only transition history (migration 0011). BEST EFFORT: an
    /// event-write failure is logged and metered but never changes the
    /// outcome of the claim operation itself — the claim row remains the
    /// authority, the events table is the audit trail (§M/§S).
    async fn record_event(
        &self,
        execution_id: &str,
        event: &str,
        owner_id: &str,
        epoch: i64,
        previous_owner: Option<&str>,
        detail: &str,
    ) {
        let res = self
            .db
            .timed(
                "claim_event",
                sqlx::query(
                    r#"INSERT INTO execution_claim_events
                           (organization_id, execution_id, event, owner_id, claim_epoch,
                            previous_owner, detail)
                       VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
                )
                .bind(
                    match crate::db::deployment_org::deployment_org_uuid(&self.db).await {
                        Ok(org) => org,
                        // Best-effort audit trail: if the deployment org
                        // cannot be resolved the claim outcome is unaffected
                        // (same discipline as the original error swallow).
                        Err(e) => {
                            warn!(execution_id, event, error = %e,
                              "claim event attribution skipped (org unresolved)");
                            return;
                        }
                    },
                )
                .bind(execution_id)
                .bind(event)
                .bind(owner_id)
                .bind(epoch)
                .bind(previous_owner)
                .bind(detail)
                .execute(self.db.pool()),
            )
            .await;
        if let Err(e) = res {
            warn!(execution_id, event, error = %e, "claim event audit write failed (claim outcome unaffected)");
        }
    }

    async fn current(&self, execution_id: &str) -> BotResult<Option<ExecutionClaim>> {
        let row = self
            .db
            .timed(
                "claim_get",
                sqlx::query(
                    "SELECT * FROM execution_claims \
                     WHERE organization_id = $1 AND execution_id = $2",
                )
                .bind(
                    crate::db::deployment_org::deployment_org_uuid(&self.db)
                        .await
                        .map_err(BotError::from)?,
                )
                .bind(execution_id)
                .fetch_optional(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        Ok(row.as_ref().map(claim_from_row))
    }
}

#[async_trait]
impl ClaimStore for PostgresClaimStore {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    async fn claim(&self, req: &ClaimRequest, ctx: &StoreContext) -> BotResult<ClaimDecision> {
        let lease_ms = ms(ctx.lease)?;
        let grace_ms = ms(ctx.handoff_grace)?;
        // One atomic statement. The `prev` CTE captures the pre-upsert status
        // so a takeover (prev='claimed' with a lapsed lease) is distinguishable
        // from a plain re-acquisition (prev='released'/'handed_off') for
        // metrics — without a second round trip or a read-modify-write race.
        // 0028: the claim arbiter is the tenant composite
        // (organization_id, execution_id). The race SHAPE is preserved
        // exactly — prev CTE, single-statement upsert, the same WHERE
        // takeover conditions, the same retry loop — only the arbiter
        // and the org bind ($1) changed. The legacy store claims FOR
        // THE DEPLOYMENT ORGANIZATION explicitly.
        const SQL: &str = CLAIM_ACQUIRE_SQL;

        let org = crate::db::deployment_org::deployment_org_uuid(&self.db)
            .await
            .map_err(BotError::from)?;
        for attempt in 0..2 {
            let row = self
                .db
                .timed(
                    "claim_acquire",
                    sqlx::query(SQL)
                        .bind(org)
                        .bind(&req.execution_id)
                        .bind(&req.kind)
                        .bind(&req.module)
                        .bind(&req.strategy)
                        .bind(&req.symbol)
                        .bind(&ctx.owner_id)
                        .bind(lease_ms)
                        .bind(grace_ms)
                        .fetch_optional(self.db.pool()),
                )
                .await
                .map_err(BotError::from)?;
            if let Some(row) = row {
                let prev_status: String = row.try_get("prev_status").unwrap_or_default();
                let claim = claim_from_row(&row);
                let event = match prev_status.as_str() {
                    "claimed" => {
                        // The prior row was still 'claimed' with a lapsed
                        // lease: an expiry-driven takeover (§J).
                        crate::obs::metrics::global()
                            .counter(
                                "bot_distributed_claim_expired_total",
                                "Claims found expired and taken over by a new replica.",
                                &[("module", req.module.as_str())],
                            )
                            .inc();
                        crate::obs::metrics::global()
                            .counter(
                                "bot_distributed_claim_takeover_total",
                                "Takeovers of expired claims by a new replica.",
                                &[("module", req.module.as_str())],
                            )
                            .inc();
                        "takeover"
                    }
                    "" => "acquired",
                    _ => "reacquired",
                };
                self.record_event(
                    &req.execution_id,
                    event,
                    &ctx.owner_id,
                    claim.epoch,
                    claim.previous_owner.as_deref(),
                    &format!(
                        "kind={} module={} symbol={}",
                        req.kind, req.module, req.symbol
                    ),
                )
                .await;
                return Ok(ClaimDecision::Acquired(claim));
            }
            // No row back: either legitimately held by someone else, or the
            // row was inserted between our upsert and this point (retry once).
            if attempt == 0 && self.current(&req.execution_id).await?.is_none() {
                continue;
            }
            let cur = self
                .current(&req.execution_id)
                .await?
                .ok_or_else(|| BotError::db("claim row vanished mid-race"))?;
            return Ok(ClaimDecision::Rejected {
                owner_id: cur.owner_id,
                epoch: cur.epoch,
                status: cur.status,
                lease_until: cur.lease_until,
            });
        }
        Err(BotError::db("claim race could not be settled"))
    }

    async fn renew(&self, execution_id: &str, owner_id: &str, epoch: i64) -> BotResult<bool> {
        // CAS on (owner, epoch, claimed) AND lease still running: an expired
        // lease is never silently resurrected by a late renewal — it must go
        // through a fresh claim (takeover path) so epoch/audit stay honest.
        // The previous grant is lease_until - last_heartbeat. Measuring
        // from claimed_at instead adds all elapsed ownership time at every
        // renewal and progressively inflates the recovery/takeover delay.
        // Keep the interval itself so sub-second grants retain precision.
        const SQL: &str = r#"
UPDATE execution_claims
SET lease_until    = now() + GREATEST(
        lease_until - last_heartbeat, interval '1 millisecond'
    ),
    last_heartbeat = now(),
    updated_at     = now()
WHERE organization_id = $1 AND execution_id = $2
  AND owner_id = $3 AND claim_epoch = $4
  AND status = 'claimed' AND lease_until > now()
"#;
        let res = self
            .db
            .timed(
                "claim_renew",
                sqlx::query(SQL)
                    .bind(
                        crate::db::deployment_org::deployment_org_uuid(&self.db)
                            .await
                            .map_err(BotError::from)?,
                    )
                    .bind(execution_id)
                    .bind(owner_id)
                    .bind(epoch)
                    .execute(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        let ok = res.rows_affected() == 1;
        if !ok {
            let detail = match self.current(execution_id).await {
                Ok(Some(cur)) => format!(
                    "current: owner={} epoch={} status={} lease_until={}",
                    cur.owner_id,
                    cur.epoch,
                    cur.status.as_str(),
                    cur.lease_until
                ),
                _ => "current: <unavailable>".to_string(),
            };
            self.record_event(
                execution_id,
                "renew_rejected",
                owner_id,
                epoch,
                None,
                &detail,
            )
            .await;
        }
        Ok(ok)
    }

    async fn verify(&self, execution_id: &str, owner_id: &str, epoch: i64) -> BotResult<bool> {
        const SQL: &str = r#"
SELECT 1 FROM execution_claims
WHERE organization_id = $1 AND execution_id = $2
  AND owner_id = $3 AND claim_epoch = $4
  AND status = 'claimed' AND lease_until > now()
"#;
        let row = self
            .db
            .timed(
                "claim_verify",
                sqlx::query(SQL)
                    .bind(
                        crate::db::deployment_org::deployment_org_uuid(&self.db)
                            .await
                            .map_err(BotError::from)?,
                    )
                    .bind(execution_id)
                    .bind(owner_id)
                    .bind(epoch)
                    .fetch_optional(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        if row.is_none() {
            // A money-moving continuation is about to be blocked — record
            // WHY (who holds it now) for the audit trail (§S).
            let detail = match self.current(execution_id).await {
                Ok(Some(cur)) => format!(
                    "current: owner={} epoch={} status={} lease_until={}",
                    cur.owner_id,
                    cur.epoch,
                    cur.status.as_str(),
                    cur.lease_until
                ),
                Ok(None) => "current: <absent>".to_string(),
                Err(_) => "current: <unavailable>".to_string(),
            };
            self.record_event(execution_id, "fenced", owner_id, epoch, None, &detail)
                .await;
        }
        Ok(row.is_some())
    }

    async fn release(
        &self,
        execution_id: &str,
        owner_id: &str,
        epoch: i64,
        mode: ClaimStatus,
    ) -> BotResult<bool> {
        debug_assert!(mode != ClaimStatus::Claimed);
        const SQL: &str = r#"
UPDATE execution_claims
SET status = $5, last_heartbeat = now(), updated_at = now()
WHERE organization_id = $1 AND execution_id = $2
  AND owner_id = $3 AND claim_epoch = $4
  AND status = 'claimed'
"#;
        let res = self
            .db
            .timed(
                "claim_release",
                sqlx::query(SQL)
                    .bind(
                        crate::db::deployment_org::deployment_org_uuid(&self.db)
                            .await
                            .map_err(BotError::from)?,
                    )
                    .bind(execution_id)
                    .bind(owner_id)
                    .bind(epoch)
                    .bind(mode.as_str())
                    .execute(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        let ok = res.rows_affected() == 1;
        if ok {
            self.record_event(execution_id, mode.as_str(), owner_id, epoch, None, "")
                .await;
        }
        Ok(ok)
    }

    async fn get(&self, execution_id: &str) -> BotResult<Option<ExecutionClaim>> {
        self.current(execution_id).await
    }
}

/// One row of the append-only claim history (migration 0011).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ClaimEvent {
    pub execution_id: String,
    /// acquired | reacquired | takeover | released | handed_off | fenced |
    /// renew_rejected
    pub event: String,
    pub owner_id: String,
    pub epoch: i64,
    pub previous_owner: Option<String>,
    pub detail: String,
    pub created_at: DateTime<Utc>,
}

impl PostgresClaimStore {
    /// Full transition lineage of one logical execution (§S): every
    /// generation, oldest first. Empty when the id was never claimed.
    pub async fn events(&self, execution_id: &str) -> BotResult<Vec<ClaimEvent>> {
        let rows = self
            .db
            .timed(
                "claim_events",
                sqlx::query(
                    "SELECT * FROM execution_claim_events \
                     WHERE organization_id = $1 AND execution_id = $2 ORDER BY id",
                )
                .bind(
                    crate::db::deployment_org::deployment_org_uuid(&self.db)
                        .await
                        .map_err(BotError::from)?,
                )
                .bind(execution_id)
                .fetch_all(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        Ok(rows
            .iter()
            .map(|row| ClaimEvent {
                execution_id: row.try_get("execution_id").unwrap_or_default(),
                event: row.try_get("event").unwrap_or_default(),
                owner_id: row.try_get("owner_id").unwrap_or_default(),
                epoch: row.try_get("claim_epoch").unwrap_or(0),
                previous_owner: row.try_get("previous_owner").ok().flatten(),
                detail: row.try_get("detail").unwrap_or_default(),
                created_at: row
                    .try_get::<DateTime<Utc>, _>("created_at")
                    .unwrap_or_else(|_| Utc::now()),
            })
            .collect())
    }
}

/// Durable runtime flags (§Q): `runtime_flags` (migration 0010).
pub struct PostgresFlags {
    db: Arc<Database>,
}

impl PostgresFlags {
    pub fn new(db: Arc<Database>) -> Self {
        PostgresFlags { db }
    }
}

#[async_trait]
impl RuntimeFlagsWriter for PostgresFlags {
    async fn write(&self, flag: &str, enabled: bool, reason: &str, updated_by: &str) {
        const SQL: &str = r#"
INSERT INTO runtime_flags (flag, enabled, reason, updated_by, updated_at)
VALUES ($1, $2, $3, $4, now())
ON CONFLICT (flag) DO UPDATE SET
    enabled    = EXCLUDED.enabled,
    reason     = EXCLUDED.reason,
    updated_by = EXCLUDED.updated_by,
    updated_at = now()
"#;
        let res = self
            .db
            .timed(
                "flags_write",
                sqlx::query(SQL)
                    .bind(flag)
                    .bind(enabled)
                    .bind(reason)
                    .bind(updated_by)
                    .execute(self.db.pool()),
            )
            .await;
        if let Err(e) = res {
            // Best-effort write side: the local replica already applied the
            // flag; remote replicas will converge on the next successful
            // write or keep their (safe) local view. Never panics, never
            // silently pretends success — logged loudly.
            warn!(flag, enabled, error = %e, "runtime flag publish FAILED (remote replicas will not see this change until a later write succeeds)");
        }
    }
}

#[async_trait]
impl RuntimeFlagsReader for PostgresFlags {
    async fn read_all(&self) -> BotResult<Vec<RuntimeFlag>> {
        let rows = self
            .db
            .timed(
                "flags_read",
                sqlx::query("SELECT * FROM runtime_flags ORDER BY flag").fetch_all(self.db.pool()),
            )
            .await
            .map_err(BotError::from)?;
        Ok(rows
            .iter()
            .map(|row| RuntimeFlag {
                flag: row.try_get("flag").unwrap_or_default(),
                enabled: row.try_get("enabled").unwrap_or(false),
                reason: row.try_get("reason").unwrap_or_default(),
                updated_by: row.try_get("updated_by").unwrap_or_default(),
                updated_at: row
                    .try_get::<DateTime<Utc>, _>("updated_at")
                    .unwrap_or_else(|_| Utc::now()),
            })
            .collect())
    }
}

/// Cluster-wide [`GlobalRiskOracle`] over the shared positions table:
/// open-position capacity and today's realized PnL as seen by ALL replicas.
///
/// `realized_today` sums the persisted cumulative exit PnL for positions
/// closed today (UTC). Legacy rows with unknown partial-exit allocation make
/// the oracle return None, failing the daily-loss gate closed rather than
/// deriving a value from the shrinking remaining cost basis.
pub struct PostgresRiskOracle {
    db: Arc<Database>,
}

impl PostgresRiskOracle {
    pub fn new(db: Arc<Database>) -> Self {
        PostgresRiskOracle { db }
    }

    /// A cumulative lifecycle PnL cannot safely be attributed to one UTC day
    /// when the position spans days or has an open partial exit. Reject those
    /// cases instead of hiding a loss or double-counting prior-day exits.
    async fn daily_pnl_projection_complete(
        &self,
        conn: &mut sqlx::PgConnection,
        organization: Option<OrganizationId>,
        source: Option<&str>,
    ) -> Option<bool> {
        let row = self
            .db
            .timed(
                "risk_daily_pnl_projection_complete",
                sqlx::query(
                    "SELECT NOT EXISTS (
                         SELECT 1 FROM positions p
                         WHERE ($1::uuid IS NULL OR p.organization_id = $1)
                           AND ($2::text IS NULL OR p.source = $2)
                           AND (
                               (p.closed_at >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                                AND p.closed_at < (date_trunc('day', now() AT TIME ZONE 'UTC') + INTERVAL '1 day') AT TIME ZONE 'UTC'
                                AND (p.realized_pnl_quote IS NULL OR
                                     p.opened_at < date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'))
                               OR
                               (p.status IN ('open','closing')
                                AND ((p.realized_at >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                                      AND p.realized_at < (date_trunc('day', now() AT TIME ZONE 'UTC') + INTERVAL '1 day') AT TIME ZONE 'UTC')
                                     OR (p.realized_at IS NULL AND
                                         (p.realized_quote <> 0 OR COALESCE(p.realized_pnl_quote, 0) <> 0))))
                           )
                     ) AS complete",
                )
                .bind(organization.map(|org| org.0))
                .bind(source)
                .fetch_one(&mut *conn),
            )
            .await
            .ok()?;
        row.try_get("complete").ok()
    }

    /// Polymarket fills are journaled separately from generic positions.
    /// When a fill lacks a matching tenant position projection, daily PnL
    /// cannot be trusted and tenant entries must fail closed.
    ///
    /// The window is the SAME one `risk_realized_today` sums — today's UTC day,
    /// lower AND upper bound. Asking a wider question than the number it guards
    /// made a single future-dated, unprojected fill report "incomplete" forever:
    /// every entry then failed closed with `GlobalUnavailable`, today and every
    /// day after, for a row the sum never looked at (gap #6).
    async fn polymarket_pnl_projection_complete(
        &self,
        conn: &mut sqlx::PgConnection,
        organization: Option<OrganizationId>,
    ) -> Option<bool> {
        let row = self
            .db
            .timed(
                "risk_poly_pnl_projection_complete",
                sqlx::query(
                    "SELECT NOT EXISTS (
                         SELECT 1 FROM poly_fills f
                         WHERE ($1::uuid IS NULL OR f.organization_id = $1)
                           AND f.ts >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                           AND f.ts < (date_trunc('day', now() AT TIME ZONE 'UTC') + INTERVAL '1 day') AT TIME ZONE 'UTC'
                           AND (f.position_id IS NULL OR NOT EXISTS (
                               SELECT 1 FROM positions p
                               WHERE p.organization_id = f.organization_id
                                 AND p.id = f.position_id AND p.source = 'polymarket'
                                 AND (f.side <> 'sell' OR
                                      (p.closed_at IS NOT NULL AND p.realized_pnl_quote IS NOT NULL))
                           ))
                     ) AS complete",
                )
                .bind(organization.map(|org| org.0))
                .fetch_one(&mut *conn),
            )
            .await
            .ok()?;
        row.try_get("complete").ok()
    }

    /// Read today's realized PnL from ONE snapshot (gap #44).
    ///
    /// The completeness guards and the sum are one decision, not three: if
    /// they ran on separate pool connections, a writer could commit an
    /// UNPROJECTED row between "the book is complete" and "here is the
    /// number", and the gate would trade on a figure it had just certified
    /// as complete while the book was already not. `REPEATABLE READ` pins
    /// every statement in this transaction to the snapshot taken at its
    /// first read, so completeness and sum describe the same instant.
    ///
    /// `READ ONLY` keeps the pin cheap and makes it impossible for a risk
    /// read to write. Any failure to open or pin the snapshot is
    /// `Unavailable` — never a number read without the guarantee.
    async fn realized_pnl_read(
        &self,
        organization: Option<OrganizationId>,
        source: Option<&str>,
    ) -> RealizedPnlRead {
        let mut tx = match self.db.pool().begin().await {
            Ok(tx) => tx,
            Err(_) => return RealizedPnlRead::Unavailable,
        };
        if sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return RealizedPnlRead::Unavailable;
        }

        match self
            .daily_pnl_projection_complete(&mut tx, organization, source)
            .await
        {
            Some(true) => {}
            Some(false) => return RealizedPnlRead::Incomplete,
            None => return RealizedPnlRead::Unavailable,
        }

        if source.is_none() || source == Some("polymarket") {
            match self
                .polymarket_pnl_projection_complete(&mut tx, organization)
                .await
            {
                Some(true) => {}
                Some(false) => return RealizedPnlRead::Incomplete,
                None => return RealizedPnlRead::Unavailable,
            }
        }

        let row = match self
            .db
            .timed(
                "risk_realized_today",
                sqlx::query(
                    "SELECT CASE WHEN COUNT(*) FILTER (WHERE realized_pnl_quote IS NULL) > 0
                            THEN NULL::double precision
                            ELSE COALESCE(SUM(realized_pnl_quote), 0)::double precision END AS pnl
                     FROM positions
                     WHERE closed_at IS NOT NULL
                       AND closed_at >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                       AND closed_at < (date_trunc('day', now() AT TIME ZONE 'UTC') + INTERVAL '1 day') AT TIME ZONE 'UTC'
                       AND ($1::uuid IS NULL OR organization_id = $1)
                       AND ($2::text IS NULL OR source = $2)",
                )
                .bind(organization.map(|org| org.0))
                .bind(source)
                .fetch_one(&mut *tx),
            )
            .await
        {
            Ok(row) => row,
            Err(_) => return RealizedPnlRead::Unavailable,
        };
        match row.try_get::<Option<f64>, _>("pnl") {
            Ok(Some(value)) if value.is_finite() => RealizedPnlRead::Known(value),
            Ok(Some(_)) | Ok(None) => RealizedPnlRead::Incomplete,
            Err(_) => RealizedPnlRead::Unavailable,
        }
    }
}

#[async_trait]
impl GlobalRiskOracle for PostgresRiskOracle {
    async fn count_open(&self, module: BotModule) -> Option<usize> {
        self.count_open_for(None, module).await
    }

    async fn realized_today(&self) -> Option<f64> {
        self.realized_today_for(None).await
    }

    /// Tenant-scoped capacity read. With `organization = Some(org)` the
    /// query carries `AND organization_id = $2`, so another tenant's open
    /// positions can never consume this tenant's capacity. `None` keeps the
    /// deployment-wide read for single-operator mode.
    async fn count_open_for(
        &self,
        organization: Option<OrganizationId>,
        module: BotModule,
    ) -> Option<usize> {
        let source = match module {
            BotModule::Sniper => "sniper",
            BotModule::Copy => "copy",
            BotModule::Polymarket => "polymarket",
            BotModule::Contract | BotModule::Telegram => return None,
        };
        if module == BotModule::Polymarket {
            let row = self
                .db
                .timed(
                    "risk_count_open_poly",
                    sqlx::query(
                        "SELECT (
                             SELECT count(*) FROM positions
                             WHERE status IN ('open','closing') AND source = 'polymarket'
                               AND ($1::uuid IS NULL OR organization_id = $1)
                         ) + (
                             SELECT count(DISTINCT (o.organization_id, COALESCE(o.position_id, o.venue_order_id)))
                             FROM poly_orders o
                             WHERE ($1::uuid IS NULL OR o.organization_id = $1)
                               AND o.closed_at IS NULL AND o.side = 'buy'
                               AND NOT EXISTS (
                                   SELECT 1 FROM positions p
                                   WHERE p.organization_id = o.organization_id
                                     AND p.id = o.position_id AND p.source = 'polymarket'
                                     AND p.status IN ('open','closing')
                               )
                         ) AS n",
                    )
                    .bind(organization.map(|org| org.0))
                    .fetch_one(self.db.pool()),
                )
                .await
                .ok()?;
            let n: i64 = row.try_get("n").ok()?;
            return Some(n.max(0) as usize);
        }
        let mut q = sqlx::query(match organization {
            Some(_) => {
                "SELECT count(*)::bigint AS n FROM positions
                 WHERE status IN ('open','closing') AND source = $1
                   AND organization_id = $2"
            }
            None => {
                "SELECT count(*)::bigint AS n FROM positions
                 WHERE status IN ('open','closing') AND source = $1"
            }
        })
        .bind(source);
        if let Some(org) = organization {
            q = q.bind(org.0);
        }
        let row = self
            .db
            .timed("risk_count_open", q.fetch_one(self.db.pool()))
            .await
            .ok()?;
        let n: i64 = row.try_get("n").ok()?;
        Some(n.max(0) as usize)
    }

    /// Tenant-scoped daily-loss read. With `organization = Some(org)` one
    /// tenant's losses can no longer trip another tenant's daily-loss gate
    /// (nor be inferred from it).
    async fn realized_today_for(&self, organization: Option<OrganizationId>) -> Option<f64> {
        match self.realized_pnl_read(organization, None).await {
            RealizedPnlRead::Known(value) => Some(value),
            RealizedPnlRead::Unavailable | RealizedPnlRead::Incomplete => None,
        }
    }

    async fn realized_today_status_for(
        &self,
        organization: Option<OrganizationId>,
    ) -> RealizedPnlRead {
        self.realized_pnl_read(organization, None).await
    }

    async fn realized_today_for_module(
        &self,
        organization: Option<OrganizationId>,
        module: BotModule,
    ) -> Option<f64> {
        match self
            .realized_today_status_for_module(organization, module)
            .await
        {
            RealizedPnlRead::Known(value) => Some(value),
            RealizedPnlRead::Unavailable | RealizedPnlRead::Incomplete => None,
        }
    }

    async fn realized_today_status_for_module(
        &self,
        organization: Option<OrganizationId>,
        module: BotModule,
    ) -> RealizedPnlRead {
        let source = match module {
            BotModule::Sniper => "sniper",
            BotModule::Copy => "copy",
            BotModule::Polymarket => "polymarket",
            BotModule::Contract | BotModule::Telegram => return RealizedPnlRead::Known(0.0),
        };
        self.realized_pnl_read(organization, Some(source)).await
    }

    async fn has_open_symbol_for(
        &self,
        organization: OrganizationId,
        module: BotModule,
        symbol: &str,
    ) -> Option<bool> {
        let source = match module {
            BotModule::Sniper => "sniper",
            BotModule::Copy => "copy",
            BotModule::Polymarket => "polymarket",
            BotModule::Contract | BotModule::Telegram => return Some(false),
        };
        if module == BotModule::Polymarket {
            let row = self
                .db
                .timed(
                    "risk_has_open_poly_symbol",
                    sqlx::query(
                        "SELECT (
                             EXISTS (
                                 SELECT 1 FROM positions
                                 WHERE status IN ('open','closing') AND source = 'polymarket'
                                   AND organization_id = $1 AND symbol = $2
                             ) OR EXISTS (
                                 SELECT 1 FROM poly_orders
                                 WHERE organization_id = $1 AND closed_at IS NULL
                                   AND side = 'buy' AND token_id = $2
                             )
                         ) AS is_open",
                    )
                    .bind(organization.0)
                    .bind(symbol)
                    .fetch_one(self.db.pool()),
                )
                .await
                .ok()?;
            return row.try_get("is_open").ok();
        }
        let row = self
            .db
            .timed(
                "risk_has_open_symbol",
                sqlx::query(
                    "SELECT EXISTS(
                         SELECT 1 FROM positions
                         WHERE status IN ('open','closing') AND source = $1
                           AND symbol = $2 AND organization_id = $3
                     ) AS is_open",
                )
                .bind(source)
                .bind(symbol)
                .bind(organization.0)
                .fetch_one(self.db.pool()),
            )
            .await
            .ok()?;
        row.try_get("is_open").ok()
    }

    async fn open_exposure_for(
        &self,
        organization: OrganizationId,
        module: BotModule,
    ) -> Option<f64> {
        if module == BotModule::Polymarket {
            let row = self
                .db
                .timed(
                    "risk_open_exposure_poly",
                    sqlx::query(
                        "SELECT CASE WHEN EXISTS (
                             SELECT 1 FROM positions
                             WHERE status IN ('open','closing') AND source = 'polymarket'
                               AND organization_id = $1 AND quote_symbol IS DISTINCT FROM 'USDC'
                         ) THEN NULL::double precision ELSE
                             COALESCE((
                                 SELECT SUM(cost_basis) FROM positions
                                 WHERE status IN ('open','closing') AND source = 'polymarket'
                                   AND quote_symbol = 'USDC' AND organization_id = $1
                             ), 0) + COALESCE((
                                 SELECT SUM(CASE WHEN EXISTS (
                                     SELECT 1 FROM positions p
                                     WHERE p.organization_id = $1 AND p.id = o.position_id
                                       AND p.source = 'polymarket' AND p.status IN ('open','closing')
                                 ) THEN GREATEST(o.size_tokens - o.size_matched, 0) * o.limit_price
                                   ELSE o.size_tokens * o.limit_price END)
                                 FROM poly_orders o
                                 WHERE o.organization_id = $1 AND o.closed_at IS NULL
                                   AND o.side = 'buy'
                             ), 0)::double precision END AS exposure",
                    )
                    .bind(organization.0)
                    .fetch_one(self.db.pool()),
                )
                .await
                .ok()?;
            return row.try_get("exposure").ok();
        }
        let (source, quote_symbol) = match module {
            BotModule::Sniper => ("sniper", "SOL"),
            BotModule::Copy => ("copy", "SOL"),
            BotModule::Polymarket => ("polymarket", "USDC"),
            BotModule::Contract | BotModule::Telegram => return Some(0.0),
        };
        let row = self
            .db
            .timed(
                "risk_open_exposure",
                sqlx::query(
                    "SELECT CASE WHEN EXISTS (
                         SELECT 1 FROM positions
                         WHERE status IN ('open','closing') AND source = $1
                           AND organization_id = $3 AND quote_symbol IS DISTINCT FROM $2
                     ) THEN NULL::double precision
                     ELSE COALESCE(SUM(cost_basis), 0)::double precision END AS exposure
                     FROM positions
                     WHERE status IN ('open','closing') AND source = $1
                       AND quote_symbol = $2 AND organization_id = $3",
                )
                .bind(source)
                .bind(quote_symbol)
                .bind(organization.0)
                .fetch_one(self.db.pool()),
            )
            .await
            .ok()?;
        row.try_get("exposure").ok()
    }
}

#[cfg(test)]
mod atomic_shape_tests {
    //! Static pins on the arbitration SQL (no database required).
    //!
    //! The Postgres claim is only atomic because the ENTIRE decision is one
    //! statement: a `WITH prev … INSERT … ON CONFLICT … WHERE … RETURNING`.
    //! These tests fail the moment somebody reintroduces a read-then-write
    //! window (a `SELECT` prelude, a separate "check then insert", an advisory
    //! lock around two round trips) — the exact defect class that makes two
    //! replicas believe they both own one execution.

    use super::{claim_expiry_semantics, CLAIM_ACQUIRE_SQL};

    fn normalised() -> String {
        CLAIM_ACQUIRE_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase()
    }

    #[test]
    fn claim_acquire_is_a_single_statement() {
        let sql = normalised();
        // Exactly one terminating semicolon, and it is the final character:
        // a second statement would mean two round trips per decision.
        assert_eq!(
            sql.matches(';').count(),
            0,
            "the acquisition SQL must not contain ';' — one statement only"
        );
        // The decision is the upsert, not a preceding read.
        assert!(
            sql.starts_with("WITH PREV AS"),
            "the statement must open with the `prev` CTE: {}",
            &sql[..40.min(sql.len())]
        );
        assert!(
            sql.contains("INSERT INTO EXECUTION_CLAIMS"),
            "the upsert must be part of the same statement"
        );
        assert!(
            sql.contains("ON CONFLICT (ORGANIZATION_ID, EXECUTION_ID) DO UPDATE"),
            "the arbiter must be the tenant composite (organization_id, execution_id)"
        );
        assert!(
            sql.contains("RETURNING"),
            "the winner is decided by what the upsert RETURNS, never by a follow-up read"
        );
        // No advisory-lock alternative: a lock around two round trips is a
        // read-then-write window with extra steps.
        assert!(
            !sql.contains("ADVISORY_LOCK"),
            "no advisory lock — it would reintroduce a multi-statement critical section"
        );
        // No pre-read: the only `SELECT` allowed is the `prev` CTE (inside the
        // statement, same snapshot) and the final projection of `ins`.
        let selects = sql.matches("SELECT").count();
        assert_eq!(
            selects, 2,
            "expected exactly 2 SELECTs (the `prev` CTE and the final projection), found {selects}"
        );
    }

    #[test]
    fn takeover_and_reacquisition_conditions_are_explicit() {
        let sql = normalised();
        for required in [
            "EXECUTION_CLAIMS.STATUS = 'RELEASED'",
            "EXECUTION_CLAIMS.STATUS = 'CLAIMED' AND EXECUTION_CLAIMS.LEASE_UNTIL <= NOW()",
            "EXECUTION_CLAIMS.STATUS = 'HANDED_OFF'",
            "INTERVAL '1 MILLISECOND' <= NOW()",
        ] {
            assert!(
                sql.contains(required),
                "missing re-acquisition condition: {required}"
            );
        }
        // Epoch fencing: a takeover must bump the epoch and record the prior
        // owner, otherwise a fenced replica could pass `verify`.
        assert!(sql.contains("CLAIM_EPOCH = EXECUTION_CLAIMS.CLAIM_EPOCH + 1"));
        assert!(sql.contains("PREVIOUS_OWNER = EXECUTION_CLAIMS.OWNER_ID"));
        assert!(sql.contains("TAKEOVER_COUNT"));
    }

    #[test]
    fn expiry_semantics_are_documented() {
        let doc = claim_expiry_semantics();
        for needle in ["lease_until", "handed_off", "released", "takeover"] {
            assert!(
                doc.contains(needle),
                "expiry semantics must name `{needle}`: {doc}"
            );
        }
    }
}

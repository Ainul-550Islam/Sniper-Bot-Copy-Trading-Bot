//! Durable, tenant-scoped storage for module control overrides (§S-2).
//!
//! # Why this module exists
//!
//! The tenant kill-switch used to live in a process-global
//! `OnceLock<Mutex<HashMap<(OrganizationId, BotModule), _>>>`. Three
//! consequences, all of them bad for a system that moves money:
//!
//! * a tenant pressing "pause sniper" paused it on exactly ONE replica —
//!   every other replica kept trading;
//! * a process restart silently re-enabled every paused module;
//! * there was no record an auditor could read of who paused what, when.
//!
//! This module makes PostgreSQL the authority (table
//! `tenant_module_controls`, migration 0036) and keeps the in-process map
//! strictly as a **read-through cache** in front of it.
//!
//! # Degraded mode is explicit, not accidental
//!
//! When no database is attached (the memory-only operator/dev mode, and
//! the unit tests) the cache IS the store — byte-for-byte the previous
//! behaviour. [`ModuleControlStore::is_durable`] reports which mode is
//! active so a status surface can tell the truth instead of implying
//! durability it does not have.
//!
//! When a database IS attached but a read fails, the store returns an
//! explicit error and the status surface reports `effective_state: unknown`.
//! A stale replica cache must never be presented as the current kill-switch
//! state, because an unavailable authoritative read cannot prove that a
//! module is enabled or paused.
//!
//! A WRITE also fails CLOSED: if the durable write does not land, the caller
//! is told it did not land. A tenant must never be shown a successful control
//! action when it exists only in one replica's RAM.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use bot_core::db::Database;
use bot_core::models::BotModule;
use bot_core::tenant::OrganizationId;
use chrono::{DateTime, Utc};
use sqlx::Row;

/// A tenant-level module control override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleControlOverride {
    /// The override state: `false` = tenant paused the module.
    pub enabled: bool,
    /// Why (for disables; empty for enables).
    pub reason: String,
    /// When the override was last written.
    pub updated_at: DateTime<Utc>,
    /// Non-secret actor label from the authenticated context.
    pub updated_by: String,
    /// Optimistic-concurrency token of the persisted row (`0` in the
    /// memory-only mode, which has no concurrent writers to lose).
    pub version: i64,
}

/// Why a durable control write could not be completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlStoreError {
    /// The write definitively did NOT apply: the database rejected the
    /// statement (constraint/RLS/syntax), or no connection was ever acquired
    /// so the statement never ran. The string is a sanitised description —
    /// it never carries row data.
    Backend(String),
    /// The write outcome is genuinely UNCERTAIN: a transport failure or a
    /// commit-phase error means the statement may have committed before the
    /// connection dropped. The caller must NOT assume the previous state is
    /// unchanged; it must reconcile the authoritative state before retrying.
    /// (GAP 124: a storage failure must not assert "not applied" when the
    /// commit outcome is unprovable.)
    OutcomeUncertain(String),
}

impl std::fmt::Display for ControlStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlStoreError::Backend(detail) => {
                write!(f, "module control store unavailable: {detail}")
            }
            ControlStoreError::OutcomeUncertain(detail) => {
                write!(f, "module control write outcome uncertain: {detail}")
            }
        }
    }
}

/// Classify a write error honestly (GAP 124). A database rejection or a
/// failure to acquire a connection means the statement definitively did not
/// apply (`Backend`). A transport/IO failure means the statement may have
/// committed before the connection dropped — the outcome is unknown
/// (`OutcomeUncertain`), never a false "not applied".
fn classify_write_error(error: sqlx::Error) -> ControlStoreError {
    match error {
        // The server processed and rejected the statement: not applied.
        sqlx::Error::Database(_) => ControlStoreError::Backend(error.to_string()),
        // No connection was checked out: the statement never ran.
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
            ControlStoreError::Backend(error.to_string())
        }
        // Transport failure mid/after send: the write may have landed.
        _ => ControlStoreError::OutcomeUncertain(error.to_string()),
    }
}

impl std::error::Error for ControlStoreError {}

/// What claiming an idempotency token proved (A111).
///
/// A control action is a money-safety operation: a client whose request
/// times out retries, and the retry must not restamp the override as a
/// second operator action.
#[derive(Debug, Clone, PartialEq)]
pub enum IdempotencyClaim {
    /// This request owns the token: perform the action, then record its
    /// outcome with [`ModuleControlStore::record_control_token`].
    Fresh,
    /// The same action already completed. Replay the recorded outcome
    /// verbatim; write nothing.
    Replay(serde_json::Value),
    /// The same action is being performed right now by another request.
    /// The caller must retry, not assume an outcome.
    InFlight,
    /// The token was already used for a DIFFERENT action. Refused: a token
    /// names one intent, and silently replaying the old result would answer
    /// a question the caller did not ask.
    Conflict,
}

type CacheKey = (OrganizationId, BotModule);

/// Process-local read-through cache / memory-mode store.
fn cache() -> &'static Mutex<HashMap<CacheKey, ModuleControlOverride>> {
    static S: OnceLock<Mutex<HashMap<CacheKey, ModuleControlOverride>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Memory-mode idempotency claims: `(org, module, token)` → the action
/// fingerprint and the recorded outcome (`None` while in flight).
///
/// Only used when no database is attached. `is_durable()` reports that
/// honestly, and the API tells the caller its token does not survive a
/// restart or reach another replica.
type TokenKey = (OrganizationId, BotModule, String);

/// `(action fingerprint, recorded outcome)` per claimed token.
type TokenEntry = (String, Option<serde_json::Value>);
type TokenCache = HashMap<TokenKey, TokenEntry>;

fn token_cache() -> &'static Mutex<TokenCache> {
    static S: OnceLock<Mutex<TokenCache>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &CacheKey) -> Option<ModuleControlOverride> {
    cache().lock().ok()?.get(key).cloned()
}

fn cache_put(key: CacheKey, value: ModuleControlOverride) {
    if let Ok(mut map) = cache().lock() {
        map.insert(key, value);
    }
}

fn cache_remove(key: &CacheKey) -> bool {
    match cache().lock() {
        Ok(mut map) => map.remove(key).is_some(),
        Err(_) => false,
    }
}

/// Drop every cached entry. Used by tests, and after a restore so a stale
/// cache cannot outlive the data it mirrors.
pub fn reset_cache() {
    if let Ok(mut map) = cache().lock() {
        map.clear();
    }
    if let Ok(mut map) = token_cache().lock() {
        map.clear();
    }
}

/// The tenant module-control repository.
///
/// Construct one per [`crate::api::ApiState`]; it is cheap to clone (an
/// `Option<Arc<Database>>`) and holds no connection of its own.
#[derive(Clone, Default)]
pub struct ModuleControlStore {
    db: Option<Arc<Database>>,
}

impl std::fmt::Debug for ModuleControlStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleControlStore")
            .field("durable", &self.db.is_some())
            .finish()
    }
}

impl ModuleControlStore {
    /// Build a store over the attached database. `None` selects the
    /// memory-only mode (dev/tests) with the previous semantics.
    pub fn new(db: Option<Arc<Database>>) -> Self {
        ModuleControlStore { db }
    }

    /// Is PostgreSQL the authority for this store?
    ///
    /// `false` means module controls are process-local and do NOT survive
    /// a restart — a status surface must say so rather than imply
    /// durability.
    pub fn is_durable(&self) -> bool {
        self.db.is_some()
    }

    /// Read THIS organization's override for a module.
    ///
    /// `Ok(None)` is the honest "no tenant override": the effective state
    /// is then the entitlement-governed default. `Err` means the
    /// authoritative state could not be read and must not be replaced by a
    /// cached guess.
    pub async fn override_for(
        &self,
        org: OrganizationId,
        module: BotModule,
    ) -> Result<Option<ModuleControlOverride>, ControlStoreError> {
        let key = (org, module);
        let Some(db) = &self.db else {
            return Ok(cache_get(&key));
        };

        let row = sqlx::query(
            "SELECT enabled, reason, updated_at, updated_by, version
               FROM tenant_module_controls
              WHERE organization_id = $1 AND module = $2",
        )
        .bind(org.0)
        .bind(module.as_str())
        .fetch_optional(db.pool())
        .await
        .map_err(|error| {
            tracing::error!(
                error = %error,
                organization = %org,
                module = module.as_str(),
                "module control read failed; refusing to report a stale cached state"
            );
            ControlStoreError::Backend(error.to_string())
        })?;

        let Some(row) = row else {
            // Authoritative absence — drop any stale cached entry so a
            // cleared override cannot be resurrected by a later read.
            cache_remove(&key);
            return Ok(None);
        };

        let entry = ModuleControlOverride {
            enabled: row.try_get("enabled").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control enabled value: {error}"))
            })?,
            reason: row.try_get("reason").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control reason value: {error}"))
            })?,
            updated_at: row.try_get("updated_at").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control timestamp: {error}"))
            })?,
            updated_by: row.try_get("updated_by").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control actor value: {error}"))
            })?,
            version: row.try_get("version").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control version: {error}"))
            })?,
        };
        cache_put(key, entry.clone());
        Ok(Some(entry))
    }

    /// Record an override for THIS organization's module.
    ///
    /// Fails CLOSED: an `Err` means the override is NOT in effect
    /// anywhere, and the caller must not report success to the tenant.
    /// The `version` column is bumped on every write so a concurrent
    /// replica's update is visible rather than silently overwritten.
    #[allow(clippy::too_many_arguments)]
    pub async fn apply_override(
        &self,
        org: OrganizationId,
        module: BotModule,
        enabled: bool,
        reason: &str,
        updated_by: &str,
        correlation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ModuleControlOverride, ControlStoreError> {
        let key = (org, module);
        let Some(db) = &self.db else {
            let entry = ModuleControlOverride {
                enabled,
                reason: reason.to_string(),
                updated_at: now,
                updated_by: updated_by.to_string(),
                version: 0,
            };
            cache_put(key, entry.clone());
            return Ok(entry);
        };

        // Tenant-composite arbiter, exactly as 0026–0033 established for
        // every tenant-local upsert in this codebase.
        let row = sqlx::query(
            "INSERT INTO tenant_module_controls
                 (organization_id, module, enabled, reason, version,
                  updated_by, correlation_id, created_at, updated_at)
             VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $7)
             ON CONFLICT (organization_id, module) DO UPDATE
                SET enabled        = EXCLUDED.enabled,
                    reason         = EXCLUDED.reason,
                    updated_by     = EXCLUDED.updated_by,
                    correlation_id = EXCLUDED.correlation_id,
                    updated_at     = EXCLUDED.updated_at,
                    version        = tenant_module_controls.version + 1
             RETURNING enabled, reason, updated_at, updated_by, version",
        )
        .bind(org.0)
        .bind(module.as_str())
        .bind(enabled)
        .bind(reason)
        .bind(updated_by)
        .bind(correlation_id)
        .bind(now)
        .fetch_one(db.pool())
        .await
        .map_err(|e| {
            tracing::error!(
                error = %e,
                organization = %org,
                module = module.as_str(),
                "module control write failed; refusing to report an override that is not durable"
            );
            classify_write_error(e)
        })?;

        let entry = ModuleControlOverride {
            enabled: row.try_get("enabled").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control enabled value: {error}"))
            })?,
            reason: row.try_get("reason").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control reason value: {error}"))
            })?,
            updated_at: row.try_get("updated_at").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control timestamp: {error}"))
            })?,
            updated_by: row.try_get("updated_by").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control actor value: {error}"))
            })?,
            version: row.try_get("version").map_err(|error| {
                ControlStoreError::Backend(format!("invalid module control version: {error}"))
            })?,
        };
        cache_put(key, entry.clone());
        Ok(entry)
    }

    /// Clear the override entirely — the module returns to its
    /// entitlement-governed default. Returns whether a row was removed.
    pub async fn clear_override(
        &self,
        org: OrganizationId,
        module: BotModule,
    ) -> Result<bool, ControlStoreError> {
        let key = (org, module);
        let Some(db) = &self.db else {
            return Ok(cache_remove(&key));
        };

        let result = sqlx::query(
            "DELETE FROM tenant_module_controls
              WHERE organization_id = $1 AND module = $2",
        )
        .bind(org.0)
        .bind(module.as_str())
        .execute(db.pool())
        .await
        .map_err(|e| {
            tracing::error!(
                error = %e,
                organization = %org,
                module = module.as_str(),
                "module control clear failed; the write outcome may be uncertain"
            );
            classify_write_error(e)
        })?;

        cache_remove(&key);
        Ok(result.rows_affected() > 0)
    }

    /// Claim `(org, module, token)` for ONE intended control action (A111).
    ///
    /// The claim is taken BEFORE the control write so two simultaneous
    /// retries cannot both perform it. A crash between claim and record
    /// leaves an in-flight row, which later retries see as [`IdempotencyClaim::InFlight`]
    /// — the honest answer, because the outcome genuinely is unknown.
    ///
    /// `fingerprint` digests the action (kind + reason). Reusing a token with
    /// a different fingerprint is [`IdempotencyClaim::Conflict`].
    pub async fn claim_control_token(
        &self,
        org: OrganizationId,
        module: BotModule,
        token: &str,
        fingerprint: &str,
    ) -> Result<IdempotencyClaim, ControlStoreError> {
        let Some(db) = &self.db else {
            let key = (org, module, token.to_string());
            let mut map = token_cache().lock().map_err(|_| {
                ControlStoreError::Backend("module control token cache poisoned".to_string())
            })?;
            return Ok(match map.get(&key) {
                None => {
                    map.insert(key, (fingerprint.to_string(), None));
                    IdempotencyClaim::Fresh
                }
                Some((existing, outcome)) if existing != fingerprint => IdempotencyClaim::Conflict,
                Some((_, Some(outcome))) => IdempotencyClaim::Replay(outcome.clone()),
                Some((_, None)) => IdempotencyClaim::InFlight,
            });
        };

        let claimed = sqlx::query(
            "INSERT INTO tenant_module_control_idempotency
                 (organization_id, module, token, request_fingerprint)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (organization_id, module, token) DO NOTHING
             RETURNING token",
        )
        .bind(org.0)
        .bind(module.as_str())
        .bind(token)
        .bind(fingerprint)
        .fetch_optional(db.pool())
        .await
        .map_err(classify_write_error)?;
        if claimed.is_some() {
            return Ok(IdempotencyClaim::Fresh);
        }

        let row = sqlx::query(
            "SELECT request_fingerprint, outcome
               FROM tenant_module_control_idempotency
              WHERE organization_id = $1 AND module = $2 AND token = $3",
        )
        .bind(org.0)
        .bind(module.as_str())
        .bind(token)
        .fetch_optional(db.pool())
        .await
        .map_err(|e| ControlStoreError::Backend(e.to_string()))?;
        let Some(row) = row else {
            // The claim vanished between the two statements (an operator
            // pruned it). Treat it as in flight rather than inventing an
            // outcome; the caller retries.
            return Ok(IdempotencyClaim::InFlight);
        };
        let existing: String = row
            .try_get("request_fingerprint")
            .map_err(|e| ControlStoreError::Backend(e.to_string()))?;
        if existing != fingerprint {
            return Ok(IdempotencyClaim::Conflict);
        }
        let outcome: Option<serde_json::Value> = row
            .try_get("outcome")
            .map_err(|e| ControlStoreError::Backend(e.to_string()))?;
        Ok(match outcome {
            Some(outcome) => IdempotencyClaim::Replay(outcome),
            None => IdempotencyClaim::InFlight,
        })
    }

    /// Record the outcome the claimed action produced, so a retry replays it
    /// instead of writing again.
    pub async fn record_control_token(
        &self,
        org: OrganizationId,
        module: BotModule,
        token: &str,
        outcome: &serde_json::Value,
    ) -> Result<(), ControlStoreError> {
        let Some(db) = &self.db else {
            let key = (org, module, token.to_string());
            let mut map = token_cache().lock().map_err(|_| {
                ControlStoreError::Backend("module control token cache poisoned".to_string())
            })?;
            if let Some(entry) = map.get_mut(&key) {
                entry.1 = Some(outcome.clone());
            }
            return Ok(());
        };
        sqlx::query(
            "UPDATE tenant_module_control_idempotency
                SET outcome = $4, completed_at = now()
              WHERE organization_id = $1 AND module = $2 AND token = $3",
        )
        .bind(org.0)
        .bind(module.as_str())
        .bind(token)
        .bind(outcome)
        .execute(db.pool())
        .await
        .map_err(classify_write_error)?;
        Ok(())
    }

    /// Release a claim whose action FAILED, so the caller's retry can try
    /// again instead of being told "in flight" forever.
    ///
    /// Best effort and deliberately narrow: only an IN-FLIGHT row is removed,
    /// never a recorded outcome. If this delete itself fails the row stays
    /// in flight and the API keeps answering 409 — which is still honest.
    pub async fn release_control_token(
        &self,
        org: OrganizationId,
        module: BotModule,
        token: &str,
    ) -> Result<(), ControlStoreError> {
        let Some(db) = &self.db else {
            let key = (org, module, token.to_string());
            let mut map = token_cache().lock().map_err(|_| {
                ControlStoreError::Backend("module control token cache poisoned".to_string())
            })?;
            if matches!(map.get(&key), Some((_, None))) {
                map.remove(&key);
            }
            return Ok(());
        };
        sqlx::query(
            "DELETE FROM tenant_module_control_idempotency
              WHERE organization_id = $1 AND module = $2 AND token = $3
                AND outcome IS NULL",
        )
        .bind(org.0)
        .bind(module.as_str())
        .bind(token)
        .execute(db.pool())
        .await
        .map_err(classify_write_error)?;
        Ok(())
    }

    /// The provenance tag written into `tenant_module_controls.reason` when a
    /// row was created by the TENANT KILL SWITCH rather than by an operator
    /// pausing one module.
    pub const KILL_SWITCH_REASON_TAG: &'static str = "[tenant-kill-switch] ";

    /// Does this override row belong to the tenant kill switch (as opposed to
    /// an individual module pause)?
    pub fn is_kill_switch_row(entry: &ModuleControlOverride) -> bool {
        entry.reason.starts_with(Self::KILL_SWITCH_REASON_TAG)
    }

    /// Atomically set or clear the tenant emergency stop across every
    /// trading module. A kill switch is a tenant control, not a process-wide
    /// flag: the database transaction makes all module overrides visible
    /// together on every replica.
    ///
    /// **Releasing the kill switch removes only what the kill switch wrote.**
    /// It used to `DELETE … WHERE module = ANY(trading modules)` — the entire
    /// tenant's trading controls — so a tenant that had paused ONE module for
    /// a real reason, then hit the emergency stop, then released it, came back
    /// with every module enabled: the individual pause was silently erased
    /// (and re-enabling one module during a stop could clear its killed row).
    /// Rows the kill switch created are tagged with [`Self::KILL_SWITCH_REASON_TAG`]
    /// and are the only ones removed on release; an operator's own pause keeps
    /// its reason text and survives.
    pub async fn set_trading_kill_switch(
        &self,
        org: OrganizationId,
        active: bool,
        reason: &str,
        updated_by: &str,
        correlation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ControlStoreError> {
        let Some(db) = &self.db else {
            for module in BotModule::TRADING {
                let key = (org, module);
                if active {
                    // An existing INDIVIDUAL pause is already `disabled` and
                    // keeps its own reason/actor: engaging the kill switch must
                    // not rewrite provenance it did not create (that is what
                    // made the pause disappear on release). Anything else
                    // (no row, an explicit enable, or an earlier kill row) is
                    // written as a kill-switch row.
                    let keep = cache_get(&key)
                        .is_some_and(|e| !e.enabled && !Self::is_kill_switch_row(&e));
                    if !keep {
                        cache_put(
                            key,
                            ModuleControlOverride {
                                enabled: false,
                                reason: format!("{}{reason}", Self::KILL_SWITCH_REASON_TAG),
                                updated_at: now,
                                updated_by: updated_by.to_string(),
                                version: 0,
                            },
                        );
                    }
                } else if cache_get(&key).is_some_and(|e| Self::is_kill_switch_row(&e)) {
                    // Only a row the kill switch wrote is released.
                    cache_remove(&key);
                }
            }
            return Ok(());
        };

        let mut transaction = db.pool().begin().await.map_err(|error| {
            ControlStoreError::Backend(format!("kill switch transaction could not start: {error}"))
        })?;
        if active {
            for module in BotModule::TRADING {
                sqlx::query(
                    "INSERT INTO tenant_module_controls
                         (organization_id, module, enabled, reason, version,
                          updated_by, correlation_id, created_at, updated_at)
                     VALUES ($1, $2, false, $3, 1, $4, $5, $6, $6)
                     ON CONFLICT (organization_id, module) DO UPDATE
                        SET enabled = false,
                            reason = EXCLUDED.reason,
                            updated_by = EXCLUDED.updated_by,
                            correlation_id = EXCLUDED.correlation_id,
                            updated_at = EXCLUDED.updated_at,
                            version = tenant_module_controls.version + 1
                      -- An existing INDIVIDUAL pause (disabled, any other
                      -- reason) is left exactly as it is: the kill switch does
                      -- not take ownership of a row it did not create, so the
                      -- release below cannot delete it.
                      WHERE NOT (tenant_module_controls.enabled = false
                                 AND NOT starts_with(tenant_module_controls.reason, $7))",
                )
                .bind(org.0)
                .bind(module.as_str())
                .bind(format!("{}{reason}", Self::KILL_SWITCH_REASON_TAG))
                .bind(updated_by)
                .bind(correlation_id)
                .bind(now)
                .bind(Self::KILL_SWITCH_REASON_TAG)
                .execute(&mut *transaction)
                .await
                .map_err(|error| {
                    ControlStoreError::Backend(format!(
                        "kill switch disable could not be persisted: {error}"
                    ))
                })?;
            }
        } else {
            // Only the rows the kill switch itself wrote: an operator's own
            // pause (any other reason text) survives the release.
            sqlx::query(
                "DELETE FROM tenant_module_controls
                  WHERE organization_id = $1 AND module = ANY($2)
                    AND starts_with(reason, $3)",
            )
            .bind(org.0)
            .bind(
                BotModule::TRADING
                    .iter()
                    .map(|module| module.as_str().to_string())
                    .collect::<Vec<_>>(),
            )
            .bind(Self::KILL_SWITCH_REASON_TAG)
            .execute(&mut *transaction)
            .await
            .map_err(|error| {
                ControlStoreError::Backend(format!(
                    "kill switch resume could not be persisted: {error}"
                ))
            })?;
        }
        // A commit-phase failure is genuinely uncertain: the transaction may
        // have committed before the connection dropped (GAP 124). Never
        // assert "not applied" here.
        transaction.commit().await.map_err(|error| {
            ControlStoreError::OutcomeUncertain(format!(
                "kill switch transaction could not commit: {error}"
            ))
        })?;
        for module in BotModule::TRADING {
            if active {
                cache_put(
                    (org, module),
                    ModuleControlOverride {
                        enabled: false,
                        reason: format!("{}{reason}", Self::KILL_SWITCH_REASON_TAG),
                        updated_at: now,
                        updated_by: updated_by.to_string(),
                        version: 0,
                    },
                );
            } else {
                // Drop the cache entry only for a kill-switch row; the durable
                // read decides for an operator's own pause. Forgetting a stale
                // entry is always safe (it is a read-through cache).
                if cache_get(&(org, module)).is_some_and(|e| !Self::is_kill_switch_row(&e)) {
                    continue;
                }
                cache_remove(&(org, module));
            }
        }
        Ok(())
    }

    /// The effective module state from the tenant's perspective: a
    /// disable override wins; everything else is the entitlement default
    /// (which the authorization chain has already granted).
    pub async fn effective_state(
        &self,
        org: OrganizationId,
        module: BotModule,
    ) -> Result<(&'static str, Option<ModuleControlOverride>), ControlStoreError> {
        match self.override_for(org, module).await? {
            Some(o) if !o.enabled => Ok(("disabled", Some(o))),
            Some(o) => Ok(("enabled", Some(o))),
            None => Ok(("enabled", None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cache is process-global, so two tests that each `reset_cache()`
    /// would stomp on each other when the harness runs them concurrently. Every
    /// test in this module holds this ASYNC lock for its whole body (an async
    /// lock, so holding it across `await` is correct rather than a deadlock).
    fn serial() -> &'static tokio::sync::Mutex<()> {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        &LOCK
    }

    fn store() -> ModuleControlStore {
        reset_cache();
        ModuleControlStore::new(None)
    }

    /// Memory mode keeps the pre-0036 semantics exactly, and reports
    /// honestly that it is not durable.
    #[tokio::test]
    async fn memory_mode_round_trips_and_admits_it_is_not_durable() {
        let _serial = serial().lock().await;
        let s = store();
        let org = OrganizationId::new();
        assert!(!s.is_durable());

        assert_eq!(
            s.effective_state(org, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "enabled"
        );
        s.apply_override(
            org,
            BotModule::Sniper,
            false,
            "paused",
            "user:a",
            "corr-1",
            Utc::now(),
        )
        .await
        .expect("memory write");
        let (state, entry) = s
            .effective_state(org, BotModule::Sniper)
            .await
            .expect("read");
        assert_eq!(state, "disabled");
        assert_eq!(entry.expect("entry").reason, "paused");

        assert!(s
            .clear_override(org, BotModule::Sniper)
            .await
            .expect("clear"));
        assert_eq!(
            s.effective_state(org, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "enabled"
        );
    }

    /// One tenant's pause must never be visible to another tenant, and
    /// must not leak across modules.
    #[tokio::test]
    async fn overrides_are_tenant_and_module_scoped() {
        let _serial = serial().lock().await;
        let s = store();
        let a = OrganizationId::new();
        let b = OrganizationId::new();

        s.apply_override(
            a,
            BotModule::Sniper,
            false,
            "paused",
            "user:a",
            "",
            Utc::now(),
        )
        .await
        .expect("write");

        assert!(s
            .override_for(b, BotModule::Sniper)
            .await
            .expect("read")
            .is_none());
        assert_eq!(
            s.effective_state(b, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "enabled"
        );
        assert_eq!(
            s.effective_state(a, BotModule::Copy).await.expect("read").0,
            "enabled"
        );
        assert_eq!(
            s.effective_state(a, BotModule::Sniper)
                .await
                .expect("read")
                .0,
            "disabled"
        );
    }

    /// Releasing the tenant kill switch must not erase an individual pause.
    ///
    /// The release used to delete EVERY trading override of the tenant, so an
    /// operator who paused one module for a real reason, then hit the emergency
    /// stop, then released it, found every module enabled again. The kill
    /// switch now tags the rows it writes and removes only those.
    #[tokio::test]
    async fn releasing_the_kill_switch_keeps_an_individual_pause() {
        let _serial = serial().lock().await;
        let s = store();
        let org = OrganizationId::new();
        let now = Utc::now();

        // 1. An operator pauses ONE module for a real reason.
        s.apply_override(
            org,
            BotModule::Sniper,
            false,
            "manual: bad signals",
            "alice",
            "c1",
            now,
        )
        .await
        .expect("individual pause lands");
        // 2. The tenant hits the emergency stop.
        s.set_trading_kill_switch(org, true, "operator emergency", "bob", "c2", now)
            .await
            .expect("kill switch engages");
        for module in BotModule::TRADING {
            let (state, entry) = s.effective_state(org, module).await.expect("read");
            assert_eq!(state, "disabled", "{} is killed", module.as_str());
            let entry = entry.expect("entry");
            if module == BotModule::Sniper {
                assert!(
                    !ModuleControlStore::is_kill_switch_row(&entry),
                    "the operator's own pause keeps its provenance through the stop"
                );
                assert_eq!(entry.reason, "manual: bad signals");
            } else {
                assert!(
                    ModuleControlStore::is_kill_switch_row(&entry),
                    "{} was disabled BY the kill switch",
                    module.as_str()
                );
            }
        }
        // 3. … and releases it.
        s.set_trading_kill_switch(org, false, "operator resume", "bob", "c3", now)
            .await
            .expect("kill switch releases");

        // The individual pause SURVIVES, with its own reason and actor.
        let (state, entry) = s
            .effective_state(org, BotModule::Sniper)
            .await
            .expect("read");
        assert_eq!(
            state, "disabled",
            "a pre-existing individual pause must survive the kill-switch release"
        );
        let entry = entry.expect("the pause row is still there");
        assert!(!ModuleControlStore::is_kill_switch_row(&entry));
        assert_eq!(entry.reason, "manual: bad signals");
        assert_eq!(entry.updated_by, "alice");

        // The modules the kill switch alone had disabled are enabled again.
        for module in [BotModule::Copy, BotModule::Polymarket] {
            let (state, entry) = s.effective_state(org, module).await.expect("read");
            assert_eq!(state, "enabled", "{} is released", module.as_str());
            assert!(entry.is_none(), "the kill-switch row is gone");
        }
    }

    /// Two tenants are independent, and a release for one never touches the
    /// other's rows.
    #[tokio::test]
    async fn the_kill_switch_release_is_tenant_scoped() {
        let _serial = serial().lock().await;
        let s = store();
        let a = OrganizationId::new();
        let b = OrganizationId::new();
        let now = Utc::now();
        s.apply_override(b, BotModule::Sniper, false, "b pause", "bob", "c", now)
            .await
            .expect("B pause");
        s.set_trading_kill_switch(a, true, "A emergency", "amy", "c", now)
            .await
            .expect("A kills");
        s.set_trading_kill_switch(a, false, "A resume", "amy", "c", now)
            .await
            .expect("A resumes");
        let (state, _) = s.effective_state(b, BotModule::Sniper).await.expect("read");
        assert_eq!(
            state, "disabled",
            "B's own pause is untouched by A's release"
        );
        let (state, _) = s.effective_state(a, BotModule::Sniper).await.expect("read");
        assert_eq!(state, "enabled", "A released its own switch");
    }

    /// GAP 124: a write error is classified by certainty. A definitive
    /// rejection or a failure to acquire a connection is `Backend` (the
    /// statement did not apply); a transport failure is `OutcomeUncertain`
    /// (the write may have committed before the connection dropped).
    #[test]
    fn write_errors_are_classified_by_certainty() {
        assert!(matches!(
            classify_write_error(sqlx::Error::PoolTimedOut),
            ControlStoreError::Backend(_)
        ));
        assert!(matches!(
            classify_write_error(sqlx::Error::PoolClosed),
            ControlStoreError::Backend(_)
        ));
        let io = sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset mid-commit",
        ));
        assert!(matches!(
            classify_write_error(io),
            ControlStoreError::OutcomeUncertain(_)
        ));
    }

    #[test]
    fn uncertain_outcome_display_never_claims_not_applied() {
        let e = ControlStoreError::OutcomeUncertain("commit dropped".into());
        let s = e.to_string();
        assert!(s.contains("uncertain"));
        assert!(!s.to_ascii_lowercase().contains("not applied"));
    }
}

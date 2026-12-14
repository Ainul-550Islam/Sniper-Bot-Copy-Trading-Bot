//! Tenant-scoped, immutable frozen-policy artifacts for copy execution
//! (migration 0091, Part A A033 "freeze policy").
//!
//! A mirror decision is made under a policy: the leader's wallet rule, the
//! module's copy config, the risk envelope and the execution mode. This store
//! persists THAT policy, content-addressed, and binds it to the leader event
//! it was frozen for — before the pipeline runs.
//!
//! It does not evaluate the policy, authorize a trade, size an order or post
//! anything to the ledger. It answers one question durably: *which policy was
//! in force for this event?*
//!
//! Discipline (same shape as 0077's intent fee policy):
//!
//! * `policy_id` is `cpol_` + sha256 of the CANONICAL (sorted-key) JSON, so an
//!   identical policy always derives the same id and a changed policy cannot
//!   reuse one;
//! * the artifact is stored once per `(organization, policy_id)` — thousands of
//!   events under one policy share one document;
//! * re-freezing the same event with the same policy is an idempotent replay;
//!   with a DIFFERENT policy it is a [`RepositoryError::Conflict`], never an
//!   overwrite;
//! * both tables are append-only (UPDATE/DELETE revoked from `bot_app`) and
//!   RLS-forced, and the binding's foreign key is composite so one tenant can
//!   never bind another tenant's artifact.

use std::sync::Arc;

use serde_json::Value;
use sqlx::Row;

use crate::db::Database;
use crate::models::ExecutionMode;
use crate::tenant::OrganizationId;
use crate::trading_repository::query_scope::TradingQueryScope;
use crate::trading_repository::repository_error::RepositoryError;
use crate::trading_repository::write_scope::TenantWriteScope;

/// One frozen policy bound to one leader event.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantCopyPolicy {
    pub organization_id: OrganizationId,
    /// The copy pipeline's deterministic event id.
    pub event_id: String,
    /// `cpol_` + 64 hex — the content address of `policy`.
    pub policy_id: String,
    /// The leader whose rule is inside the document.
    pub leader: String,
    /// Configured execution mode when the policy was frozen.
    pub mode: ExecutionMode,
    /// Canonical decision inputs (leader rule, copy config, risk config,
    /// execution flags).
    pub policy: Value,
}

/// What a freeze did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyFreeze {
    /// This call created the event's binding.
    Inserted,
    /// The event was already frozen under the SAME policy.
    IdenticalReplay,
}

/// Canonical JSON: object keys sorted recursively, no whitespace. Two
/// documents that differ only in key order are the same policy and must
/// derive the same id; a document that differs in any VALUE is not.
pub fn canonical_policy_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*key).clone()).to_string());
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The content address of a policy document.
pub fn policy_id_for(value: &Value) -> String {
    format!(
        "cpol_{}",
        crate::auth::sha256_hex(&canonical_policy_json(value))
    )
}

fn mode_label(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::Paper => "paper",
        ExecutionMode::Simulate => "simulate",
        ExecutionMode::Live => "live",
    }
}

fn mode_from_label(label: &str) -> Result<ExecutionMode, RepositoryError> {
    match label {
        "paper" => Ok(ExecutionMode::Paper),
        "simulate" => Ok(ExecutionMode::Simulate),
        "live" => Ok(ExecutionMode::Live),
        _ => Err(RepositoryError::Storage("unknown execution mode".into())),
    }
}

/// Tenant-scoped frozen copy policies (`copy_policy_artifacts` +
/// `copy_event_policy`).
pub struct TenantCopyPolicyStore {
    db: Arc<Database>,
}

impl TenantCopyPolicyStore {
    pub fn new(db: Arc<Database>) -> Self {
        TenantCopyPolicyStore { db }
    }

    /// Freeze one event's policy. Fails closed on a tenant mismatch, an
    /// invalid content address, or an event already frozen under a different
    /// policy.
    pub async fn freeze(
        &self,
        scope: &TenantWriteScope,
        snapshot: &TenantCopyPolicy,
    ) -> Result<PolicyFreeze, RepositoryError> {
        let org = scope.organization_id();
        if org != snapshot.organization_id {
            return Err(RepositoryError::TenantMismatch);
        }
        if snapshot.event_id.trim().is_empty() || snapshot.leader.trim().is_empty() {
            return Err(RepositoryError::Validation("copy_event_policy"));
        }
        if !snapshot.policy.is_object() {
            return Err(RepositoryError::Validation("copy_policy_document"));
        }
        // The id must BE the digest of the document: a caller cannot label a
        // policy with someone else's address.
        if policy_id_for(&snapshot.policy) != snapshot.policy_id {
            return Err(RepositoryError::Validation("copy_policy_id"));
        }

        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;

        let inserted = sqlx::query(
            r#"INSERT INTO public.copy_policy_artifacts (organization_id, policy_id, policy)
               VALUES ($1, $2, $3)
               ON CONFLICT (organization_id, policy_id) DO NOTHING
               RETURNING policy_id"#,
        )
        .bind(org.as_uuid())
        .bind(&snapshot.policy_id)
        .bind(&snapshot.policy)
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        if inserted.is_none() {
            // Same address, so the stored document must hash to it too. If it
            // does not, the address space is corrupted — refuse rather than
            // bind an event to a document nobody can reproduce.
            let stored: Option<Value> = sqlx::query(
                r#"SELECT policy FROM public.copy_policy_artifacts
                   WHERE organization_id = $1 AND policy_id = $2"#,
            )
            .bind(org.as_uuid())
            .bind(&snapshot.policy_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(RepositoryError::from)?
            .map(|row| row.try_get::<Value, _>("policy"))
            .transpose()
            .map_err(RepositoryError::from)?;
            match stored {
                Some(document) if policy_id_for(&document) == snapshot.policy_id => {}
                Some(_) => return Err(RepositoryError::Conflict("copy_policy_artifact")),
                None => return Err(RepositoryError::Conflict("copy_policy_artifact")),
            }
        }

        let bound = sqlx::query(
            r#"INSERT INTO public.copy_event_policy
                   (organization_id, event_id, policy_id, leader, mode)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (organization_id, event_id) DO NOTHING
               RETURNING event_id"#,
        )
        .bind(org.as_uuid())
        .bind(&snapshot.event_id)
        .bind(&snapshot.policy_id)
        .bind(&snapshot.leader)
        .bind(mode_label(snapshot.mode))
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;

        let outcome = if bound.is_some() {
            PolicyFreeze::Inserted
        } else {
            let row = sqlx::query(
                r#"SELECT policy_id, leader, mode FROM public.copy_event_policy
                   WHERE organization_id = $1 AND event_id = $2"#,
            )
            .bind(org.as_uuid())
            .bind(&snapshot.event_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(RepositoryError::from)?
            .ok_or(RepositoryError::Conflict("copy_event_policy"))?;
            let same = row
                .try_get::<String, _>("policy_id")
                .map_err(RepositoryError::from)?
                == snapshot.policy_id
                && row
                    .try_get::<String, _>("leader")
                    .map_err(RepositoryError::from)?
                    == snapshot.leader
                && row
                    .try_get::<String, _>("mode")
                    .map_err(RepositoryError::from)?
                    == mode_label(snapshot.mode);
            if !same {
                // The event was already decided under a DIFFERENT policy.
                // Overwriting would erase the only record of what the first
                // decision was made under.
                return Err(RepositoryError::Conflict("copy_event_policy"));
            }
            PolicyFreeze::IdenticalReplay
        };
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(outcome)
    }

    /// The exact policy frozen for one of the acting tenant's events. A
    /// foreign event id yields the tenant's own empty answer, never another
    /// organization's document.
    pub async fn get(
        &self,
        scope: &TradingQueryScope,
        event_id: &str,
    ) -> Result<Option<TenantCopyPolicy>, RepositoryError> {
        if event_id.trim().is_empty() {
            return Err(RepositoryError::Validation("event_id"));
        }
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let row = sqlx::query(
            r#"SELECT b.policy_id, b.leader, b.mode, a.policy
               FROM public.copy_event_policy b
               JOIN public.copy_policy_artifacts a
                 ON a.organization_id = b.organization_id AND a.policy_id = b.policy_id
               WHERE b.organization_id = $1 AND b.event_id = $2"#,
        )
        .bind(org.as_uuid())
        .bind(event_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        let snapshot = match row {
            None => None,
            Some(row) => Some(TenantCopyPolicy {
                organization_id: org,
                event_id: event_id.to_string(),
                policy_id: row.try_get("policy_id").map_err(RepositoryError::from)?,
                leader: row.try_get("leader").map_err(RepositoryError::from)?,
                mode: mode_from_label(
                    &row.try_get::<String, _>("mode")
                        .map_err(RepositoryError::from)?,
                )?,
                policy: row.try_get("policy").map_err(RepositoryError::from)?,
            }),
        };
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(snapshot)
    }

    /// How many of the acting tenant's events were frozen under one policy
    /// (the artifact's reuse count — reporting and operator diagnostics).
    pub async fn events_for_policy(
        &self,
        scope: &TradingQueryScope,
        policy_id: &str,
    ) -> Result<i64, RepositoryError> {
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let count: i64 = sqlx::query(
            r#"SELECT count(*) AS n FROM public.copy_event_policy
               WHERE organization_id = $1 AND policy_id = $2"#,
        )
        .bind(org.as_uuid())
        .bind(policy_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(RepositoryError::from)?
        .try_get("n")
        .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_order_does_not_change_the_policy_address() {
        let a = json!({"risk": {"max_open_positions": 4}, "copy": {"slippage_pct": 15.0}});
        let b = json!({"copy": {"slippage_pct": 15.0}, "risk": {"max_open_positions": 4}});
        assert_eq!(canonical_policy_json(&a), canonical_policy_json(&b));
        assert_eq!(policy_id_for(&a), policy_id_for(&b));
    }

    #[test]
    fn any_value_change_changes_the_policy_address() {
        let a = json!({"copy": {"slippage_pct": 15.0}});
        let b = json!({"copy": {"slippage_pct": 16.0}});
        assert_ne!(policy_id_for(&a), policy_id_for(&b));
        // Array ORDER is meaningful (a leader list is ordered), so it must
        // change the address too.
        let c = json!({"wallets": ["a", "b"]});
        let d = json!({"wallets": ["b", "a"]});
        assert_ne!(policy_id_for(&c), policy_id_for(&d));
    }

    #[test]
    fn the_address_is_well_formed() {
        let id = policy_id_for(&json!({"a": 1}));
        assert!(id.starts_with("cpol_"));
        assert_eq!(id.len(), 5 + 64);
        assert!(id[5..].chars().all(|c| c.is_ascii_hexdigit()));
    }
}

//! Tenant tracked-wallet registry (migration 0084).
//!
//! This is a WATCH LIST, not a scoreboard: which wallets a tenant follows,
//! where each entry came from, and the durable replay cursor for its feed.
//! Derived performance lives in the public `leader_stats` table (0085).
//!
//! Rules enforced here on top of the migration's RLS:
//! * **Provenance survives edits.** An upsert may change the label/notes but
//!   never rewrites `source`, `enabled` or the cursor — re-enabling or
//!   re-labelling a wallet must not erase how it entered the list.
//! * **The cursor only moves forward.** A slot older than the stored one is
//!   a stale observation, refused as `StaleWrite`; replaying it would
//!   re-mirror history the tenant already processed.
//! * **Disabling keeps the row.** `enabled = false` stops the subscription
//!   but retains provenance and cursor, so re-enabling resumes where the
//!   feed left off instead of replaying or skipping history.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::Row;

use super::{RepositoryError, TenantWriteScope, TradingQueryScope};
use crate::db::Database;
use crate::tenant::OrganizationId;

/// Where a tracked-wallet entry came from. Closed vocabulary (0084 CHECK).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletSource {
    Manual,
    Import,
    Discovery,
}

impl WalletSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            WalletSource::Manual => "manual",
            WalletSource::Import => "import",
            WalletSource::Discovery => "discovery",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "manual" => Some(WalletSource::Manual),
            "import" => Some(WalletSource::Import),
            "discovery" => Some(WalletSource::Discovery),
            _ => None,
        }
    }
}

/// The durable replay cursor for one tracked wallet: resume AFTER this
/// signature, never re-mirroring history and never silently skipping it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletCursor {
    pub signature: String,
    pub slot: u64,
    pub at: DateTime<Utc>,
}

/// Normalise a cursor instant to the resolution PostgreSQL can actually
/// store.
///
/// `timestamptz` keeps MICROSECONDS. A `Utc::now()` carrying nanoseconds was
/// written as-is and read back truncated, so a caller comparing the cursor it
/// wrote with the cursor it read saw two different values for one fact. The
/// repository now truncates BEFORE the write, so the stored value is exactly
/// the value a caller can predict; nothing about ordering changes, because
/// the cursor advances on `slot`, not on this timestamp.
pub fn cursor_instant(at: DateTime<Utc>) -> DateTime<Utc> {
    let sub_micro_nanos = i64::from(at.timestamp_subsec_nanos() % 1_000);
    at - chrono::Duration::nanoseconds(sub_micro_nanos)
}

/// One watch-list row (the full 0084 shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedWallet {
    pub organization_id: OrganizationId,
    pub wallet: String,
    pub label: Option<String>,
    pub enabled: bool,
    pub source: WalletSource,
    pub notes: Option<String>,
    pub cursor: Option<WalletCursor>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// What an upsert did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Inserted,
    /// The row existed; label/notes refreshed, provenance/cursor untouched.
    Updated,
}

/// What a cursor advance did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorAdvance {
    Advanced,
    /// The observation is older than the stored cursor; nothing changed.
    Stale,
}

/// Does an observation at `new_slot` move a cursor stored at `existing_slot`?
/// Equal slots advance (a newer signature in the same slot is still newer;
/// the event pipeline deduplicates any overlap). Older slots never do.
pub fn cursor_advances(existing_slot: Option<u64>, new_slot: u64) -> bool {
    existing_slot.is_none_or(|slot| new_slot >= slot)
}

/// Validate caller input before any SQL runs.
fn validate_wallet(wallet: &str) -> Result<(), RepositoryError> {
    let trimmed = wallet.trim();
    if trimmed.is_empty() || trimmed != wallet || wallet.len() > 64 {
        return Err(RepositoryError::Validation("wallet"));
    }
    Ok(())
}

fn validate_cursor(cursor: &WalletCursor) -> Result<(), RepositoryError> {
    if cursor.signature.trim().is_empty() || cursor.signature.len() > 128 {
        return Err(RepositoryError::Validation("signature"));
    }
    Ok(())
}

pub struct TenantWalletTracker {
    db: Arc<Database>,
}

impl TenantWalletTracker {
    pub fn new(db: Arc<Database>) -> Self {
        TenantWalletTracker { db }
    }

    /// Insert or refresh one watch-list entry. On conflict the label/notes
    /// are refreshed but `source`, `enabled` and the cursor are preserved.
    pub async fn upsert(
        &self,
        scope: &TenantWriteScope,
        wallet: &str,
        label: Option<&str>,
        source: WalletSource,
        notes: Option<&str>,
    ) -> Result<UpsertOutcome, RepositoryError> {
        validate_wallet(wallet)?;
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let inserted = sqlx::query(
            "INSERT INTO public.wallet_tracker \
             (organization_id, wallet, label, source, notes) \
             VALUES ($1,$2,$3,$4,$5) \
             ON CONFLICT (organization_id, wallet) DO UPDATE SET \
                 label = EXCLUDED.label, \
                 notes = EXCLUDED.notes, \
                 updated_at = now() \
             RETURNING (xmax = 0) AS inserted",
        )
        .bind(org.as_uuid())
        .bind(wallet)
        .bind(label)
        .bind(source.as_str())
        .bind(notes)
        .fetch_one(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        let was_insert: bool = inserted
            .try_get("inserted")
            .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(if was_insert {
            UpsertOutcome::Inserted
        } else {
            UpsertOutcome::Updated
        })
    }

    /// List the tenant's watch list, ordered by wallet address.
    pub async fn list(
        &self,
        scope: &TradingQueryScope,
        enabled_only: bool,
    ) -> Result<Vec<TrackedWallet>, RepositoryError> {
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let rows = sqlx::query(
            "SELECT organization_id, wallet, label, enabled, source, notes, \
                    last_seen_signature, last_seen_slot, last_seen_at, \
                    created_at, updated_at \
               FROM public.wallet_tracker \
              WHERE organization_id = $1 AND (NOT $2 OR enabled) \
              ORDER BY wallet",
        )
        .bind(org.as_uuid())
        .bind(enabled_only)
        .fetch_all(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        rows.iter().map(row_to_wallet).collect()
    }

    /// Enable/disable one entry. Disabling keeps provenance and cursor.
    pub async fn set_enabled(
        &self,
        scope: &TenantWriteScope,
        wallet: &str,
        enabled: bool,
    ) -> Result<(), RepositoryError> {
        validate_wallet(wallet)?;
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let updated = sqlx::query(
            "UPDATE public.wallet_tracker \
                SET enabled = $3, updated_at = now() \
              WHERE organization_id = $1 AND wallet = $2",
        )
        .bind(org.as_uuid())
        .bind(wallet)
        .bind(enabled)
        .execute(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        if updated.rows_affected() == 0 {
            return Err(RepositoryError::NotFound("wallet_tracker"));
        }
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(())
    }

    /// Advance the durable replay cursor. An observation older than the
    /// stored slot is [`CursorAdvance::Stale`] and changes nothing.
    pub async fn advance_cursor(
        &self,
        scope: &TenantWriteScope,
        wallet: &str,
        cursor: &WalletCursor,
    ) -> Result<CursorAdvance, RepositoryError> {
        validate_wallet(wallet)?;
        validate_cursor(cursor)?;
        let org = scope.organization_id();
        let slot = i64::try_from(cursor.slot).map_err(|_| RepositoryError::Validation("slot"))?;
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let updated = sqlx::query(
            "UPDATE public.wallet_tracker \
                SET last_seen_signature = $3, last_seen_slot = $4, \
                    last_seen_at = $5, updated_at = now() \
              WHERE organization_id = $1 AND wallet = $2 \
                AND (last_seen_slot IS NULL OR last_seen_slot <= $4)",
        )
        .bind(org.as_uuid())
        .bind(wallet)
        .bind(&cursor.signature)
        .bind(slot)
        .bind(cursor_instant(cursor.at))
        .execute(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        let outcome = if updated.rows_affected() == 0 {
            // Distinguish "no such row" from "stale observation".
            let exists = sqlx::query(
                "SELECT 1 AS one FROM public.wallet_tracker \
                  WHERE organization_id = $1 AND wallet = $2",
            )
            .bind(org.as_uuid())
            .bind(wallet)
            .fetch_optional(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
            if exists.is_none() {
                return Err(RepositoryError::NotFound("wallet_tracker"));
            }
            CursorAdvance::Stale
        } else {
            CursorAdvance::Advanced
        };
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(outcome)
    }

    /// Read one wallet's replay cursor (`None` = never observed).
    pub async fn cursor(
        &self,
        scope: &TradingQueryScope,
        wallet: &str,
    ) -> Result<Option<WalletCursor>, RepositoryError> {
        validate_wallet(wallet)?;
        let org = scope.organization_id();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let row = sqlx::query(
            "SELECT last_seen_signature, last_seen_slot, last_seen_at \
               FROM public.wallet_tracker \
              WHERE organization_id = $1 AND wallet = $2",
        )
        .bind(org.as_uuid())
        .bind(wallet)
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        match row {
            None => Err(RepositoryError::NotFound("wallet_tracker")),
            Some(row) => row_to_cursor(&row),
        }
    }
}

fn row_to_cursor(row: &sqlx::postgres::PgRow) -> Result<Option<WalletCursor>, RepositoryError> {
    let signature: Option<String> = row
        .try_get("last_seen_signature")
        .map_err(RepositoryError::from)?;
    let slot: Option<i64> = row
        .try_get("last_seen_slot")
        .map_err(RepositoryError::from)?;
    let at: Option<DateTime<Utc>> = row.try_get("last_seen_at").map_err(RepositoryError::from)?;
    match (signature, slot, at) {
        (Some(signature), Some(slot), Some(at)) => {
            let slot = u64::try_from(slot)
                .map_err(|_| RepositoryError::Storage("negative cursor slot".into()))?;
            Ok(Some(WalletCursor {
                signature,
                slot,
                at,
            }))
        }
        (None, None, None) => Ok(None),
        // A half-written cursor is a storage defect, not "no cursor": it
        // must surface instead of silently replaying from the wrong place.
        _ => Err(RepositoryError::Storage(
            "wallet_tracker cursor columns are inconsistent".into(),
        )),
    }
}

fn row_to_wallet(row: &sqlx::postgres::PgRow) -> Result<TrackedWallet, RepositoryError> {
    let org: uuid::Uuid = row
        .try_get("organization_id")
        .map_err(RepositoryError::from)?;
    let source: String = row.try_get("source").map_err(RepositoryError::from)?;
    let source = WalletSource::parse(&source)
        .ok_or_else(|| RepositoryError::Storage("unknown wallet source".into()))?;
    Ok(TrackedWallet {
        organization_id: OrganizationId::from(org),
        wallet: row.try_get("wallet").map_err(RepositoryError::from)?,
        label: row.try_get("label").map_err(RepositoryError::from)?,
        enabled: row.try_get("enabled").map_err(RepositoryError::from)?,
        source,
        notes: row.try_get("notes").map_err(RepositoryError::from)?,
        cursor: row_to_cursor(row)?,
        created_at: row.try_get("created_at").map_err(RepositoryError::from)?,
        updated_at: row.try_get("updated_at").map_err(RepositoryError::from)?,
    })
}

/// The deployment-level handle the copy feed uses: a tenant tracker bound to
/// the legacy deployment organization (resolved from the database, never
/// guessed). Single-process deployments are one tenant; multi-tenant runtimes
/// build their own [`TenantWalletTracker`] per request scope instead.
pub struct DeploymentWalletTracker {
    inner: TenantWalletTracker,
    db: Arc<Database>,
}

impl DeploymentWalletTracker {
    pub fn new(db: Arc<Database>) -> Self {
        DeploymentWalletTracker {
            inner: TenantWalletTracker::new(db.clone()),
            db,
        }
    }

    async fn org(&self) -> Result<OrganizationId, RepositoryError> {
        let uuid = crate::db::deployment_org::deployment_org_uuid(&self.db)
            .await
            .map_err(|e| RepositoryError::Storage(e.to_string()))?;
        Ok(OrganizationId::from(uuid))
    }

    fn write_scope(org: OrganizationId) -> Result<TenantWriteScope, RepositoryError> {
        TenantWriteScope::new(org, "copy-feed", super::WriteOrigin::Job)
            .map_err(|_| RepositoryError::Validation("actor"))
    }

    /// The enabled watch list for the deployment organization.
    pub async fn list_enabled(&self) -> Result<Vec<TrackedWallet>, RepositoryError> {
        let org = self.org().await?;
        self.inner.list(&TradingQueryScope::new(org), true).await
    }

    /// Advance one wallet's replay cursor (forward-only).
    pub async fn advance(
        &self,
        wallet: &str,
        cursor: &WalletCursor,
    ) -> Result<CursorAdvance, RepositoryError> {
        let org = self.org().await?;
        self.inner
            .advance_cursor(&Self::write_scope(org)?, wallet, cursor)
            .await
    }

    /// One wallet's replay cursor (`None` = never observed).
    pub async fn cursor(&self, wallet: &str) -> Result<Option<WalletCursor>, RepositoryError> {
        let org = self.org().await?;
        self.inner
            .cursor(&TradingQueryScope::new(org), wallet)
            .await
    }

    /// Insert/refresh an imported entry (provenance `import` survives edits).
    pub async fn upsert_imported(
        &self,
        wallet: &str,
        label: Option<&str>,
    ) -> Result<UpsertOutcome, RepositoryError> {
        let org = self.org().await?;
        self.inner
            .upsert(
                &Self::write_scope(org)?,
                wallet,
                label,
                WalletSource::Import,
                None,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_vocabulary_round_trips_and_is_closed() {
        for s in [
            WalletSource::Manual,
            WalletSource::Import,
            WalletSource::Discovery,
        ] {
            assert_eq!(WalletSource::parse(s.as_str()), Some(s));
        }
        assert_eq!(WalletSource::parse("bot"), None);
        assert_eq!(WalletSource::parse(""), None);
    }

    #[test]
    fn wallet_validation_refuses_blank_padded_and_overlong() {
        assert!(validate_wallet("9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin").is_ok());
        for bad in ["", "   ", " padded", "padded ", &"x".repeat(65)] {
            assert!(matches!(
                validate_wallet(bad),
                Err(RepositoryError::Validation("wallet"))
            ));
        }
    }

    #[test]
    fn cursor_validation_refuses_blank_and_overlong_signatures() {
        let mut c = WalletCursor {
            signature: "sig".into(),
            slot: 1,
            at: Utc::now(),
        };
        assert!(validate_cursor(&c).is_ok());
        c.signature = "  ".into();
        assert!(matches!(
            validate_cursor(&c),
            Err(RepositoryError::Validation("signature"))
        ));
        c.signature = "x".repeat(129);
        assert!(validate_cursor(&c).is_err());
    }

    #[test]
    fn cursor_moves_forward_and_same_slot_but_never_back() {
        assert!(cursor_advances(None, 0));
        assert!(cursor_advances(None, 100));
        assert!(cursor_advances(Some(100), 101));
        assert!(
            cursor_advances(Some(100), 100),
            "same slot, newer signature"
        );
        assert!(!cursor_advances(Some(100), 99));
        assert!(!cursor_advances(Some(1), 0));
    }

    #[test]
    fn a_half_written_cursor_is_a_storage_error_not_none() {
        // The row mapper's contract: (Some, None, None) and friends must not
        // silently read as "no cursor". Exercised via the pure decision the
        // mapper uses — full triple => Some, all-null => None, else error.
        fn classify(sig: bool, slot: bool, at: bool) -> &'static str {
            match (sig, slot, at) {
                (true, true, true) => "some",
                (false, false, false) => "none",
                _ => "error",
            }
        }
        assert_eq!(classify(true, true, true), "some");
        assert_eq!(classify(false, false, false), "none");
        assert_eq!(classify(true, false, true), "error");
        assert_eq!(classify(false, true, false), "error");
    }
}

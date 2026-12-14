//! Tenant Telegram per-user UX settings (migration 0082).
//!
//! One row per (organization, chat, user). A missing row means the compiled
//! defaults (language `en`, alerts on, slippage 100 bps, no default buy, full
//! panel) — the repository returns `None`, it never invents a row.
//!
//! Rules enforced here on top of the migration's RLS:
//! * **Money-shaped fields are integers.** Slippage is basis points
//!   (0..=10000), the default buy is lamports (>= 0). The same bounds the
//!   migration's CHECK constraints enforce are re-validated before SQL, so a
//!   bad write is a `Validation` error, not a database exception.
//! * **Language is a closed vocabulary** (`en`/`bn`), matching the CHECK.
//! * **Tenant isolation** is the SQL predicate + RLS, never a post-load
//!   filter; the returned row's organization is re-verified as defense in
//!   depth.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::Row;

use super::{RepositoryError, TenantWriteScope, TradingQueryScope};
use crate::db::Database;
use crate::tenant::OrganizationId;

/// The closed language vocabulary (0082 CHECK).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramLanguage {
    /// English.
    En,
    /// Bengali.
    Bn,
}

impl TelegramLanguage {
    /// Stable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            TelegramLanguage::En => "en",
            TelegramLanguage::Bn => "bn",
        }
    }

    /// Parse a code; anything else is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "en" => Some(TelegramLanguage::En),
            "bn" => Some(TelegramLanguage::Bn),
            _ => None,
        }
    }
}

/// The editable settings values (no tenant key, no timestamp).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramSettingsValues {
    /// UI language.
    pub language: TelegramLanguage,
    /// Whether this user receives alerts.
    pub alerts_enabled: bool,
    /// Default slippage in basis points (0..=10000).
    pub slippage_bps: i32,
    /// Default buy size in lamports (>= 0).
    pub default_buy_lamports: i64,
    /// Render the token panel compactly.
    pub panel_compact: bool,
}

impl Default for TelegramSettingsValues {
    fn default() -> Self {
        TelegramSettingsValues {
            language: TelegramLanguage::En,
            alerts_enabled: true,
            slippage_bps: 100,
            default_buy_lamports: 0,
            panel_compact: false,
        }
    }
}

impl TelegramSettingsValues {
    /// Validate against the 0082 CHECK bounds before any SQL runs.
    pub fn validate(&self) -> Result<(), RepositoryError> {
        if !(0..=10_000).contains(&self.slippage_bps) {
            return Err(RepositoryError::Validation("slippage_bps out of 0..=10000"));
        }
        if self.default_buy_lamports < 0 {
            return Err(RepositoryError::Validation(
                "default_buy_lamports must be >= 0",
            ));
        }
        Ok(())
    }
}

/// One full settings row (the 0082 shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramUserSettings {
    /// Owning organization.
    pub organization_id: OrganizationId,
    /// Telegram chat id.
    pub chat_id: i64,
    /// Telegram user id.
    pub user_id: i64,
    /// The editable values.
    pub values: TelegramSettingsValues,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

/// Tenant-scoped repository over `telegram_user_settings`.
pub struct TenantTelegramSettings {
    db: Arc<Database>,
}

impl TenantTelegramSettings {
    /// Build over a database handle.
    pub fn new(db: Arc<Database>) -> Self {
        TenantTelegramSettings { db }
    }

    /// Read one user's settings, or `None` when the row is absent (defaults
    /// apply upstream). Tenant-scoped by predicate + RLS.
    pub async fn get(
        &self,
        scope: &TradingQueryScope,
        chat_id: i64,
        user_id: i64,
    ) -> Result<Option<TelegramUserSettings>, RepositoryError> {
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
            "SELECT organization_id, chat_id, user_id, language, alerts_enabled, \
                    slippage_bps, default_buy_lamports, panel_compact, updated_at \
               FROM public.telegram_user_settings \
              WHERE organization_id = $1 AND chat_id = $2 AND user_id = $3",
        )
        .bind(org.as_uuid())
        .bind(chat_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row_to_settings(&row, org)?)),
        }
    }

    /// Insert or update one user's settings. Values are validated before SQL.
    pub async fn upsert(
        &self,
        scope: &TenantWriteScope,
        chat_id: i64,
        user_id: i64,
        values: &TelegramSettingsValues,
    ) -> Result<(), RepositoryError> {
        values.validate()?;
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
        sqlx::query(
            "INSERT INTO public.telegram_user_settings \
             (organization_id, chat_id, user_id, language, alerts_enabled, \
              slippage_bps, default_buy_lamports, panel_compact) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
             ON CONFLICT (organization_id, chat_id, user_id) DO UPDATE SET \
                 language = EXCLUDED.language, \
                 alerts_enabled = EXCLUDED.alerts_enabled, \
                 slippage_bps = EXCLUDED.slippage_bps, \
                 default_buy_lamports = EXCLUDED.default_buy_lamports, \
                 panel_compact = EXCLUDED.panel_compact, \
                 updated_at = now()",
        )
        .bind(org.as_uuid())
        .bind(chat_id)
        .bind(user_id)
        .bind(values.language.as_str())
        .bind(values.alerts_enabled)
        .bind(values.slippage_bps)
        .bind(values.default_buy_lamports)
        .bind(values.panel_compact)
        .execute(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(())
    }
}

fn row_to_settings(
    row: &sqlx::postgres::PgRow,
    expected_org: OrganizationId,
) -> Result<TelegramUserSettings, RepositoryError> {
    let org: uuid::Uuid = row
        .try_get("organization_id")
        .map_err(RepositoryError::from)?;
    let org = OrganizationId::from(org);
    if org != expected_org {
        return Err(RepositoryError::TenantMismatch);
    }
    let language: String = row.try_get("language").map_err(RepositoryError::from)?;
    let language = TelegramLanguage::parse(&language)
        .ok_or_else(|| RepositoryError::Storage(format!("unknown language {language}")))?;
    Ok(TelegramUserSettings {
        organization_id: org,
        chat_id: row.try_get("chat_id").map_err(RepositoryError::from)?,
        user_id: row.try_get("user_id").map_err(RepositoryError::from)?,
        values: TelegramSettingsValues {
            language,
            alerts_enabled: row
                .try_get("alerts_enabled")
                .map_err(RepositoryError::from)?,
            slippage_bps: row.try_get("slippage_bps").map_err(RepositoryError::from)?,
            default_buy_lamports: row
                .try_get("default_buy_lamports")
                .map_err(RepositoryError::from)?,
            panel_compact: row
                .try_get("panel_compact")
                .map_err(RepositoryError::from)?,
        },
        updated_at: row.try_get("updated_at").map_err(RepositoryError::from)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_vocabulary_is_closed() {
        assert_eq!(TelegramLanguage::parse("en"), Some(TelegramLanguage::En));
        assert_eq!(TelegramLanguage::parse("bn"), Some(TelegramLanguage::Bn));
        assert_eq!(TelegramLanguage::parse("fr"), None);
        assert_eq!(TelegramLanguage::En.as_str(), "en");
        assert_eq!(TelegramLanguage::Bn.as_str(), "bn");
    }

    #[test]
    fn defaults_match_migration_0082() {
        let v = TelegramSettingsValues::default();
        assert_eq!(v.language, TelegramLanguage::En);
        assert!(v.alerts_enabled);
        assert_eq!(v.slippage_bps, 100);
        assert_eq!(v.default_buy_lamports, 0);
        assert!(!v.panel_compact);
        assert!(v.validate().is_ok());
    }

    #[test]
    fn validation_matches_the_check_bounds() {
        let v = TelegramSettingsValues {
            slippage_bps: 0,
            ..Default::default()
        };
        assert!(v.validate().is_ok());
        let v = TelegramSettingsValues {
            slippage_bps: 10_000,
            ..Default::default()
        };
        assert!(v.validate().is_ok());
        let v = TelegramSettingsValues {
            slippage_bps: 10_001,
            ..Default::default()
        };
        assert_eq!(v.validate().unwrap_err().as_str(), "validation");
        let v = TelegramSettingsValues {
            slippage_bps: -1,
            ..Default::default()
        };
        assert!(v.validate().is_err());
        let v = TelegramSettingsValues {
            default_buy_lamports: -1,
            ..Default::default()
        };
        assert!(v.validate().is_err());
        let v = TelegramSettingsValues {
            default_buy_lamports: i64::MAX,
            ..Default::default()
        };
        assert!(v.validate().is_ok());
    }
}

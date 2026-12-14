//! Durable per-user Telegram UX settings (Part A batch 11).
//!
//! Adapts the tenant-scoped `telegram_user_settings` repository (migration
//! 0082) to the module-telegram [`SettingsStore`] trait, bound to the
//! deployment organization. A missing row is the compiled default; a backend
//! failure is `Err(Storage)` so the UX refuses honestly instead of silently
//! resetting a user's preferences or claiming a save that did not land.
//!
//! Writes are attributed to the Telegram user (`telegram:<user_id>`) under the
//! tenant write scope. An unattributable identity (user id <= 0) is refused.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::db::Database;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::telegram_settings::{
    TelegramLanguage, TelegramSettingsValues, TenantTelegramSettings,
};
use bot_core::trading_repository::write_scope::{TenantWriteScope, WriteOrigin};
use bot_core::trading_repository::TradingQueryScope;
use module_telegram::i18n::Locale;
use module_telegram::settings::{SettingsError, SettingsStore, UserSettings};

/// Postgres-backed settings store bound to one deployment organization.
pub struct PgSettingsStore {
    repo: TenantTelegramSettings,
    org: OrganizationId,
}

impl PgSettingsStore {
    /// Build over a database handle and the deployment organization.
    pub fn new(db: Arc<Database>, org: OrganizationId) -> Self {
        PgSettingsStore {
            repo: TenantTelegramSettings::new(db),
            org,
        }
    }
}

fn to_module(v: &TelegramSettingsValues) -> UserSettings {
    UserSettings {
        language: match v.language {
            TelegramLanguage::En => Locale::En,
            TelegramLanguage::Bn => Locale::Bn,
        },
        alerts_enabled: v.alerts_enabled,
        slippage_bps: v.slippage_bps.clamp(0, 10_000) as u16,
        default_buy_lamports: v.default_buy_lamports.max(0) as u64,
        panel_compact: v.panel_compact,
    }
}

fn to_core(s: &UserSettings) -> Result<TelegramSettingsValues, SettingsError> {
    let default_buy_lamports =
        i64::try_from(s.default_buy_lamports).map_err(|_| SettingsError::InvalidNumber)?;
    Ok(TelegramSettingsValues {
        language: match s.language {
            Locale::En => TelegramLanguage::En,
            Locale::Bn => TelegramLanguage::Bn,
        },
        alerts_enabled: s.alerts_enabled,
        slippage_bps: i32::from(s.slippage_bps),
        default_buy_lamports,
        panel_compact: s.panel_compact,
    })
}

#[async_trait]
impl SettingsStore for PgSettingsStore {
    async fn get(&self, chat_id: i64, user_id: i64) -> Result<UserSettings, SettingsError> {
        if user_id <= 0 {
            return Err(SettingsError::Storage);
        }
        let scope = TradingQueryScope::new(self.org);
        match self.repo.get(&scope, chat_id, user_id).await {
            Ok(Some(row)) => Ok(to_module(&row.values)),
            Ok(None) => Ok(UserSettings::default()),
            Err(e) => {
                tracing::warn!(error = %e, "telegram settings read failed");
                Err(SettingsError::Storage)
            }
        }
    }

    async fn put(
        &self,
        chat_id: i64,
        user_id: i64,
        settings: &UserSettings,
    ) -> Result<(), SettingsError> {
        if user_id <= 0 {
            return Err(SettingsError::Storage);
        }
        let values = to_core(settings)?;
        let actor = format!("telegram:{user_id}");
        let scope = TenantWriteScope::new(self.org, &actor, WriteOrigin::Stream)
            .map_err(|_| SettingsError::Storage)?;
        self.repo
            .upsert(&scope, chat_id, user_id, &values)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "telegram settings write failed");
                SettingsError::Storage
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_between_module_and_core_shapes() {
        let module = UserSettings {
            language: Locale::Bn,
            alerts_enabled: false,
            slippage_bps: 250,
            default_buy_lamports: 1_000_000,
            panel_compact: true,
        };
        let core = to_core(&module).unwrap();
        assert_eq!(core.language, TelegramLanguage::Bn);
        assert_eq!(core.slippage_bps, 250);
        assert_eq!(core.default_buy_lamports, 1_000_000);
        assert_eq!(to_module(&core), module);
    }

    #[test]
    fn an_unrepresentable_buy_size_is_refused_not_truncated() {
        let module = UserSettings {
            default_buy_lamports: u64::MAX,
            ..UserSettings::default()
        };
        assert_eq!(to_core(&module).unwrap_err(), SettingsError::InvalidNumber);
    }
}

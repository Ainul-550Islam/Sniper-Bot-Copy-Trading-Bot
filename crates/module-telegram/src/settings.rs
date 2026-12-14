//! Per-user Telegram UX settings (Part A batch 7) — the runtime shape of
//! migration 0082's `telegram_user_settings`.
//!
//! A missing row means the compiled defaults (language `en`, alerts on,
//! slippage 100 bps, no default buy, full panel). Money-shaped fields are
//! INTEGER: lamports and basis points, never floats. Every update is
//! validated against the same bounds the migration's CHECK constraints
//! enforce, so an in-memory update can never drift from what the database
//! would accept.
//!
//! The [`SettingsStore`] trait lets the bot run on an in-memory store today
//! and a tenant-scoped PostgreSQL store (core `trading_repository`) once the
//! server wires it — the UX code does not change.

use std::collections::HashMap;

use async_trait::async_trait;

use crate::i18n::Locale;

/// One user's UX preferences (the 0082 row shape, minus tenant keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSettings {
    /// UI language.
    pub language: Locale,
    /// Whether this user receives alerts.
    pub alerts_enabled: bool,
    /// Default slippage tolerance in basis points (0..=10000).
    pub slippage_bps: u16,
    /// Default buy size in lamports (0 = none).
    pub default_buy_lamports: u64,
    /// Render the token panel compactly.
    pub panel_compact: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        UserSettings {
            language: Locale::En,
            alerts_enabled: true,
            slippage_bps: 100,
            default_buy_lamports: 0,
            panel_compact: false,
        }
    }
}

/// Why a settings update was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    /// The language code is outside `en`/`bn`.
    InvalidLanguage,
    /// Slippage is outside 0..=10000 bps.
    SlippageOutOfRange,
    /// A numeric field did not parse as a non-negative integer.
    InvalidNumber,
    /// A toggle value was neither on nor off.
    InvalidToggle,
    /// The field name is not a known setting.
    UnknownField,
    /// A field was given without a value.
    MissingValue,
    /// The persistence backend could not read or write the settings. The UX
    /// must refuse the action rather than silently fall back to defaults or
    /// claim a save that did not land.
    Storage,
}

impl SettingsError {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            SettingsError::InvalidLanguage => "invalid_language",
            SettingsError::SlippageOutOfRange => "slippage_out_of_range",
            SettingsError::InvalidNumber => "invalid_number",
            SettingsError::InvalidToggle => "invalid_toggle",
            SettingsError::UnknownField => "unknown_field",
            SettingsError::MissingValue => "missing_value",
            SettingsError::Storage => "storage_unavailable",
        }
    }
}

/// One validated partial update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsUpdate {
    /// Set the UI language.
    Language(Locale),
    /// Turn alerts on/off.
    Alerts(bool),
    /// Set default slippage (bps).
    Slippage(u16),
    /// Set the default buy size (lamports).
    DefaultBuy(u64),
    /// Turn the compact panel on/off.
    Compact(bool),
}

impl UserSettings {
    /// Apply a validated update.
    pub fn apply(&mut self, update: SettingsUpdate) {
        match update {
            SettingsUpdate::Language(l) => self.language = l,
            SettingsUpdate::Alerts(b) => self.alerts_enabled = b,
            SettingsUpdate::Slippage(bps) => self.slippage_bps = bps,
            SettingsUpdate::DefaultBuy(lamports) => self.default_buy_lamports = lamports,
            SettingsUpdate::Compact(b) => self.panel_compact = b,
        }
    }
}

/// Parse an on/off toggle. Anything else is `None` (refused, never guessed).
pub fn parse_on_off(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(true),
        "off" | "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Parse `<field> <value>` into a validated [`SettingsUpdate`].
///
/// Accepted fields: `language|lang`, `alerts`, `slippage`, `buy`, `compact`.
/// The bounds match migration 0082 exactly.
pub fn parse_settings_update(args: &str) -> Result<SettingsUpdate, SettingsError> {
    let mut parts = args.split_whitespace();
    let field = parts.next().ok_or(SettingsError::MissingValue)?;
    let value = parts.next().ok_or(SettingsError::MissingValue)?;
    match field.to_ascii_lowercase().as_str() {
        "language" | "lang" => Locale::parse(value)
            .map(SettingsUpdate::Language)
            .ok_or(SettingsError::InvalidLanguage),
        "alerts" => parse_on_off(value)
            .map(SettingsUpdate::Alerts)
            .ok_or(SettingsError::InvalidToggle),
        "compact" => parse_on_off(value)
            .map(SettingsUpdate::Compact)
            .ok_or(SettingsError::InvalidToggle),
        "slippage" => {
            let bps: u64 = value.parse().map_err(|_| SettingsError::InvalidNumber)?;
            if bps > 10_000 {
                return Err(SettingsError::SlippageOutOfRange);
            }
            Ok(SettingsUpdate::Slippage(bps as u16))
        }
        "buy" => {
            let lamports: u64 = value.parse().map_err(|_| SettingsError::InvalidNumber)?;
            Ok(SettingsUpdate::DefaultBuy(lamports))
        }
        _ => Err(SettingsError::UnknownField),
    }
}

/// Persistence surface for per-user settings. The bot ships an in-memory
/// implementation; the server can attach a tenant-scoped PostgreSQL store.
#[async_trait]
pub trait SettingsStore: Send + Sync {
    /// Read one user's settings, or the compiled defaults when absent.
    /// A backend failure is `Err(Storage)` — never a silent default.
    async fn get(&self, chat_id: i64, user_id: i64) -> Result<UserSettings, SettingsError>;
    /// Persist one user's settings (already validated).
    async fn put(
        &self,
        chat_id: i64,
        user_id: i64,
        settings: &UserSettings,
    ) -> Result<(), SettingsError>;
}

/// In-memory settings store (single-process default). Bounded by the number
/// of distinct (chat, user) pairs that actually use the bot.
#[derive(Default)]
pub struct MemorySettingsStore {
    map: tokio::sync::Mutex<HashMap<(i64, i64), UserSettings>>,
}

impl MemorySettingsStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl SettingsStore for MemorySettingsStore {
    async fn get(&self, chat_id: i64, user_id: i64) -> Result<UserSettings, SettingsError> {
        Ok(self
            .map
            .lock()
            .await
            .get(&(chat_id, user_id))
            .cloned()
            .unwrap_or_default())
    }

    async fn put(
        &self,
        chat_id: i64,
        user_id: i64,
        settings: &UserSettings,
    ) -> Result<(), SettingsError> {
        // Re-validate the bounds the migration enforces, so a bad write can
        // never land even if a caller bypassed `parse_settings_update`.
        if settings.slippage_bps > 10_000 {
            return Err(SettingsError::SlippageOutOfRange);
        }
        self.map
            .lock()
            .await
            .insert((chat_id, user_id), settings.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_migration_0082() {
        let s = UserSettings::default();
        assert_eq!(s.language, Locale::En);
        assert!(s.alerts_enabled);
        assert_eq!(s.slippage_bps, 100);
        assert_eq!(s.default_buy_lamports, 0);
        assert!(!s.panel_compact);
    }

    #[test]
    fn every_field_parses_and_applies() {
        let mut s = UserSettings::default();
        s.apply(parse_settings_update("language bn").unwrap());
        assert_eq!(s.language, Locale::Bn);
        s.apply(parse_settings_update("alerts off").unwrap());
        assert!(!s.alerts_enabled);
        s.apply(parse_settings_update("slippage 250").unwrap());
        assert_eq!(s.slippage_bps, 250);
        s.apply(parse_settings_update("buy 1000000").unwrap());
        assert_eq!(s.default_buy_lamports, 1_000_000);
        s.apply(parse_settings_update("compact on").unwrap());
        assert!(s.panel_compact);
    }

    #[test]
    fn invalid_updates_are_refused_with_a_reason() {
        assert_eq!(
            parse_settings_update("language fr").unwrap_err(),
            SettingsError::InvalidLanguage
        );
        assert_eq!(
            parse_settings_update("slippage 10001").unwrap_err(),
            SettingsError::SlippageOutOfRange
        );
        assert_eq!(
            parse_settings_update("slippage -5").unwrap_err(),
            SettingsError::InvalidNumber
        );
        assert_eq!(
            parse_settings_update("buy abc").unwrap_err(),
            SettingsError::InvalidNumber
        );
        assert_eq!(
            parse_settings_update("alerts maybe").unwrap_err(),
            SettingsError::InvalidToggle
        );
        assert_eq!(
            parse_settings_update("color red").unwrap_err(),
            SettingsError::UnknownField
        );
        assert_eq!(
            parse_settings_update("alerts").unwrap_err(),
            SettingsError::MissingValue
        );
        assert_eq!(
            parse_settings_update("").unwrap_err(),
            SettingsError::MissingValue
        );
    }

    #[test]
    fn slippage_bounds_are_inclusive() {
        assert_eq!(
            parse_settings_update("slippage 0").unwrap(),
            SettingsUpdate::Slippage(0)
        );
        assert_eq!(
            parse_settings_update("slippage 10000").unwrap(),
            SettingsUpdate::Slippage(10000)
        );
    }

    #[test]
    fn on_off_vocabulary_is_closed() {
        assert_eq!(parse_on_off("ON"), Some(true));
        assert_eq!(parse_on_off("no"), Some(false));
        assert_eq!(parse_on_off("2"), None);
        assert_eq!(parse_on_off(""), None);
    }

    #[tokio::test]
    async fn memory_store_round_trips_and_defaults() {
        let store = MemorySettingsStore::new();
        assert_eq!(store.get(1, 2).await.unwrap(), UserSettings::default());
        let mut s = UserSettings::default();
        s.apply(parse_settings_update("language bn").unwrap());
        store.put(1, 2, &s).await.unwrap();
        assert_eq!(store.get(1, 2).await.unwrap().language, Locale::Bn);
        // A different user keeps the defaults.
        assert_eq!(store.get(1, 3).await.unwrap(), UserSettings::default());
    }

    #[tokio::test]
    async fn memory_store_revalidates_on_write() {
        let store = MemorySettingsStore::new();
        let bad = UserSettings {
            slippage_bps: 20_000,
            ..UserSettings::default()
        };
        assert_eq!(
            store.put(1, 2, &bad).await.unwrap_err(),
            SettingsError::SlippageOutOfRange
        );
    }
}

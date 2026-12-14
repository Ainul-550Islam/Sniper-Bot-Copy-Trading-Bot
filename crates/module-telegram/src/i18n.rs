//! Localization (Part A batch 7) — `en` + `bn` catalogs with identical keys.
//!
//! Both locale files are compiled in (`include_str!`), so a missing or
//! malformed file is a build/test failure, never a runtime surprise. The
//! fallback chain is explicit and never fabricates text:
//!
//! ```text
//! requested locale → en → the key itself
//! ```
//!
//! A key missing from `bn` falls back to English; a key missing from BOTH
//! returns the raw key (visible, greppable, never a panic and never an
//! invented translation). The key-parity test enforces that the two files
//! carry the same key set, so the fallback is a safety net, not the norm.

use std::collections::HashMap;

/// The closed language vocabulary (matches migration 0082's CHECK and
/// `telegram.default_language`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locale {
    /// English.
    En,
    /// Bengali.
    Bn,
}

impl Locale {
    /// Parse a language code. Anything outside the vocabulary is `None`
    /// (the caller refuses, never guesses).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Locale::En),
            "bn" => Some(Locale::Bn),
            _ => None,
        }
    }

    /// Stable lowercase code.
    pub fn code(&self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Bn => "bn",
        }
    }

    /// Every locale, for parity tests and menus.
    pub const ALL: [Locale; 2] = [Locale::En, Locale::Bn];
}

/// The compiled-in message catalogs.
pub struct I18n {
    en: HashMap<String, String>,
    bn: HashMap<String, String>,
}

impl I18n {
    /// Load both embedded catalogs. Panics only if a compiled-in file is not
    /// a JSON object of string→string — that is a programming error caught by
    /// the tests, not operator input.
    pub fn load() -> Self {
        let en = parse_catalog(include_str!("../locales/en.json"));
        let bn = parse_catalog(include_str!("../locales/bn.json"));
        I18n { en, bn }
    }

    /// Translate `key` for `locale`, falling back en → key. Never panics on
    /// a missing key and never invents text.
    pub fn t<'a>(&'a self, locale: Locale, key: &'a str) -> &'a str {
        let primary = match locale {
            Locale::En => &self.en,
            Locale::Bn => &self.bn,
        };
        if let Some(v) = primary.get(key) {
            return v;
        }
        if let Some(v) = self.en.get(key) {
            return v;
        }
        key
    }

    /// The key set of one catalog (parity tests).
    pub fn keys(&self, locale: Locale) -> Vec<&str> {
        let map = match locale {
            Locale::En => &self.en,
            Locale::Bn => &self.bn,
        };
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }
}

fn parse_catalog(raw: &str) -> HashMap<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).expect("locale file is valid JSON (compiled-in)");
    let obj = value
        .as_object()
        .expect("locale file is a JSON object (compiled-in)");
    obj.iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str()
                    .expect("locale values are strings (compiled-in)")
                    .to_string(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_parse_is_closed() {
        assert_eq!(Locale::parse("en"), Some(Locale::En));
        assert_eq!(Locale::parse("BN"), Some(Locale::Bn));
        assert_eq!(Locale::parse(" bn "), Some(Locale::Bn));
        assert_eq!(Locale::parse("fr"), None);
        assert_eq!(Locale::parse(""), None);
        assert_eq!(Locale::En.code(), "en");
        assert_eq!(Locale::Bn.code(), "bn");
    }

    #[test]
    fn the_two_catalogs_carry_identical_keys() {
        let i18n = I18n::load();
        assert_eq!(
            i18n.keys(Locale::En),
            i18n.keys(Locale::Bn),
            "en and bn must carry the same key set"
        );
        assert!(!i18n.keys(Locale::En).is_empty());
    }

    #[test]
    fn every_value_is_non_empty_in_both_locales() {
        let i18n = I18n::load();
        for locale in Locale::ALL {
            for key in i18n.keys(locale) {
                assert!(
                    !i18n.t(locale, key).trim().is_empty(),
                    "{locale:?}/{key} is empty"
                );
            }
        }
    }

    #[test]
    fn bengali_actually_differs_from_english_for_prose_keys() {
        let i18n = I18n::load();
        // A real translation, not a copy of English.
        assert_ne!(
            i18n.t(Locale::Bn, "menu.title"),
            i18n.t(Locale::En, "menu.title")
        );
        assert_ne!(
            i18n.t(Locale::Bn, "settings.saved"),
            i18n.t(Locale::En, "settings.saved")
        );
    }

    #[test]
    fn a_missing_key_falls_back_to_english_then_the_key() {
        let mut i18n = I18n::load();
        // Remove a bn key: it must fall back to the English value.
        i18n.bn.remove("menu.title");
        assert_eq!(i18n.t(Locale::Bn, "menu.title"), i18n.en["menu.title"]);
        // Remove it everywhere: the raw key comes back, never a panic.
        i18n.en.remove("menu.title");
        assert_eq!(i18n.t(Locale::Bn, "menu.title"), "menu.title");
        assert_eq!(i18n.t(Locale::En, "menu.title"), "menu.title");
        // A wholly unknown key returns itself.
        assert_eq!(i18n.t(Locale::En, "no.such.key"), "no.such.key");
    }
}

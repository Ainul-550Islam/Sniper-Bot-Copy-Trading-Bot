//! Inline-keyboard menus (Part A batch 7) — main menu and settings menu.
//!
//! Every button carries a signed, TTL-bound UX callback
//! (`crate::ux_callback`); labels are localized through `crate::i18n`. The
//! menus only NAVIGATE and edit UX settings — they never move money. Trade
//! actions stay on the consent-gated console (`/buy`, `/sell`, `/confirm`).

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::settings::UserSettings;
use crate::ux_callback::{UxAction, UxSigner};

/// Build the main-menu keyboard JSON (`reply_markup`).
pub fn main_menu(signer: &UxSigner, i18n: &I18n, locale: Locale, now: i64) -> String {
    main_menu_with_menus(signer, i18n, locale, now, false)
}

/// Build the main menu, optionally with the account-menu row (Part A batch
/// 19). The row is added ONLY when a menu context is attached, so a
/// deployment without the port never shows a button that cannot work.
pub fn main_menu_with_menus(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    now: i64,
    account_menus: bool,
) -> String {
    let mut rows = vec![vec![
        json!({ "text": i18n.t(locale, "menu.settings"), "callback_data": signer.encode(UxAction::SettingsMenu, now) }),
        json!({ "text": i18n.t(locale, "menu.help"), "callback_data": signer.encode(UxAction::Help, now) }),
    ]];
    if account_menus {
        rows.push(vec![
            json!({ "text": i18n.t(locale, "menu.wallets"), "callback_data": signer.encode(UxAction::WalletsMenu, now) }),
            json!({ "text": i18n.t(locale, "menu.positions"), "callback_data": signer.encode(UxAction::PositionsMenu, now) }),
        ]);
        rows.push(vec![
            json!({ "text": i18n.t(locale, "menu.orders"), "callback_data": signer.encode(UxAction::OrdersMenu, now) }),
            json!({ "text": i18n.t(locale, "menu.copy"), "callback_data": signer.encode(UxAction::CopyMenu, now) }),
        ]);
        rows.push(vec![
            json!({ "text": i18n.t(locale, "menu.snipe"), "callback_data": signer.encode(UxAction::SnipeMenu, now) }),
            json!({ "text": i18n.t(locale, "menu.referral"), "callback_data": signer.encode(UxAction::ReferralMenu, now) }),
        ]);
    }
    json!({ "inline_keyboard": rows }).to_string()
}

/// Build the settings-menu keyboard JSON. Toggle labels reflect the current
/// settings so the operator sees the state before tapping.
pub fn settings_menu(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    settings: &UserSettings,
    now: i64,
) -> String {
    let on_off = |b: bool| {
        if b {
            i18n.t(locale, "common.on")
        } else {
            i18n.t(locale, "common.off")
        }
    };
    let alerts_label = format!(
        "{}: {}",
        i18n.t(locale, "settings.alerts"),
        on_off(settings.alerts_enabled)
    );
    let compact_label = format!(
        "{}: {}",
        i18n.t(locale, "settings.compact"),
        on_off(settings.panel_compact)
    );
    json!({
        "inline_keyboard": [
            [
                { "text": i18n.t(locale, "lang.en"), "callback_data": signer.encode(UxAction::LangEn, now) },
                { "text": i18n.t(locale, "lang.bn"), "callback_data": signer.encode(UxAction::LangBn, now) }
            ],
            [
                { "text": alerts_label, "callback_data": signer.encode(UxAction::ToggleAlerts, now) }
            ],
            [
                { "text": compact_label, "callback_data": signer.encode(UxAction::ToggleCompact, now) }
            ],
            [
                { "text": i18n.t(locale, "menu.back"), "callback_data": signer.encode(UxAction::MainMenu, now) }
            ]
        ]
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> UxSigner {
        UxSigner::from_bytes([7u8; 32])
    }

    fn buttons(kb: &str) -> Vec<(String, String)> {
        let v: serde_json::Value = serde_json::from_str(kb).unwrap();
        let mut out = Vec::new();
        for row in v["inline_keyboard"].as_array().unwrap() {
            for b in row.as_array().unwrap() {
                out.push((
                    b["text"].as_str().unwrap().to_string(),
                    b["callback_data"].as_str().unwrap().to_string(),
                ));
            }
        }
        out
    }

    #[test]
    fn main_menu_buttons_verify_and_localize() {
        let i18n = I18n::load();
        let s = signer();
        let now = 1_700_000_000;
        let kb = main_menu(&s, &i18n, Locale::Bn, now);
        let bs = buttons(&kb);
        assert_eq!(bs.len(), 2);
        assert_eq!(bs[0].0, i18n.t(Locale::Bn, "menu.settings"));
        assert!(bs.iter().all(|(_, data)| s.verify(data, now, 300).is_ok()));
        assert!(bs.iter().all(|(_, data)| data.len() <= 64));
    }

    #[test]
    fn the_account_menu_row_appears_only_when_menus_are_wired() {
        let i18n = I18n::load();
        let s = signer();
        let now = 1_700_000_000;
        let plain = buttons(&main_menu_with_menus(&s, &i18n, Locale::En, now, false));
        assert_eq!(plain.len(), 2, "no account buttons without a context");
        let full = buttons(&main_menu_with_menus(&s, &i18n, Locale::En, now, true));
        assert_eq!(full.len(), 8, "settings, help + six account menus");
        let labels: Vec<&str> = full.iter().map(|(l, _)| l.as_str()).collect();
        for key in [
            "menu.wallets",
            "menu.positions",
            "menu.orders",
            "menu.copy",
            "menu.snipe",
            "menu.referral",
        ] {
            assert!(
                labels.contains(&i18n.t(Locale::En, key)),
                "{key} missing: {labels:?}"
            );
        }
        assert!(full.iter().all(|(_, d)| s.verify(d, now, 300).is_ok()));
        assert!(full.iter().all(|(_, d)| d.len() <= 64));
        // The legacy two-button menu is unchanged.
        assert_eq!(buttons(&main_menu(&s, &i18n, Locale::En, now)).len(), 2);
    }

    #[test]
    fn settings_menu_reflects_state_and_every_button_verifies() {
        let i18n = I18n::load();
        let s = signer();
        let now = 1_700_000_000;
        let settings = UserSettings {
            alerts_enabled: false,
            panel_compact: true,
            ..UserSettings::default()
        };
        let kb = settings_menu(&s, &i18n, Locale::En, &settings, now);
        let bs = buttons(&kb);
        // 2 language + alerts + compact + back = 5 buttons.
        assert_eq!(bs.len(), 5);
        assert!(bs.iter().any(|(text, _)| text.contains("Alerts: off")));
        assert!(bs
            .iter()
            .any(|(text, _)| text.contains("Compact panel: on")));
        for (_, data) in &bs {
            assert!(s.verify(data, now, 300).is_ok());
            assert!(data.len() <= 64);
        }
    }

    #[test]
    fn settings_menu_actions_are_the_expected_set() {
        let i18n = I18n::load();
        let s = signer();
        let now = 1_700_000_000;
        let kb = settings_menu(&s, &i18n, Locale::En, &UserSettings::default(), now);
        let actions: Vec<UxAction> = buttons(&kb)
            .iter()
            .map(|(_, data)| s.verify(data, now, 300).unwrap().action)
            .collect();
        assert_eq!(
            actions,
            vec![
                UxAction::LangEn,
                UxAction::LangBn,
                UxAction::ToggleAlerts,
                UxAction::ToggleCompact,
                UxAction::MainMenu
            ]
        );
    }
}

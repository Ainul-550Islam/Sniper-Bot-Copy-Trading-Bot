//! Auto-snipe menu (Part A, entry A084) — on/off, filters and spend caps.
//!
//! Auto-sniping spends money without a per-trade tap, so this surface is
//! deliberately conservative:
//!
//! * **enabling is staged and confirmed** — the ON button never enables
//!   directly; it stages [`SnipeAction::Enable`] and shows the caps that will
//!   apply, and only the confirm tap calls the port. Disabling is also staged
//!   for consistency, but its prompt states that it only stops trading;
//! * **caps are shown next to the ON prompt** — the operator sees the exact
//!   integer-lamports ceilings before agreeing to autonomous spending;
//! * **filters are toggled by remembered index, never by free text** — a
//!   forged `f9` cannot name a filter that was never displayed;
//! * **no floats** — caps use the integer SOL label; liquidity requirements
//!   arrive pre-formatted, and an unset requirement renders as "unset", not 0.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::menu_state::PendingMenuAction;
use crate::panel::keyboards::sol_label;
use crate::port_views::{SnipeAction, SnipeSettings};
use crate::ux_callback::{UxAction, UxSigner};

/// Largest number of filters the menu will render.
pub const MAX_SELECTABLE: usize = 10;

/// The filter-toggle action for an index, or `None` past the vocabulary.
pub fn filter_action(index: usize) -> Option<UxAction> {
    match index {
        0 => Some(UxAction::SnipeFilter0),
        1 => Some(UxAction::SnipeFilter1),
        2 => Some(UxAction::SnipeFilter2),
        3 => Some(UxAction::SnipeFilter3),
        4 => Some(UxAction::SnipeFilter4),
        5 => Some(UxAction::SnipeFilter5),
        6 => Some(UxAction::SnipeFilter6),
        7 => Some(UxAction::SnipeFilter7),
        8 => Some(UxAction::SnipeFilter8),
        9 => Some(UxAction::SnipeFilter9),
        _ => None,
    }
}

/// The index a filter-toggle action refers to, or `None`.
pub fn filter_index(action: UxAction) -> Option<usize> {
    match action {
        UxAction::SnipeFilter0 => Some(0),
        UxAction::SnipeFilter1 => Some(1),
        UxAction::SnipeFilter2 => Some(2),
        UxAction::SnipeFilter3 => Some(3),
        UxAction::SnipeFilter4 => Some(4),
        UxAction::SnipeFilter5 => Some(5),
        UxAction::SnipeFilter6 => Some(6),
        UxAction::SnipeFilter7 => Some(7),
        UxAction::SnipeFilter8 => Some(8),
        UxAction::SnipeFilter9 => Some(9),
        _ => None,
    }
}

/// The filter set after toggling `label`. Toggling is exact-string based and
/// preserves the order of the untouched filters, so a tap never reorders the
/// backend's list or duplicates an entry.
pub fn toggle_filter(current: &[String], label: &str) -> Vec<String> {
    if current.iter().any(|f| f == label) {
        current
            .iter()
            .filter(|f| f.as_str() != label)
            .cloned()
            .collect()
    } else {
        let mut next = current.to_vec();
        next.push(label.to_string());
        next
    }
}

/// Render the auto-snipe menu.
pub fn render_snipe(i18n: &I18n, locale: Locale, s: &SnipeSettings) -> String {
    let mut lines = vec![i18n.t(locale, "snipe.title").to_string()];
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "snipe.state"),
        if s.enabled {
            i18n.t(locale, "snipe.on")
        } else {
            i18n.t(locale, "snipe.off")
        }
    ));
    lines.push(format!(
        "{}: {} SOL\n{}: {} SOL",
        i18n.t(locale, "snipe.max_order"),
        sol_label(s.max_order_lamports),
        i18n.t(locale, "snipe.daily_cap"),
        sol_label(s.daily_cap_lamports)
    ));
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "snipe.min_liquidity"),
        match &s.min_liquidity_display {
            Some(v) => v.clone(),
            None => i18n.t(locale, "snipe.unset").to_string(),
        }
    ));
    if s.filters.is_empty() {
        lines.push(i18n.t(locale, "snipe.no_filters").to_string());
    } else {
        lines.push(format!(
            "{} ({}):",
            i18n.t(locale, "snipe.filters"),
            s.filters.len()
        ));
        for (index, f) in s.filters.iter().take(MAX_SELECTABLE).enumerate() {
            lines.push(format!("{}. {}", index + 1, f));
        }
        if s.filters.len() > MAX_SELECTABLE {
            lines.push(format!(
                "{} ({})",
                i18n.t(locale, "snipe.truncated"),
                s.filters.len()
            ));
        }
        lines.push(i18n.t(locale, "snipe.filter_hint").to_string());
    }
    lines.push(i18n.t(locale, "snipe.caps_hint").to_string());
    lines.join("\n")
}

/// Build the auto-snipe keyboard: on/off, one button per filter, then back.
pub fn snipe_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    s: &SnipeSettings,
    now: i64,
) -> String {
    let toggle = if s.enabled {
        json!({ "text": i18n.t(locale, "snipe.turn_off"), "callback_data": signer.encode(UxAction::SnipeDisable, now) })
    } else {
        json!({ "text": i18n.t(locale, "snipe.turn_on"), "callback_data": signer.encode(UxAction::SnipeEnable, now) })
    };
    let mut rows: Vec<Vec<serde_json::Value>> = vec![vec![toggle]];
    let mut row: Vec<serde_json::Value> = Vec::new();
    for (index, f) in s.filters.iter().take(MAX_SELECTABLE).enumerate() {
        let Some(action) = filter_action(index) else {
            break;
        };
        row.push(json!({
            "text": format!("{} {}", index + 1, f),
            "callback_data": signer.encode(action, now),
        }));
        if row.len() == 2 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows.push(vec![json!({
        "text": i18n.t(locale, "menu.back"),
        "callback_data": signer.encode(UxAction::MainMenu, now),
    })]);
    json!({ "inline_keyboard": rows }).to_string()
}

/// The confirmation text for a staged snipe change. Enabling restates the
/// caps, because agreeing to autonomous spending must show its limits.
pub fn snipe_prompt(
    i18n: &I18n,
    locale: Locale,
    action: &SnipeAction,
    current: &SnipeSettings,
) -> String {
    let what = match action {
        SnipeAction::Enable => format!(
            "{}\n{}: {} SOL\n{}: {} SOL",
            i18n.t(locale, "snipe.act_enable"),
            i18n.t(locale, "snipe.max_order"),
            sol_label(current.max_order_lamports),
            i18n.t(locale, "snipe.daily_cap"),
            sol_label(current.daily_cap_lamports)
        ),
        SnipeAction::Disable => i18n.t(locale, "snipe.act_disable").to_string(),
        SnipeAction::SetCaps {
            max_order_lamports,
            daily_cap_lamports,
        } => format!(
            "{}: {} SOL / {} SOL",
            i18n.t(locale, "snipe.act_caps"),
            sol_label(*max_order_lamports),
            sol_label(*daily_cap_lamports)
        ),
        SnipeAction::SetFilters { filters } => format!(
            "{}: {}",
            i18n.t(locale, "snipe.act_filters"),
            if filters.is_empty() {
                i18n.t(locale, "snipe.no_filters").to_string()
            } else {
                filters.join(", ")
            }
        ),
    };
    format!(
        "{}\n\n{}\n{}",
        i18n.t(locale, "snipe.confirm_title"),
        what,
        i18n.t(locale, "menu.confirm_hint")
    )
}

/// Stage a snipe change.
pub fn intent(action: SnipeAction) -> PendingMenuAction {
    PendingMenuAction::Snipe(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SnipeSettings {
        SnipeSettings {
            enabled: false,
            max_order_lamports: 250_000_000,
            daily_cap_lamports: 1_000_000_000,
            min_liquidity_display: Some("25 SOL".into()),
            filters: vec!["min_liquidity".into(), "no_mint_authority".into()],
        }
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([41u8; 32])
    }

    #[test]
    fn the_off_state_is_explicit_and_caps_are_exact() {
        let text = render_snipe(&I18n::load(), Locale::En, &settings());
        assert!(text.contains("OFF"));
        assert!(text.contains("0.25 SOL"));
        assert!(text.contains("1 SOL"));
        assert!(text.contains("25 SOL"));
    }

    #[test]
    fn an_unset_liquidity_floor_is_unset_not_zero() {
        let s = SnipeSettings {
            min_liquidity_display: None,
            ..settings()
        };
        let text = render_snipe(&I18n::load(), Locale::En, &s);
        assert!(text.contains("unset"));
        assert!(!text.contains("0 SOL\n"));
    }

    #[test]
    fn no_filters_says_so() {
        let s = SnipeSettings {
            filters: vec![],
            ..settings()
        };
        let text = render_snipe(&I18n::load(), Locale::En, &s);
        assert!(text.contains("No filters"));
    }

    #[test]
    fn toggling_a_filter_adds_then_removes_without_reordering() {
        let current = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let added = toggle_filter(&current, "d");
        assert_eq!(added, vec!["a", "b", "c", "d"]);
        let removed = toggle_filter(&added, "b");
        assert_eq!(removed, vec!["a", "c", "d"]);
        assert_eq!(toggle_filter(&current, "a"), vec!["b", "c"]);
        // Toggling twice is the identity.
        assert_eq!(toggle_filter(&added, "d"), current);
    }

    #[test]
    fn toggling_never_duplicates_an_existing_label() {
        let current = vec!["a".to_string(), "a".to_string()];
        assert!(toggle_filter(&current, "a").is_empty());
    }

    #[test]
    fn filter_actions_round_trip_for_ten_rows_only() {
        for i in 0..10 {
            assert_eq!(filter_index(filter_action(i).unwrap()), Some(i));
        }
        assert_eq!(filter_action(10), None);
        assert_eq!(filter_index(UxAction::SnipeEnable), None);
    }

    #[test]
    fn the_enabled_state_flips_the_toggle_button() {
        let i18n = I18n::load();
        let s = signer();
        for enabled in [false, true] {
            let settings = SnipeSettings {
                enabled,
                ..settings()
            };
            let kb = snipe_keyboard(&s, &i18n, Locale::En, &settings, 1000);
            let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
            let first = v["inline_keyboard"][0][0]["callback_data"]
                .as_str()
                .unwrap();
            let action = s.verify(first, 1000, 120).unwrap().action;
            if enabled {
                assert_eq!(action, UxAction::SnipeDisable);
            } else {
                assert_eq!(action, UxAction::SnipeEnable);
            }
        }
    }

    #[test]
    fn enabling_restates_the_caps_in_the_prompt() {
        let text = snipe_prompt(&I18n::load(), Locale::En, &SnipeAction::Enable, &settings());
        assert!(text.contains("0.25 SOL"));
        assert!(text.contains("1 SOL"));
        assert!(text.contains("Nothing has changed"));
    }

    #[test]
    fn every_prompt_says_nothing_has_changed_yet() {
        let i18n = I18n::load();
        let s = settings();
        for a in [
            SnipeAction::Enable,
            SnipeAction::Disable,
            SnipeAction::SetCaps {
                max_order_lamports: 1,
                daily_cap_lamports: 2,
            },
            SnipeAction::SetFilters { filters: vec![] },
            SnipeAction::SetFilters {
                filters: vec!["no_mint_authority".into()],
            },
        ] {
            assert!(
                snipe_prompt(&i18n, Locale::En, &a, &s).contains("Nothing has changed"),
                "{a:?}"
            );
        }
    }

    #[test]
    fn a_long_filter_list_is_truncated_with_a_notice_and_ten_buttons() {
        let s = SnipeSettings {
            filters: (0..13).map(|i| format!("filter_{i}")).collect(),
            ..settings()
        };
        let i18n = I18n::load();
        let text = render_snipe(&i18n, Locale::En, &s);
        assert!(text.contains("13"));
        let sg = signer();
        let kb = snipe_keyboard(&sg, &i18n, Locale::En, &s, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let mut toggles = 0;
        for row in v["inline_keyboard"].as_array().unwrap() {
            for b in row.as_array().unwrap() {
                let data = b["callback_data"].as_str().unwrap();
                assert!(data.len() <= 64);
                let tap = sg.verify(data, 1000, 120).unwrap();
                if filter_index(tap.action).is_some() {
                    toggles += 1;
                }
            }
        }
        assert_eq!(toggles, 10);
    }

    #[test]
    fn the_menu_localizes_to_bengali() {
        let i18n = I18n::load();
        let text = render_snipe(&i18n, Locale::Bn, &settings());
        assert!(text.contains(i18n.t(Locale::Bn, "snipe.title")));
        assert!(text.contains(i18n.t(Locale::Bn, "snipe.off")));
    }
}

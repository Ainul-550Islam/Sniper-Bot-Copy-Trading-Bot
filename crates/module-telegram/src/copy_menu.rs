//! Copy-trading menu (Part A, entry A083) — follow / unfollow / pause plus
//! mirror sizing and spend caps.
//!
//! Safety properties, all structural:
//!
//! * **every mutation is staged, then confirmed** — a tap builds a
//!   [`CopyAction`] and stages it; only the confirm tap calls the port, and
//!   the staged action is *taken*, so a replay cannot apply it twice;
//! * **sizing is basis points, never a float** — the presets are exact
//!   integers (1000/2500/5000/10000 bps) and are rendered with the integer
//!   `percent_label`;
//! * **caps are integer lamports** — rendered with the same integer SOL label
//!   the panel uses. A cap of `0` is shown as `0`, not as "unlimited";
//! * **the menu never creates a follow from free text** — following a new
//!   leader needs an address the operator types in the console command, so
//!   the menu only offers to show that command. No address is guessed.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::menu_state::PendingMenuAction;
use crate::panel::keyboards::{percent_label, sol_label};
use crate::port_views::{CopyAction, CopySettings, FollowedLeader};
use crate::ux_callback::{UxAction, UxSigner};

/// Largest number of leaders the menu will render.
pub const MAX_SELECTABLE: usize = 10;

/// The mirror-sizing presets offered for a selected leader, in basis points.
pub const SIZE_PRESETS: [u16; 4] = [1_000, 2_500, 5_000, 10_000];

/// The sizing action for a preset tap, or `None`.
pub fn size_action(action: UxAction) -> Option<u16> {
    match action {
        UxAction::CopySize10 => Some(1_000),
        UxAction::CopySize25 => Some(2_500),
        UxAction::CopySize50 => Some(5_000),
        UxAction::CopySize100 => Some(10_000),
        _ => None,
    }
}

/// The preset action for a basis-point value, or `None` when it is not a
/// preset (the port still accepts other values from the console).
pub fn preset_action(bps: u16) -> Option<UxAction> {
    match bps {
        1_000 => Some(UxAction::CopySize10),
        2_500 => Some(UxAction::CopySize25),
        5_000 => Some(UxAction::CopySize50),
        10_000 => Some(UxAction::CopySize100),
        _ => None,
    }
}

/// The leader-select action for an index, or `None` past the vocabulary.
pub fn select_action(index: usize) -> Option<UxAction> {
    match index {
        0 => Some(UxAction::CopyLeader0),
        1 => Some(UxAction::CopyLeader1),
        2 => Some(UxAction::CopyLeader2),
        3 => Some(UxAction::CopyLeader3),
        4 => Some(UxAction::CopyLeader4),
        5 => Some(UxAction::CopyLeader5),
        6 => Some(UxAction::CopyLeader6),
        7 => Some(UxAction::CopyLeader7),
        8 => Some(UxAction::CopyLeader8),
        9 => Some(UxAction::CopyLeader9),
        _ => None,
    }
}

/// The index a leader-select action refers to, or `None`.
pub fn select_index(action: UxAction) -> Option<usize> {
    match action {
        UxAction::CopyLeader0 => Some(0),
        UxAction::CopyLeader1 => Some(1),
        UxAction::CopyLeader2 => Some(2),
        UxAction::CopyLeader3 => Some(3),
        UxAction::CopyLeader4 => Some(4),
        UxAction::CopyLeader5 => Some(5),
        UxAction::CopyLeader6 => Some(6),
        UxAction::CopyLeader7 => Some(7),
        UxAction::CopyLeader8 => Some(8),
        UxAction::CopyLeader9 => Some(9),
        _ => None,
    }
}

/// Shorten a public address for a button label.
pub fn short_address(address: &str) -> String {
    if address.len() <= 12 {
        return address.to_string();
    }
    format!("{}…{}", &address[..6], &address[address.len() - 4..])
}

fn render_leader(i18n: &I18n, locale: Locale, index: usize, l: &FollowedLeader) -> String {
    let name = match &l.label {
        Some(label) => format!("{label} ({})", short_address(&l.address)),
        None => short_address(&l.address),
    };
    format!(
        "{}. {}\n   {}: {}%",
        index + 1,
        name,
        i18n.t(locale, "copy.size"),
        percent_label(l.size_bps)
    )
}

/// Render the copy menu.
pub fn render_copy(i18n: &I18n, locale: Locale, s: &CopySettings) -> String {
    let mut lines = vec![i18n.t(locale, "copy.title").to_string()];
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "copy.state"),
        if s.paused {
            i18n.t(locale, "copy.paused")
        } else {
            i18n.t(locale, "copy.running")
        }
    ));
    lines.push(format!(
        "{}: {} SOL\n{}: {} SOL",
        i18n.t(locale, "copy.max_order"),
        sol_label(s.max_order_lamports),
        i18n.t(locale, "copy.daily_cap"),
        sol_label(s.daily_cap_lamports)
    ));
    if s.followed.is_empty() {
        lines.push(i18n.t(locale, "copy.none").to_string());
    } else {
        lines.push(format!(
            "{}: {}",
            i18n.t(locale, "copy.following"),
            s.followed.len()
        ));
        for (index, l) in s.followed.iter().take(MAX_SELECTABLE).enumerate() {
            lines.push(render_leader(i18n, locale, index, l));
        }
        if s.followed.len() > MAX_SELECTABLE {
            lines.push(format!(
                "{} ({})",
                i18n.t(locale, "copy.truncated"),
                s.followed.len()
            ));
        }
        lines.push(i18n.t(locale, "copy.tap_hint").to_string());
    }
    lines.push(i18n.t(locale, "copy.follow_hint").to_string());
    lines.push(i18n.t(locale, "copy.caps_hint").to_string());
    lines.join("\n")
}

/// Build the copy keyboard: pause/resume, one button per leader, then back.
pub fn copy_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    s: &CopySettings,
    now: i64,
) -> String {
    let toggle = if s.paused {
        json!({ "text": i18n.t(locale, "copy.resume"), "callback_data": signer.encode(UxAction::CopyResume, now) })
    } else {
        json!({ "text": i18n.t(locale, "copy.pause"), "callback_data": signer.encode(UxAction::CopyPause, now) })
    };
    let mut rows: Vec<Vec<serde_json::Value>> = vec![vec![toggle]];
    let mut row: Vec<serde_json::Value> = Vec::new();
    for (index, l) in s.followed.iter().take(MAX_SELECTABLE).enumerate() {
        let Some(action) = select_action(index) else {
            break;
        };
        row.push(json!({
            "text": format!("{} {}", index + 1, short_address(&l.address)),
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

/// Render the detail card for one selected leader.
pub fn render_leader_detail(i18n: &I18n, locale: Locale, l: &FollowedLeader) -> String {
    format!(
        "{}\n\n{}\n{}: {}%\n\n{}",
        i18n.t(locale, "copy.leader_title"),
        l.address,
        i18n.t(locale, "copy.size"),
        percent_label(l.size_bps),
        i18n.t(locale, "copy.leader_hint")
    )
}

/// Build the leader-detail keyboard: sizing presets, unfollow, back.
pub fn leader_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    current_bps: u16,
    now: i64,
) -> String {
    let mut presets: Vec<serde_json::Value> = Vec::new();
    for bps in SIZE_PRESETS {
        let Some(action) = preset_action(bps) else {
            continue;
        };
        let marker = if bps == current_bps { "• " } else { "" };
        presets.push(json!({
            "text": format!("{marker}{}%", percent_label(bps)),
            "callback_data": signer.encode(action, now),
        }));
    }
    json!({
        "inline_keyboard": [
            presets,
            [{ "text": i18n.t(locale, "copy.unfollow"), "callback_data": signer.encode(UxAction::CopyUnfollowAsk, now) }],
            [{ "text": i18n.t(locale, "menu.back"), "callback_data": signer.encode(UxAction::CopyMenu, now) }]
        ]
    })
    .to_string()
}

/// The confirmation text for a staged copy change. It describes the change in
/// operator terms and states that nothing has happened yet.
pub fn copy_prompt(i18n: &I18n, locale: Locale, action: &CopyAction) -> String {
    let what = match action {
        CopyAction::Follow { leader, size_bps } => format!(
            "{} {} @ {}%",
            i18n.t(locale, "copy.act_follow"),
            short_address(leader),
            percent_label(*size_bps)
        ),
        CopyAction::Unfollow { leader } => format!(
            "{} {}",
            i18n.t(locale, "copy.act_unfollow"),
            short_address(leader)
        ),
        CopyAction::Pause => i18n.t(locale, "copy.act_pause").to_string(),
        CopyAction::Resume => i18n.t(locale, "copy.act_resume").to_string(),
        CopyAction::SetCaps {
            max_order_lamports,
            daily_cap_lamports,
        } => format!(
            "{}: {} SOL / {} SOL",
            i18n.t(locale, "copy.act_caps"),
            sol_label(*max_order_lamports),
            sol_label(*daily_cap_lamports)
        ),
    };
    format!(
        "{}\n\n{}\n{}",
        i18n.t(locale, "copy.confirm_title"),
        what,
        i18n.t(locale, "menu.confirm_hint")
    )
}

/// Stage a copy change.
pub fn intent(action: CopyAction) -> PendingMenuAction {
    PendingMenuAction::Copy(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leader(n: u8, bps: u16) -> FollowedLeader {
        FollowedLeader {
            address: bs58::encode([n; 32]).into_string(),
            label: if n == 2 { Some("alpha".into()) } else { None },
            size_bps: bps,
        }
    }

    fn settings() -> CopySettings {
        CopySettings {
            paused: false,
            followed: vec![leader(2, 2_500), leader(3, 10_000)],
            max_order_lamports: 500_000_000,
            daily_cap_lamports: 2_000_000_000,
        }
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([31u8; 32])
    }

    #[test]
    fn no_leaders_says_so_and_still_shows_caps() {
        let s = CopySettings {
            followed: vec![],
            ..settings()
        };
        let text = render_copy(&I18n::load(), Locale::En, &s);
        assert!(text.contains("Not following"));
        assert!(text.contains("0.5 SOL"));
        assert!(text.contains("2 SOL"));
    }

    #[test]
    fn caps_are_exact_integer_sol_labels() {
        let s = CopySettings {
            max_order_lamports: 1_500_000_000,
            daily_cap_lamports: 12_345_678_901,
            ..settings()
        };
        let text = render_copy(&I18n::load(), Locale::En, &s);
        assert!(text.contains("1.5 SOL"));
        assert!(text.contains("12.345678901 SOL"));
    }

    #[test]
    fn a_zero_cap_is_zero_not_unlimited() {
        let s = CopySettings {
            max_order_lamports: 0,
            daily_cap_lamports: 0,
            ..settings()
        };
        let text = render_copy(&I18n::load(), Locale::En, &s);
        assert!(text.contains("0 SOL"));
        assert!(!text.to_lowercase().contains("unlimited"));
    }

    #[test]
    fn sizing_is_rendered_as_an_exact_percentage() {
        let text = render_copy(&I18n::load(), Locale::En, &settings());
        assert!(text.contains("25%"));
        assert!(text.contains("100%"));
        assert!(text.contains("alpha"));
    }

    #[test]
    fn the_paused_state_flips_the_toggle_button() {
        let i18n = I18n::load();
        let s = signer();
        for paused in [false, true] {
            let settings = CopySettings {
                paused,
                ..settings()
            };
            let kb = copy_keyboard(&s, &i18n, Locale::En, &settings, 1000);
            let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
            let first = v["inline_keyboard"][0][0]["callback_data"]
                .as_str()
                .unwrap();
            let action = s.verify(first, 1000, 120).unwrap().action;
            if paused {
                assert_eq!(action, UxAction::CopyResume);
            } else {
                assert_eq!(action, UxAction::CopyPause);
            }
        }
    }

    #[test]
    fn size_presets_round_trip_and_are_integers() {
        for bps in SIZE_PRESETS {
            let action = preset_action(bps).unwrap();
            assert_eq!(size_action(action), Some(bps));
        }
        assert_eq!(preset_action(1_234), None);
        assert_eq!(size_action(UxAction::CopyPause), None);
    }

    #[test]
    fn leader_actions_round_trip_for_ten_rows_only() {
        for i in 0..10 {
            assert_eq!(select_index(select_action(i).unwrap()), Some(i));
        }
        assert_eq!(select_action(10), None);
        assert_eq!(select_index(UxAction::CopyPause), None);
    }

    #[test]
    fn the_leader_keyboard_marks_the_current_sizing() {
        let i18n = I18n::load();
        let s = signer();
        let kb = leader_keyboard(&s, &i18n, Locale::En, 2_500, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let presets = v["inline_keyboard"][0].as_array().unwrap();
        assert_eq!(presets.len(), 4);
        let marked: Vec<&str> = presets
            .iter()
            .filter(|b| b["text"].as_str().unwrap().starts_with('•'))
            .map(|b| b["text"].as_str().unwrap())
            .collect();
        assert_eq!(marked, vec!["• 25%"]);
        for b in presets {
            let data = b["callback_data"].as_str().unwrap();
            assert!(data.len() <= 64);
            assert!(s.verify(data, 1000, 120).is_ok());
        }
    }

    #[test]
    fn the_leader_detail_shows_the_full_public_address() {
        let l = leader(2, 2_500);
        let text = render_leader_detail(&I18n::load(), Locale::En, &l);
        assert!(text.contains(&l.address));
        assert!(text.contains("25%"));
    }

    #[test]
    fn every_prompt_says_nothing_has_changed_yet() {
        let i18n = I18n::load();
        let actions = vec![
            CopyAction::Follow {
                leader: leader(2, 0).address,
                size_bps: 2_500,
            },
            CopyAction::Unfollow {
                leader: leader(3, 0).address,
            },
            CopyAction::Pause,
            CopyAction::Resume,
            CopyAction::SetCaps {
                max_order_lamports: 1_000_000_000,
                daily_cap_lamports: 5_000_000_000,
            },
        ];
        for a in actions {
            let text = copy_prompt(&i18n, Locale::En, &a);
            assert!(text.contains("Nothing has changed"), "{a:?}");
        }
    }

    #[test]
    fn a_long_leader_list_is_truncated_with_a_notice() {
        let s = CopySettings {
            followed: (2..16).map(|n| leader(n, 5_000)).collect(),
            ..settings()
        };
        let text = render_copy(&I18n::load(), Locale::En, &s);
        assert!(text.contains("14"));
        let i18n = I18n::load();
        let kb = copy_keyboard(&signer(), &i18n, Locale::En, &s, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let selects = v["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r.as_array().unwrap().iter())
            .filter(|b| {
                let tap = signer()
                    .verify(b["callback_data"].as_str().unwrap(), 1000, 120)
                    .unwrap();
                select_index(tap.action).is_some()
            })
            .count();
        assert_eq!(selects, 10);
    }

    #[test]
    fn the_menu_localizes_to_bengali() {
        let i18n = I18n::load();
        let text = render_copy(&i18n, Locale::Bn, &settings());
        assert!(text.contains(i18n.t(Locale::Bn, "copy.title")));
        assert!(text.contains(i18n.t(Locale::Bn, "copy.running")));
    }
}

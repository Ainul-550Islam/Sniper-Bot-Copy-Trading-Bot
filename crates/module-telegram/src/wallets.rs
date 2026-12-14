//! Wallet menu (Part A, entry A080) — list, switch and create through the
//! custody-backed port. **Never prints key material.**
//!
//! The menu is a thin surface over [`TradeCommandPort::wallets`],
//! [`TradeCommandPort::switch_wallet`] and
//! [`TradeCommandPort::create_wallet`]. Three properties are structural:
//!
//! * **No keys.** It renders [`WalletSummary`], a type that has no field able
//!   to carry a private key, seed phrase or signer handle. A label, a public
//!   address and an opaque id are all it can show.
//! * **Unknown is not zero.** A `None` balance renders as "unknown", never
//!   `0`, so a backend that did not answer cannot look like an empty wallet.
//! * **Refusal is honest.** When the port has no wallet view the menu says so
//!   and offers nothing; it never invents a wallet or claims a switch
//!   succeeded.
//!
//! Switching a wallet is a custody selection, not an order: nothing here can
//! place a trade. Trading stays on the consent-gated console.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::panel::keyboards::sol_label;
use crate::port_views::WalletSummary;
use crate::ux_callback::{UxAction, UxSigner};

/// How many wallets one menu page can offer a select button for. The UX
/// callback vocabulary has ten wallet-select codes (`w0`…`w9`), so a longer
/// list is truncated with an explicit notice rather than silently dropped.
pub const MAX_SELECTABLE: usize = 10;

/// Render the wallet list. `wallets` is exactly what the port returned.
pub fn render_wallets(i18n: &I18n, locale: Locale, wallets: &[WalletSummary]) -> String {
    let mut lines = vec![i18n.t(locale, "wallets.title").to_string()];
    if wallets.is_empty() {
        lines.push(i18n.t(locale, "wallets.none").to_string());
        return lines.join("\n");
    }
    for w in wallets {
        let active = if w.active {
            format!(" {}", i18n.t(locale, "wallets.active"))
        } else {
            String::new()
        };
        let balance = match w.balance_lamports {
            Some(lamports) => format!(
                "{} {} SOL",
                i18n.t(locale, "wallets.balance"),
                sol_label(lamports)
            ),
            None => i18n.t(locale, "wallets.balance_unknown").to_string(),
        };
        lines.push(format!(
            "• {} ({}){active}\n  {}\n  {balance}",
            w.label, w.address, w.id
        ));
    }
    if wallets.len() > MAX_SELECTABLE {
        lines.push(format!(
            "{} ({MAX_SELECTABLE})",
            i18n.t(locale, "wallets.truncated")
        ));
    }
    lines.push(i18n.t(locale, "wallets.no_keys").to_string());
    lines.join("\n")
}

/// The wallet-select action for a row index, or `None` past the vocabulary.
pub fn select_action(index: usize) -> Option<UxAction> {
    match index {
        0 => Some(UxAction::Wallet0),
        1 => Some(UxAction::Wallet1),
        2 => Some(UxAction::Wallet2),
        3 => Some(UxAction::Wallet3),
        4 => Some(UxAction::Wallet4),
        5 => Some(UxAction::Wallet5),
        6 => Some(UxAction::Wallet6),
        7 => Some(UxAction::Wallet7),
        8 => Some(UxAction::Wallet8),
        9 => Some(UxAction::Wallet9),
        _ => None,
    }
}

/// The row index a wallet-select action refers to, or `None` for any other
/// action. This is the ONLY way a tap maps to a wallet, so a forged or
/// out-of-range index cannot reach custody.
pub fn select_index(action: UxAction) -> Option<usize> {
    match action {
        UxAction::Wallet0 => Some(0),
        UxAction::Wallet1 => Some(1),
        UxAction::Wallet2 => Some(2),
        UxAction::Wallet3 => Some(3),
        UxAction::Wallet4 => Some(4),
        UxAction::Wallet5 => Some(5),
        UxAction::Wallet6 => Some(6),
        UxAction::Wallet7 => Some(7),
        UxAction::Wallet8 => Some(8),
        UxAction::Wallet9 => Some(9),
        _ => None,
    }
}

/// Build the wallet keyboard: one select button per row (up to
/// [`MAX_SELECTABLE`]), a create button and a back button.
pub fn wallets_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    wallets: &[WalletSummary],
    now: i64,
) -> String {
    let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
    let mut row: Vec<serde_json::Value> = Vec::new();
    for (index, w) in wallets.iter().take(MAX_SELECTABLE).enumerate() {
        let Some(action) = select_action(index) else {
            break;
        };
        row.push(json!({
            "text": format!("{} {}", index + 1, w.label),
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
        "text": i18n.t(locale, "wallets.create"),
        "callback_data": signer.encode(UxAction::WalletCreate, now),
    })]);
    rows.push(vec![json!({
        "text": i18n.t(locale, "menu.back"),
        "callback_data": signer.encode(UxAction::MainMenu, now),
    })]);
    json!({ "inline_keyboard": rows }).to_string()
}

/// The reply after a successful switch. Names the wallet that is now active
/// and nothing else — no balance claim, no key.
pub fn switched_text(i18n: &I18n, locale: Locale, wallet: &WalletSummary) -> String {
    format!(
        "{}\n{} ({})",
        i18n.t(locale, "wallets.switched"),
        wallet.label,
        wallet.address
    )
}

/// The reply after a successful creation.
pub fn created_text(i18n: &I18n, locale: Locale, wallet: &WalletSummary) -> String {
    format!(
        "{}\n{} ({})",
        i18n.t(locale, "wallets.created"),
        wallet.label,
        wallet.address
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wallet(id: &str, active: bool, balance: Option<u64>) -> WalletSummary {
        WalletSummary {
            id: id.into(),
            label: format!("wallet-{id}"),
            address: format!("Pub{id}"),
            active,
            balance_lamports: balance,
        }
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([11u8; 32])
    }

    #[test]
    fn an_empty_list_says_so_and_is_not_an_error() {
        let text = render_wallets(&I18n::load(), Locale::En, &[]);
        assert!(text.contains("No wallets"));
    }

    #[test]
    fn an_unknown_balance_renders_unknown_not_zero() {
        let text = render_wallets(
            &I18n::load(),
            Locale::En,
            &[wallet("w1", true, None), wallet("w2", false, Some(0))],
        );
        assert!(text.contains("balance unknown"));
        // The known-zero wallet renders an explicit 0, distinguishable.
        assert!(text.contains("0 SOL"));
    }

    #[test]
    fn balances_are_integer_derived_labels() {
        let text = render_wallets(
            &I18n::load(),
            Locale::En,
            &[wallet("w1", true, Some(1_500_000_000))],
        );
        assert!(text.contains("1.5 SOL"));
        assert!(!text.contains("1.5000000000000000"));
    }

    #[test]
    fn the_active_wallet_is_marked() {
        let text = render_wallets(
            &I18n::load(),
            Locale::En,
            &[wallet("w1", true, Some(1)), wallet("w2", false, Some(2))],
        );
        let active_line = text.lines().find(|l| l.contains("wallet-w1")).unwrap();
        assert!(active_line.contains("active"));
        let inactive_line = text.lines().find(|l| l.contains("wallet-w2")).unwrap();
        assert!(!inactive_line.contains("active"));
    }

    #[test]
    fn the_card_always_states_that_no_keys_are_shown() {
        let text = render_wallets(&I18n::load(), Locale::En, &[wallet("w1", true, Some(1))]);
        assert!(text.contains("never"));
    }

    #[test]
    fn select_actions_round_trip_for_ten_rows_only() {
        for i in 0..10 {
            let action = select_action(i).expect("in range");
            assert_eq!(select_index(action), Some(i));
        }
        assert_eq!(select_action(10), None);
        assert_eq!(select_index(UxAction::MainMenu), None);
        assert_eq!(select_index(UxAction::WalletCreate), None);
    }

    #[test]
    fn a_long_list_is_truncated_with_a_notice_and_ten_buttons() {
        let many: Vec<WalletSummary> = (0..14)
            .map(|i| wallet(&format!("w{i}"), i == 0, Some(1)))
            .collect();
        let i18n = I18n::load();
        let text = render_wallets(&i18n, Locale::En, &many);
        assert!(text.contains("10"), "truncation notice must name the cap");
        let kb = wallets_keyboard(&signer(), &i18n, Locale::En, &many, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let selects: Vec<usize> = v["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r.as_array().unwrap().iter())
            .filter_map(|b| {
                let tap = signer()
                    .verify(b["callback_data"].as_str().unwrap(), 1000, 120)
                    .ok()?;
                select_index(tap.action)
            })
            .collect();
        assert_eq!(selects, (0..10).collect::<Vec<usize>>());
    }

    #[test]
    fn every_keyboard_payload_verifies_and_fits_the_cap() {
        let i18n = I18n::load();
        let s = signer();
        let kb = wallets_keyboard(&s, &i18n, Locale::En, &[wallet("w1", true, Some(1))], 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let mut seen = Vec::new();
        for row in v["inline_keyboard"].as_array().unwrap() {
            for b in row.as_array().unwrap() {
                let data = b["callback_data"].as_str().unwrap();
                assert!(data.len() <= 64);
                seen.push(s.verify(data, 1000, 120).unwrap().action);
            }
        }
        assert_eq!(
            seen,
            vec![
                UxAction::Wallet0,
                UxAction::WalletCreate,
                UxAction::MainMenu
            ]
        );
    }

    #[test]
    fn switch_and_create_replies_name_the_wallet_without_a_balance_claim() {
        let i18n = I18n::load();
        let w = wallet("w2", true, None);
        let switched = switched_text(&i18n, Locale::En, &w);
        assert!(switched.contains("wallet-w2"));
        assert!(switched.contains("Pubw2"));
        assert!(!switched.contains("SOL"));
        let created = created_text(&i18n, Locale::En, &w);
        assert!(created.contains("wallet-w2"));
    }

    #[test]
    fn the_menu_localizes_to_bengali() {
        let text = render_wallets(&I18n::load(), Locale::Bn, &[wallet("w1", true, Some(1))]);
        assert!(text.contains(I18n::load().t(Locale::Bn, "wallets.title")));
    }
}

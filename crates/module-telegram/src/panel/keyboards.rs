//! Buy/sell preset keyboards for the token panel (Part A, entry A089).
//!
//! ## These buttons DO NOT move money
//!
//! A preset tap is a UX navigation event in the signed `ux` namespace. It
//! resolves to the exact **console command text** the operator must send
//! (`/buy <mint> 0.1`), which then goes through the existing consent gate and
//! the signed `sc`/`sx` confirmation protocol. There is no second execution
//! path here: this module never touches a port, a signer registry or an
//! executor, and it cannot construct an [`crate::trade_port::OrderRequest`].
//!
//! ## Integer money only
//!
//! Presets are stored as **lamports** (`u64`) and **basis points** (`u16`).
//! The SOL label is derived from lamports with integer division and
//! remainder — no `f64` appears anywhere in this file, so `0.1 SOL` can never
//! become `0.1000000000000000055511151231257827`.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::ux_callback::{UxAction, UxSigner};

/// Lamports in one SOL.
pub const LAMPORTS_PER_SOL: u64 = 1_000_000_000;
/// Basis points that mean "the whole position".
pub const BPS_ALL: u16 = 10_000;

/// A fixed buy preset. `lamports` is the authoritative amount; the label is
/// derived from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuyPreset {
    /// The UX action this button requests.
    pub action: UxAction,
    /// Exact spend, in lamports.
    pub lamports: u64,
}

/// The three fixed buy presets, in display order: 0.1, 0.5 and 1 SOL.
pub const BUY_PRESETS: [BuyPreset; 3] = [
    BuyPreset {
        action: UxAction::BuyTenth,
        lamports: 100_000_000,
    },
    BuyPreset {
        action: UxAction::BuyHalf,
        lamports: 500_000_000,
    },
    BuyPreset {
        action: UxAction::BuyOne,
        lamports: LAMPORTS_PER_SOL,
    },
];

/// A fixed sell preset, as a fraction of the open position in basis points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SellPreset {
    /// The UX action this button requests.
    pub action: UxAction,
    /// Fraction of the position, in basis points (`10000` = all).
    pub percent_bps: u16,
}

/// The three fixed sell presets, in display order: 25%, 50%, 100%.
pub const SELL_PRESETS: [SellPreset; 3] = [
    SellPreset {
        action: UxAction::SellQuarter,
        percent_bps: 2_500,
    },
    SellPreset {
        action: UxAction::SellHalf,
        percent_bps: 5_000,
    },
    SellPreset {
        action: UxAction::SellAll,
        percent_bps: BPS_ALL,
    },
];

/// Render lamports as an exact decimal SOL string using integer arithmetic.
/// Trailing fractional zeros are trimmed; `0` renders as `"0"`.
pub fn sol_label(lamports: u64) -> String {
    let whole = lamports / LAMPORTS_PER_SOL;
    let frac = lamports % LAMPORTS_PER_SOL;
    if frac == 0 {
        return whole.to_string();
    }
    let mut digits = format!("{frac:09}");
    while digits.ends_with('0') {
        digits.pop();
    }
    format!("{whole}.{digits}")
}

/// Render basis points as an exact percentage string (integer arithmetic;
/// `2500` → `"25"`, `1250` → `"12.5"`).
pub fn percent_label(bps: u16) -> String {
    let whole = bps / 100;
    let frac = bps % 100;
    if frac == 0 {
        return whole.to_string();
    }
    let mut digits = format!("{frac:02}");
    while digits.ends_with('0') {
        digits.pop();
    }
    format!("{whole}.{digits}")
}

/// The console command a buy preset resolves to. This is TEXT for the
/// operator to send — it is not an order and it executes nothing.
pub fn buy_command(mint: &str, lamports: u64) -> String {
    format!("/buy {} {}", mint, sol_label(lamports))
}

/// The console command a sell preset resolves to.
pub fn sell_command(mint: &str, percent_bps: u16) -> String {
    format!("/sell {} {}", mint, percent_label(percent_bps))
}

/// Build the panel keyboard: a buy row, a sell row, a custom row and a back
/// button. Every `callback_data` is a signed, TTL-bound UX payload.
///
/// `mint` is only used by the CALLER when a tap is resolved; it is never
/// embedded in the payload (Telegram caps `callback_data` at 64 bytes). The
/// mint comes from the per-user panel context instead, which is why a tap
/// without a fresh panel is refused rather than guessed.
pub fn panel_keyboard(signer: &UxSigner, i18n: &I18n, locale: Locale, now: i64) -> String {
    let buy_row: Vec<serde_json::Value> = BUY_PRESETS
        .iter()
        .map(|p| {
            json!({
                "text": format!("{} {} SOL", i18n.t(locale, "panel.buy"), sol_label(p.lamports)),
                "callback_data": signer.encode(p.action, now),
            })
        })
        .collect();
    let sell_row: Vec<serde_json::Value> = SELL_PRESETS
        .iter()
        .map(|p| {
            json!({
                "text": format!("{} {}%", i18n.t(locale, "panel.sell"), percent_label(p.percent_bps)),
                "callback_data": signer.encode(p.action, now),
            })
        })
        .collect();
    json!({
        "inline_keyboard": [
            buy_row,
            sell_row,
            [
                { "text": i18n.t(locale, "panel.buy_custom"), "callback_data": signer.encode(UxAction::BuyCustom, now) },
                { "text": i18n.t(locale, "panel.sell_custom"), "callback_data": signer.encode(UxAction::SellCustom, now) }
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
    use crate::ux_callback::UxDeny;

    fn signer() -> UxSigner {
        UxSigner::from_bytes([7u8; 32])
    }

    #[test]
    fn sol_labels_are_exact_integer_renders() {
        assert_eq!(sol_label(100_000_000), "0.1");
        assert_eq!(sol_label(500_000_000), "0.5");
        assert_eq!(sol_label(1_000_000_000), "1");
        assert_eq!(sol_label(1), "0.000000001");
        assert_eq!(sol_label(0), "0");
        assert_eq!(sol_label(1_500_000_000), "1.5");
        assert_eq!(sol_label(u64::MAX), "18446744073.709551615");
    }

    #[test]
    fn percent_labels_are_exact_integer_renders() {
        assert_eq!(percent_label(2_500), "25");
        assert_eq!(percent_label(5_000), "50");
        assert_eq!(percent_label(10_000), "100");
        assert_eq!(percent_label(1_250), "12.5");
        assert_eq!(percent_label(1), "0.01");
    }

    #[test]
    fn presets_are_the_required_amounts() {
        let lamports: Vec<u64> = BUY_PRESETS.iter().map(|p| p.lamports).collect();
        assert_eq!(lamports, vec![100_000_000, 500_000_000, 1_000_000_000]);
        let bps: Vec<u16> = SELL_PRESETS.iter().map(|p| p.percent_bps).collect();
        assert_eq!(bps, vec![2_500, 5_000, 10_000]);
    }

    #[test]
    fn preset_commands_round_trip_through_the_command_parser() {
        let mint = bs58::encode([2u8; 32]).into_string();
        for p in BUY_PRESETS {
            let text = buy_command(&mint, p.lamports);
            match crate::commands::parse_command(&text, "") {
                crate::commands::Command::Buy {
                    mint: m,
                    sol,
                    slippage_bps,
                } => {
                    assert_eq!(m, mint);
                    assert_eq!(sol, sol_label(p.lamports));
                    assert!(slippage_bps.is_none());
                }
                other => panic!("expected Buy, got {other:?}"),
            }
        }
        for p in SELL_PRESETS {
            let text = sell_command(&mint, p.percent_bps);
            match crate::commands::parse_command(&text, "") {
                crate::commands::Command::Sell { mint: m, pct, .. } => {
                    assert_eq!(m, mint);
                    assert_eq!(pct, percent_label(p.percent_bps));
                }
                other => panic!("expected Sell, got {other:?}"),
            }
        }
    }

    #[test]
    fn every_button_payload_verifies_and_fits_telegrams_cap() {
        let s = signer();
        let i18n = I18n::load();
        let now = 1_800_000_000i64;
        let kb = panel_keyboard(&s, &i18n, Locale::En, now);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let rows = v["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].as_array().unwrap().len(), 3);
        assert_eq!(rows[1].as_array().unwrap().len(), 3);
        let mut actions = Vec::new();
        for row in rows {
            for button in row.as_array().unwrap() {
                let data = button["callback_data"].as_str().unwrap();
                assert!(data.len() <= 64, "callback_data too long: {}", data.len());
                let tap = s.verify(data, now, 120).expect("own payload must verify");
                actions.push(tap.action);
                assert!(!button["text"].as_str().unwrap().is_empty());
            }
        }
        assert_eq!(
            actions,
            vec![
                UxAction::BuyTenth,
                UxAction::BuyHalf,
                UxAction::BuyOne,
                UxAction::SellQuarter,
                UxAction::SellHalf,
                UxAction::SellAll,
                UxAction::BuyCustom,
                UxAction::SellCustom,
                UxAction::MainMenu,
            ]
        );
    }

    #[test]
    fn an_expired_or_forged_preset_payload_is_refused() {
        let s = signer();
        let now = 1_800_000_000i64;
        let data = s.encode(UxAction::BuyOne, now);
        assert_eq!(
            s.verify(&data, now + 121, 120).unwrap_err(),
            UxDeny::Expired
        );
        let other = UxSigner::from_bytes([8u8; 32]);
        assert_eq!(
            other.verify(&data, now, 120).unwrap_err(),
            UxDeny::BadSignature
        );
    }

    #[test]
    fn the_keyboard_localizes_and_keeps_the_same_actions() {
        let s = signer();
        let i18n = I18n::load();
        let now = 1_800_000_000i64;
        let en = panel_keyboard(&s, &i18n, Locale::En, now);
        let bn = panel_keyboard(&s, &i18n, Locale::Bn, now);
        assert_ne!(en, bn, "labels must differ between locales");
        let codes = |kb: &str| -> Vec<String> {
            let v: serde_json::Value = serde_json::from_str(kb).unwrap();
            v["inline_keyboard"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|r| r.as_array().unwrap().iter())
                .map(|b| b["callback_data"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(codes(&en), codes(&bn), "actions must not differ by locale");
    }
}

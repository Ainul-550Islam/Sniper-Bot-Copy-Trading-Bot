//! Referral menu (Part A, entry A085) — link, earnings and payout status.
//!
//! The SaaS referral programme already exists server-side; this is its
//! Telegram surface. It is **read-only**: there is no payout button, because
//! moving money out must go through the billing surface's own audited flow.
//!
//! Money rules:
//!
//! * earnings and pending payouts are **integer cents**, rendered by
//!   [`usd_label`] with integer arithmetic only — no `f64` anywhere;
//! * a negative balance keeps its sign (a clawback is shown as a clawback,
//!   never as a positive number);
//! * the link and the payout status are the backend's own strings. This
//!   module never constructs a referral URL, so it cannot leak a wrong host
//!   or a guessed code.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::port_views::ReferralSummary;
use crate::ux_callback::{UxAction, UxSigner};

/// Render integer cents as an exact decimal USD string.
///
/// `12345` → `"123.45"`, `100` → `"1"`, `5` → `"0.05"`, `-250` → `"-2.5"`.
/// Trailing fractional zeros are trimmed; the sign is preserved. Uses only
/// integer division and remainder, and `unsigned_abs` so `i64::MIN` cannot
/// overflow.
pub fn usd_label(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let magnitude = cents.unsigned_abs();
    let whole = magnitude / 100;
    let frac = magnitude % 100;
    if frac == 0 {
        return format!("{sign}{whole}");
    }
    let mut digits = format!("{frac:02}");
    while digits.ends_with('0') {
        digits.pop();
    }
    format!("{sign}{whole}.{digits}")
}

/// Render the referral summary.
pub fn render_referral(i18n: &I18n, locale: Locale, s: &ReferralSummary) -> String {
    let mut lines = vec![i18n.t(locale, "referral.title").to_string()];
    if s.code.is_empty() && s.link.is_empty() {
        lines.push(i18n.t(locale, "referral.not_enrolled").to_string());
        return lines.join("\n");
    }
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "referral.code"),
        if s.code.is_empty() {
            i18n.t(locale, "referral.unset")
        } else {
            &s.code
        }
    ));
    if !s.link.is_empty() {
        lines.push(format!("{}: {}", i18n.t(locale, "referral.link"), s.link));
    }
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "referral.referred"),
        s.referred_count
    ));
    lines.push(format!(
        "{}: ${}",
        i18n.t(locale, "referral.earnings"),
        usd_label(s.earnings_cents)
    ));
    lines.push(format!(
        "{}: ${}",
        i18n.t(locale, "referral.pending"),
        usd_label(s.pending_payout_cents)
    ));
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "referral.payout_status"),
        if s.payout_status.is_empty() {
            i18n.t(locale, "referral.unset")
        } else {
            &s.payout_status
        }
    ));
    lines.push(i18n.t(locale, "referral.read_only").to_string());
    lines.join("\n")
}

/// Build the referral keyboard: refresh and back. There is no payout button.
pub fn referral_keyboard(signer: &UxSigner, i18n: &I18n, locale: Locale, now: i64) -> String {
    json!({
        "inline_keyboard": [[
            { "text": i18n.t(locale, "referral.refresh"), "callback_data": signer.encode(UxAction::ReferralRefresh, now) },
            { "text": i18n.t(locale, "menu.back"), "callback_data": signer.encode(UxAction::MainMenu, now) }
        ]]
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> ReferralSummary {
        ReferralSummary {
            code: "ABC123".into(),
            link: "https://example.invalid/r/ABC123".into(),
            referred_count: 7,
            earnings_cents: 12_345,
            pending_payout_cents: 500,
            payout_status: "pending".into(),
        }
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([51u8; 32])
    }

    #[test]
    fn cents_render_exactly_with_integer_arithmetic() {
        assert_eq!(usd_label(0), "0");
        assert_eq!(usd_label(5), "0.05");
        assert_eq!(usd_label(50), "0.5");
        assert_eq!(usd_label(100), "1");
        assert_eq!(usd_label(12_345), "123.45");
        assert_eq!(usd_label(1_000_000), "10000");
        assert_eq!(usd_label(-250), "-2.5");
        assert_eq!(usd_label(-5), "-0.05");
    }

    #[test]
    fn the_extreme_cents_values_do_not_overflow() {
        assert_eq!(usd_label(i64::MAX), "92233720368547758.07");
        assert_eq!(usd_label(i64::MIN), "-92233720368547758.08");
    }

    #[test]
    fn the_summary_shows_link_earnings_and_status_verbatim() {
        let text = render_referral(&I18n::load(), Locale::En, &summary());
        assert!(text.contains("ABC123"));
        assert!(text.contains("https://example.invalid/r/ABC123"));
        assert!(text.contains("7"));
        assert!(text.contains("$123.45"));
        assert!(text.contains("$5"));
        assert!(text.contains("pending"));
    }

    #[test]
    fn a_clawback_keeps_its_negative_sign() {
        let s = ReferralSummary {
            earnings_cents: -250,
            ..summary()
        };
        let text = render_referral(&I18n::load(), Locale::En, &s);
        assert!(text.contains("$-2.5"));
    }

    #[test]
    fn an_unenrolled_operator_is_told_so_without_inventing_a_link() {
        let s = ReferralSummary::default();
        let text = render_referral(&I18n::load(), Locale::En, &s);
        assert!(text.contains("not enrolled"));
        assert!(!text.contains("https://"));
        assert!(!text.contains('$'));
    }

    #[test]
    fn an_empty_status_is_unset_not_a_guess() {
        let s = ReferralSummary {
            payout_status: String::new(),
            ..summary()
        };
        let text = render_referral(&I18n::load(), Locale::En, &s);
        assert!(text.contains("unset"));
    }

    #[test]
    fn the_view_states_it_is_read_only() {
        let text = render_referral(&I18n::load(), Locale::En, &summary());
        assert!(text.contains("read-only"));
    }

    #[test]
    fn the_keyboard_has_refresh_and_back_and_no_payout_button() {
        let i18n = I18n::load();
        let s = signer();
        let kb = referral_keyboard(&s, &i18n, Locale::En, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let actions: Vec<UxAction> = v["inline_keyboard"][0]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let data = b["callback_data"].as_str().unwrap();
                assert!(data.len() <= 64);
                s.verify(data, 1000, 120).unwrap().action
            })
            .collect();
        assert_eq!(actions, vec![UxAction::ReferralRefresh, UxAction::MainMenu]);
        assert!(!kb.to_lowercase().contains("payout"));
        assert!(!kb.to_lowercase().contains("withdraw"));
    }

    #[test]
    fn the_menu_localizes_to_bengali() {
        let i18n = I18n::load();
        let text = render_referral(&i18n, Locale::Bn, &summary());
        assert!(text.contains(i18n.t(Locale::Bn, "referral.title")));
        assert!(text.contains(i18n.t(Locale::Bn, "referral.earnings")));
        // Numbers stay ASCII so they are readable in both locales.
        assert!(text.contains("$123.45"));
    }
}

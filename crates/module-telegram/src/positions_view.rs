//! Positions menu (Part A, entry A081) — paginated positions with PnL and
//! per-position sell-percentage buttons.
//!
//! The view renders exactly the [`PositionPage`] the port returned:
//!
//! * **explicit pagination** — the header names the page, the page size and
//!   the total, and next/prev buttons appear only when they exist. A slice is
//!   never presented as "all positions";
//! * **no arithmetic** — quantity, entry and PnL arrive pre-formatted from the
//!   backend that owns the decimals. This module holds no `f64` and computes
//!   no PnL;
//! * **sell buttons do not sell** — tapping a position opens its token card
//!   and remembers the mint, so the existing panel sell presets (25/50/100 %)
//!   resolve to console command TEXT. Money still moves only through consent
//!   plus the signed confirmation protocol.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::port_views::{PositionPage, PositionSummary};
use crate::ux_callback::{UxAction, UxSigner};

/// Rows per page. Ten matches the ten position-select callback codes.
pub const PAGE_SIZE: u32 = 10;

/// The position-select action for a row index, or `None` past the vocabulary.
pub fn select_action(index: usize) -> Option<UxAction> {
    match index {
        0 => Some(UxAction::Position0),
        1 => Some(UxAction::Position1),
        2 => Some(UxAction::Position2),
        3 => Some(UxAction::Position3),
        4 => Some(UxAction::Position4),
        5 => Some(UxAction::Position5),
        6 => Some(UxAction::Position6),
        7 => Some(UxAction::Position7),
        8 => Some(UxAction::Position8),
        9 => Some(UxAction::Position9),
        _ => None,
    }
}

/// The row index a position-select action refers to, or `None`.
pub fn select_index(action: UxAction) -> Option<usize> {
    match action {
        UxAction::Position0 => Some(0),
        UxAction::Position1 => Some(1),
        UxAction::Position2 => Some(2),
        UxAction::Position3 => Some(3),
        UxAction::Position4 => Some(4),
        UxAction::Position5 => Some(5),
        UxAction::Position6 => Some(6),
        UxAction::Position7 => Some(7),
        UxAction::Position8 => Some(8),
        UxAction::Position9 => Some(9),
        _ => None,
    }
}

fn short_mint(mint: &str) -> String {
    if mint.len() <= 12 {
        return mint.to_string();
    }
    format!("{}…{}", &mint[..6], &mint[mint.len() - 4..])
}

/// Render one position row. Every figure is the backend's own string.
fn render_row(i18n: &I18n, locale: Locale, index: usize, p: &PositionSummary) -> String {
    let mut out = format!(
        "{}. {}\n   {}: {}\n   {}: {}",
        index + 1,
        short_mint(&p.mint),
        i18n.t(locale, "panel.position_qty"),
        p.quantity_display,
        i18n.t(locale, "panel.position_entry"),
        p.entry_display
    );
    out.push_str(&format!(
        "\n   {}: {}",
        i18n.t(locale, "panel.position_pnl"),
        p.unrealized_display
    ));
    if let Some(ms) = p.opened_at_ms {
        if let Some(ts) = chrono::DateTime::from_timestamp_millis(ms) {
            out.push_str(&format!(
                "\n   {}: {}",
                i18n.t(locale, "panel.position_opened"),
                ts.to_rfc3339()
            ));
        }
    }
    out
}

/// Render a page of positions.
pub fn render_positions(i18n: &I18n, locale: Locale, page: &PositionPage) -> String {
    let mut lines = vec![i18n.t(locale, "positions.title").to_string()];
    if page.total == 0 {
        lines.push(i18n.t(locale, "positions.none").to_string());
        return lines.join("\n");
    }
    lines.push(format!(
        "{} {} · {} {}",
        i18n.t(locale, "positions.page"),
        page.page + 1,
        i18n.t(locale, "positions.total"),
        page.total
    ));
    if page.items.is_empty() {
        // A page past the end is not "no positions": say the page is empty.
        lines.push(i18n.t(locale, "positions.page_empty").to_string());
        return lines.join("\n");
    }
    for (index, p) in page.items.iter().enumerate() {
        lines.push(render_row(i18n, locale, index, p));
    }
    lines.push(i18n.t(locale, "positions.tap_hint").to_string());
    lines.join("\n")
}

/// Build the positions keyboard: one button per row, then paging, then back.
pub fn positions_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    page: &PositionPage,
    now: i64,
) -> String {
    let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
    let mut row: Vec<serde_json::Value> = Vec::new();
    for (index, p) in page.items.iter().enumerate() {
        let Some(action) = select_action(index) else {
            break;
        };
        row.push(json!({
            "text": format!("{} {}", index + 1, short_mint(&p.mint)),
            "callback_data": signer.encode(action, now),
        }));
        if row.len() == 2 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    let mut paging: Vec<serde_json::Value> = Vec::new();
    if page.page > 0 {
        paging.push(json!({
            "text": i18n.t(locale, "positions.prev"),
            "callback_data": signer.encode(UxAction::PositionsPrev, now),
        }));
    }
    if page.has_more {
        paging.push(json!({
            "text": i18n.t(locale, "positions.next"),
            "callback_data": signer.encode(UxAction::PositionsNext, now),
        }));
    }
    if !paging.is_empty() {
        rows.push(paging);
    }
    rows.push(vec![json!({
        "text": i18n.t(locale, "menu.back"),
        "callback_data": signer.encode(UxAction::MainMenu, now),
    })]);
    json!({ "inline_keyboard": rows }).to_string()
}

/// The page number to request after a next/prev tap. Saturates at 0 so a
/// prev tap on the first page cannot underflow into a huge page index.
pub fn step_page(current: u32, action: UxAction) -> u32 {
    match action {
        UxAction::PositionsNext => current.saturating_add(1),
        UxAction::PositionsPrev => current.saturating_sub(1),
        _ => current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mint(n: u8) -> String {
        bs58::encode([n; 32]).into_string()
    }

    fn position(n: u8) -> PositionSummary {
        PositionSummary {
            mint: mint(n),
            quantity_display: "1000 TOKEN".into(),
            entry_display: "0.0000012 SOL".into(),
            unrealized_display: "-0.02 SOL".into(),
            opened_at_ms: Some(1_700_000_000_000),
        }
    }

    fn page(items: Vec<PositionSummary>, page: u32, total: u64, has_more: bool) -> PositionPage {
        PositionPage {
            items,
            page,
            page_size: PAGE_SIZE,
            total,
            has_more,
        }
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([13u8; 32])
    }

    #[test]
    fn no_positions_says_none() {
        let text = render_positions(&I18n::load(), Locale::En, &page(vec![], 0, 0, false));
        assert!(text.contains("No open positions"));
    }

    #[test]
    fn a_page_past_the_end_is_not_reported_as_flat() {
        let text = render_positions(&I18n::load(), Locale::En, &page(vec![], 5, 3, false));
        assert!(text.contains("empty"));
        assert!(!text.contains("No open positions"));
    }

    #[test]
    fn the_header_names_page_and_total() {
        let text = render_positions(
            &I18n::load(),
            Locale::En,
            &page(vec![position(2)], 1, 12, true),
        );
        assert!(text.contains("2"), "page is 1-based in the header");
        assert!(text.contains("12"));
    }

    #[test]
    fn figures_are_rendered_verbatim_with_no_arithmetic() {
        let text = render_positions(
            &I18n::load(),
            Locale::En,
            &page(vec![position(2)], 0, 1, false),
        );
        assert!(text.contains("1000 TOKEN"));
        assert!(text.contains("0.0000012 SOL"));
        assert!(text.contains("-0.02 SOL"));
    }

    #[test]
    fn select_actions_round_trip_for_ten_rows_only() {
        for i in 0..10 {
            assert_eq!(select_index(select_action(i).unwrap()), Some(i));
        }
        assert_eq!(select_action(10), None);
        assert_eq!(select_index(UxAction::PositionsNext), None);
    }

    #[test]
    fn paging_buttons_appear_only_when_they_exist() {
        let i18n = I18n::load();
        let s = signer();
        let actions = |p: &PositionPage| -> Vec<UxAction> {
            let kb = positions_keyboard(&s, &i18n, Locale::En, p, 1000);
            let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
            v["inline_keyboard"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|r| r.as_array().unwrap().iter())
                .map(|b| {
                    s.verify(b["callback_data"].as_str().unwrap(), 1000, 120)
                        .unwrap()
                        .action
                })
                .collect()
        };
        let first = actions(&page(vec![position(2)], 0, 12, true));
        assert!(first.contains(&UxAction::PositionsNext));
        assert!(!first.contains(&UxAction::PositionsPrev));
        let middle = actions(&page(vec![position(2)], 1, 12, true));
        assert!(middle.contains(&UxAction::PositionsNext));
        assert!(middle.contains(&UxAction::PositionsPrev));
        let last = actions(&page(vec![position(2)], 2, 12, false));
        assert!(!last.contains(&UxAction::PositionsNext));
        assert!(last.contains(&UxAction::PositionsPrev));
    }

    #[test]
    fn stepping_a_page_never_underflows() {
        assert_eq!(step_page(0, UxAction::PositionsPrev), 0);
        assert_eq!(step_page(0, UxAction::PositionsNext), 1);
        assert_eq!(step_page(3, UxAction::PositionsPrev), 2);
        assert_eq!(step_page(u32::MAX, UxAction::PositionsNext), u32::MAX);
        assert_eq!(step_page(4, UxAction::MainMenu), 4);
    }

    #[test]
    fn every_payload_verifies_and_fits_the_cap() {
        let i18n = I18n::load();
        let s = signer();
        let many: Vec<PositionSummary> = (2..14).map(position).collect();
        let kb = positions_keyboard(&s, &i18n, Locale::En, &page(many, 0, 12, true), 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let mut selects = 0;
        for row in v["inline_keyboard"].as_array().unwrap() {
            for b in row.as_array().unwrap() {
                let data = b["callback_data"].as_str().unwrap();
                assert!(data.len() <= 64);
                let tap = s.verify(data, 1000, 120).unwrap();
                if select_index(tap.action).is_some() {
                    selects += 1;
                }
            }
        }
        assert_eq!(selects, 10, "only ten rows are selectable");
    }

    #[test]
    fn the_view_localizes_to_bengali() {
        let text = render_positions(
            &I18n::load(),
            Locale::Bn,
            &page(vec![position(2)], 0, 1, false),
        );
        assert!(text.contains(I18n::load().t(Locale::Bn, "positions.title")));
    }
}

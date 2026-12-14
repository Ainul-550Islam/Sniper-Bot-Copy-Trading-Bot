//! Limit + DCA orders menu (Part A, entry A082).
//!
//! The menu reads [`OrderSummary`] rows from the port and renders them with a
//! kind filter (all / limit / DCA). Two properties matter:
//!
//! * **no invented figures** — amount, price and status are the backend's own
//!   strings; this module holds no `f64` and computes no fill percentage;
//! * **cancelling is a two-step, confirmed intent** — tapping a row stages a
//!   [`PendingMenuAction::CancelOrder`] and shows a confirm/abort keyboard.
//!   Only the confirm tap calls `port.cancel_order`, and the staged action is
//!   taken (not read), so a replayed confirm cannot cancel twice.
//!
//! Creating a limit order or a DCA schedule is deliberately NOT offered here:
//! order creation spends money and must go through the existing consent plus
//! signed-confirmation path in `commands`, not a menu button.

use serde_json::json;

use crate::i18n::{I18n, Locale};
use crate::menu_state::PendingMenuAction;
use crate::port_views::{OrderKind, OrderSummary};
use crate::ux_callback::{UxAction, UxSigner};

/// Largest number of rows the menu will render (ten-button vocabulary).
pub const MAX_SELECTABLE: usize = 10;

/// Which orders the menu is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OrderFilter {
    /// Every resting order.
    #[default]
    All,
    /// Limit orders only.
    Limit,
    /// DCA schedules only.
    Dca,
}

impl OrderFilter {
    /// The filter a tab tap selects, or `None` for a non-tab action.
    pub fn from_action(action: UxAction) -> Option<Self> {
        match action {
            UxAction::OrdersAll => Some(OrderFilter::All),
            UxAction::OrdersLimit => Some(OrderFilter::Limit),
            UxAction::OrdersDca => Some(OrderFilter::Dca),
            _ => None,
        }
    }

    /// Whether a row belongs in this filter.
    pub fn admits(&self, kind: OrderKind) -> bool {
        match self {
            OrderFilter::All => true,
            OrderFilter::Limit => kind == OrderKind::Limit,
            OrderFilter::Dca => kind == OrderKind::Dca,
        }
    }

    /// The i18n key naming this filter.
    pub fn label_key(&self) -> &'static str {
        match self {
            OrderFilter::All => "orders.filter_all",
            OrderFilter::Limit => "orders.filter_limit",
            OrderFilter::Dca => "orders.filter_dca",
        }
    }
}

/// Apply a filter, preserving the backend's order.
pub fn filter_rows(rows: &[OrderSummary], filter: OrderFilter) -> Vec<OrderSummary> {
    rows.iter()
        .filter(|r| filter.admits(r.kind))
        .cloned()
        .collect()
}

/// The row-select action for an index, or `None` past the vocabulary.
pub fn select_action(index: usize) -> Option<UxAction> {
    match index {
        0 => Some(UxAction::Order0),
        1 => Some(UxAction::Order1),
        2 => Some(UxAction::Order2),
        3 => Some(UxAction::Order3),
        4 => Some(UxAction::Order4),
        5 => Some(UxAction::Order5),
        6 => Some(UxAction::Order6),
        7 => Some(UxAction::Order7),
        8 => Some(UxAction::Order8),
        9 => Some(UxAction::Order9),
        _ => None,
    }
}

/// The index a row-select action refers to, or `None`.
pub fn select_index(action: UxAction) -> Option<usize> {
    match action {
        UxAction::Order0 => Some(0),
        UxAction::Order1 => Some(1),
        UxAction::Order2 => Some(2),
        UxAction::Order3 => Some(3),
        UxAction::Order4 => Some(4),
        UxAction::Order5 => Some(5),
        UxAction::Order6 => Some(6),
        UxAction::Order7 => Some(7),
        UxAction::Order8 => Some(8),
        UxAction::Order9 => Some(9),
        _ => None,
    }
}

fn short(value: &str) -> String {
    if value.len() <= 12 {
        return value.to_string();
    }
    format!("{}…{}", &value[..6], &value[value.len() - 4..])
}

fn side_key(side: crate::trade_port::TradeAction) -> &'static str {
    match side {
        crate::trade_port::TradeAction::Buy => "orders.side_buy",
        crate::trade_port::TradeAction::Sell => "orders.side_sell",
    }
}

/// Render one order row.
fn render_row(i18n: &I18n, locale: Locale, index: usize, o: &OrderSummary) -> String {
    let mut out = format!(
        "{}. {} · {} · {}\n   {}\n   {}: {}",
        index + 1,
        i18n.t(locale, o.kind.label_key()),
        i18n.t(locale, side_key(o.side)),
        short(&o.mint),
        o.amount_display,
        i18n.t(locale, "orders.status"),
        o.status
    );
    if let Some(ms) = o.created_at_ms {
        if let Some(ts) = chrono::DateTime::from_timestamp_millis(ms) {
            out.push_str(&format!(
                "\n   {}: {}",
                i18n.t(locale, "orders.created"),
                ts.to_rfc3339()
            ));
        }
    }
    out
}

/// Render the orders menu for one filter.
pub fn render_orders(
    i18n: &I18n,
    locale: Locale,
    all: &[OrderSummary],
    filter: OrderFilter,
) -> String {
    let mut lines = vec![i18n.t(locale, "orders.title").to_string()];
    lines.push(format!(
        "{}: {}",
        i18n.t(locale, "orders.showing"),
        i18n.t(locale, filter.label_key())
    ));
    let rows = filter_rows(all, filter);
    if rows.is_empty() {
        let key = if all.is_empty() {
            "orders.none"
        } else {
            "orders.none_for_filter"
        };
        lines.push(i18n.t(locale, key).to_string());
        return lines.join("\n");
    }
    for (index, o) in rows.iter().take(MAX_SELECTABLE).enumerate() {
        lines.push(render_row(i18n, locale, index, o));
    }
    if rows.len() > MAX_SELECTABLE {
        lines.push(format!(
            "{} ({})",
            i18n.t(locale, "orders.truncated"),
            rows.len()
        ));
    }
    lines.push(i18n.t(locale, "orders.tap_hint").to_string());
    lines.push(i18n.t(locale, "orders.create_hint").to_string());
    lines.join("\n")
}

/// Build the orders keyboard: filter tabs, one button per row, then back.
pub fn orders_keyboard(
    signer: &UxSigner,
    i18n: &I18n,
    locale: Locale,
    all: &[OrderSummary],
    filter: OrderFilter,
    now: i64,
) -> String {
    let mut rows: Vec<Vec<serde_json::Value>> = vec![vec![
        json!({ "text": i18n.t(locale, "orders.filter_all"), "callback_data": signer.encode(UxAction::OrdersAll, now) }),
        json!({ "text": i18n.t(locale, "orders.filter_limit"), "callback_data": signer.encode(UxAction::OrdersLimit, now) }),
        json!({ "text": i18n.t(locale, "orders.filter_dca"), "callback_data": signer.encode(UxAction::OrdersDca, now) }),
    ]];
    let visible = filter_rows(all, filter);
    let mut row: Vec<serde_json::Value> = Vec::new();
    for (index, o) in visible.iter().take(MAX_SELECTABLE).enumerate() {
        let Some(action) = select_action(index) else {
            break;
        };
        row.push(json!({
            "text": format!("{} {}", index + 1, i18n.t(locale, o.kind.label_key())),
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

/// Render the detail card for one selected order. Read-only: it shows what
/// the backend reports and offers a cancel button, nothing else.
pub fn render_order_detail(i18n: &I18n, locale: Locale, o: &OrderSummary) -> String {
    format!(
        "{}\n\n{} · {}\n{}\n{}: {}\n{}: {}\n\n{}",
        i18n.t(locale, "orders.detail_title"),
        i18n.t(locale, o.kind.label_key()),
        i18n.t(locale, side_key(o.side)),
        o.mint,
        i18n.t(locale, "orders.amount"),
        o.amount_display,
        i18n.t(locale, "orders.status"),
        o.status,
        i18n.t(locale, "orders.detail_hint")
    )
}

/// Build the order-detail keyboard: cancel (which asks for confirmation) and
/// back. There is no create, edit or retry button.
pub fn order_detail_keyboard(signer: &UxSigner, i18n: &I18n, locale: Locale, now: i64) -> String {
    json!({
        "inline_keyboard": [
            [{ "text": i18n.t(locale, "orders.cancel"), "callback_data": signer.encode(UxAction::OrderCancelAsk, now) }],
            [{ "text": i18n.t(locale, "menu.back"), "callback_data": signer.encode(UxAction::OrdersMenu, now) }]
        ]
    })
    .to_string()
}

/// The confirmation text for a staged cancel. It names the order and states
/// plainly that nothing has happened yet.
pub fn cancel_prompt(i18n: &I18n, locale: Locale, order: &OrderSummary) -> String {
    format!(
        "{}\n\n{} {}\n{}\n{}",
        i18n.t(locale, "orders.cancel_title"),
        i18n.t(locale, o_kind_key(order)),
        short(&order.mint),
        order.amount_display,
        i18n.t(locale, "menu.confirm_hint")
    )
}

fn o_kind_key(order: &OrderSummary) -> &'static str {
    order.kind.label_key()
}

/// The confirm/abort keyboard shared by every staged menu change.
pub fn confirm_keyboard(signer: &UxSigner, i18n: &I18n, locale: Locale, now: i64) -> String {
    json!({
        "inline_keyboard": [[
            { "text": i18n.t(locale, "menu.confirm"), "callback_data": signer.encode(UxAction::MenuConfirm, now) },
            { "text": i18n.t(locale, "menu.abort"), "callback_data": signer.encode(UxAction::MenuAbort, now) }
        ]]
    })
    .to_string()
}

/// The staged intent for cancelling `order_id`.
pub fn cancel_intent(order_id: &str) -> PendingMenuAction {
    PendingMenuAction::CancelOrder {
        order_id: order_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trade_port::TradeAction;

    fn order(n: u8, kind: OrderKind) -> OrderSummary {
        OrderSummary {
            id: format!("ord{n}"),
            kind,
            mint: bs58::encode([n; 32]).into_string(),
            side: if n % 2 == 0 {
                TradeAction::Buy
            } else {
                TradeAction::Sell
            },
            amount_display: "0.5 SOL @ 0.0000012".into(),
            status: "open".into(),
            created_at_ms: Some(1_700_000_000_000),
        }
    }

    fn mixed() -> Vec<OrderSummary> {
        vec![
            order(2, OrderKind::Limit),
            order(3, OrderKind::Dca),
            order(4, OrderKind::Limit),
        ]
    }

    fn signer() -> UxSigner {
        UxSigner::from_bytes([21u8; 32])
    }

    #[test]
    fn no_orders_says_none() {
        let text = render_orders(&I18n::load(), Locale::En, &[], OrderFilter::All);
        assert!(text.contains("No resting orders"));
    }

    #[test]
    fn an_empty_filter_is_not_reported_as_no_orders_at_all() {
        let only_limit = vec![order(2, OrderKind::Limit)];
        let text = render_orders(&I18n::load(), Locale::En, &only_limit, OrderFilter::Dca);
        assert!(text.contains("No DCA"));
        assert!(!text.contains("No resting orders"));
    }

    #[test]
    fn filters_select_only_their_kind_and_keep_backend_order() {
        let rows = mixed();
        let limits = filter_rows(&rows, OrderFilter::Limit);
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].id, "ord2");
        assert_eq!(limits[1].id, "ord4");
        let dca = filter_rows(&rows, OrderFilter::Dca);
        assert_eq!(dca.len(), 1);
        assert_eq!(dca[0].id, "ord3");
        assert_eq!(filter_rows(&rows, OrderFilter::All).len(), 3);
    }

    #[test]
    fn tab_taps_map_to_filters_and_other_actions_do_not() {
        assert_eq!(
            OrderFilter::from_action(UxAction::OrdersLimit),
            Some(OrderFilter::Limit)
        );
        assert_eq!(
            OrderFilter::from_action(UxAction::OrdersDca),
            Some(OrderFilter::Dca)
        );
        assert_eq!(
            OrderFilter::from_action(UxAction::OrdersAll),
            Some(OrderFilter::All)
        );
        assert_eq!(OrderFilter::from_action(UxAction::MainMenu), None);
        assert_eq!(OrderFilter::default(), OrderFilter::All);
    }

    #[test]
    fn amounts_and_status_are_rendered_verbatim() {
        let text = render_orders(&I18n::load(), Locale::En, &mixed(), OrderFilter::All);
        assert!(text.contains("0.5 SOL @ 0.0000012"));
        assert!(text.contains("open"));
        assert!(text.contains("Limit"));
        assert!(text.contains("DCA"));
    }

    #[test]
    fn select_actions_round_trip_for_ten_rows_only() {
        for i in 0..10 {
            assert_eq!(select_index(select_action(i).unwrap()), Some(i));
        }
        assert_eq!(select_action(10), None);
        assert_eq!(select_index(UxAction::OrdersAll), None);
    }

    #[test]
    fn a_long_list_is_truncated_with_a_notice() {
        let many: Vec<OrderSummary> = (2..16).map(|n| order(n, OrderKind::Limit)).collect();
        let text = render_orders(&I18n::load(), Locale::En, &many, OrderFilter::All);
        assert!(text.contains("14"));
        assert!(text.contains("first"));
    }

    #[test]
    fn the_keyboard_offers_only_visible_rows_and_no_create_button() {
        let i18n = I18n::load();
        let s = signer();
        let kb = orders_keyboard(&s, &i18n, Locale::En, &mixed(), OrderFilter::Dca, 1000);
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
                assert!(!matches!(tap.action, UxAction::MenuConfirm));
            }
        }
        assert_eq!(selects, 1, "only the DCA row is selectable");
        assert!(!kb.contains("/limit "), "no order-creation button");
    }

    #[test]
    fn the_detail_card_shows_the_full_mint_and_offers_cancel_only() {
        let i18n = I18n::load();
        let s = signer();
        let o = order(2, OrderKind::Limit);
        let text = render_order_detail(&i18n, Locale::En, &o);
        assert!(text.contains(&o.mint));
        assert!(text.contains("0.5 SOL @ 0.0000012"));
        assert!(text.contains("open"));
        let kb = order_detail_keyboard(&s, &i18n, Locale::En, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let actions: Vec<UxAction> = v["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r.as_array().unwrap().iter())
            .map(|b| {
                s.verify(b["callback_data"].as_str().unwrap(), 1000, 120)
                    .unwrap()
                    .action
            })
            .collect();
        assert_eq!(
            actions,
            vec![UxAction::OrderCancelAsk, UxAction::OrdersMenu]
        );
    }

    #[test]
    fn the_cancel_prompt_names_the_order_and_says_nothing_happened() {
        let text = cancel_prompt(&I18n::load(), Locale::En, &order(2, OrderKind::Limit));
        assert!(text.contains("Cancel"));
        assert!(text.contains("0.5 SOL"));
        assert!(text.contains("Nothing has changed"));
    }

    #[test]
    fn the_confirm_keyboard_carries_confirm_and_abort_only() {
        let i18n = I18n::load();
        let s = signer();
        let kb = confirm_keyboard(&s, &i18n, Locale::En, 1000);
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let actions: Vec<UxAction> = v["inline_keyboard"][0]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                s.verify(b["callback_data"].as_str().unwrap(), 1000, 120)
                    .unwrap()
                    .action
            })
            .collect();
        assert_eq!(actions, vec![UxAction::MenuConfirm, UxAction::MenuAbort]);
    }

    #[test]
    fn the_cancel_intent_carries_the_backend_id() {
        assert_eq!(
            cancel_intent("ord7"),
            PendingMenuAction::CancelOrder {
                order_id: "ord7".into()
            }
        );
    }

    #[test]
    fn the_menu_localizes_to_bengali() {
        let i18n = I18n::load();
        let text = render_orders(&i18n, Locale::Bn, &mixed(), OrderFilter::All);
        assert!(text.contains(i18n.t(Locale::Bn, "orders.title")));
        assert!(text.contains(i18n.t(Locale::Bn, "orders.kind_dca")));
    }
}

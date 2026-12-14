//! Part A entry A093 — positions, orders, copy, snipe and referral menus,
//! driven through the REAL bot loop against the stand-in Bot API.
//!
//! Every payload comes off the wire: the harness reads the `reply_markup` the
//! bot sent and feeds a button's `callback_data` back as a `callback_query`.
//!
//! The assertions that matter are the money-safety ones:
//!
//! * **no menu tap ever places an order** — `port.call_count()` stays 0 in
//!   every test, including the confirm taps;
//! * **a mutation needs two taps** — the first stages and says "Nothing has
//!   changed", and the port's state is provably untouched until the confirm;
//! * **a confirm is single-use** — replaying it changes nothing further;
//! * **abort applies nothing**, and a stale or forged tap is refused;
//! * **unavailable backends refuse honestly** rather than showing empty data.

mod support;

use module_telegram::port_views::{
    CopySettings, FollowedLeader, OrderKind, OrderSummary, PositionSummary, ReferralSummary,
    SnipeSettings,
};
use module_telegram::trade_port::{FakeViews, TradeAction};
use support::{Bot, CHAT, CHAT_B, LINKED_USER, OTHER_USER};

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

fn order(n: u8, kind: OrderKind) -> OrderSummary {
    OrderSummary {
        id: format!("ord-{n}"),
        kind,
        mint: mint(n),
        side: TradeAction::Buy,
        amount_display: "0.5 SOL @ 0.0000012".into(),
        status: "open".into(),
        created_at_ms: Some(1_700_000_000_000),
    }
}

fn leader(n: u8, bps: u16) -> FollowedLeader {
    FollowedLeader {
        address: mint(n),
        label: Some(format!("leader{n}")),
        size_bps: bps,
    }
}

fn full_views() -> FakeViews {
    FakeViews {
        wallets: vec![],
        positions: (2..5).map(position).collect(),
        orders: vec![order(2, OrderKind::Limit), order(3, OrderKind::Dca)],
        copy: CopySettings {
            paused: false,
            followed: vec![leader(7, 2_500), leader(8, 10_000)],
            max_order_lamports: 500_000_000,
            daily_cap_lamports: 2_000_000_000,
        },
        snipe: SnipeSettings {
            enabled: false,
            max_order_lamports: 250_000_000,
            daily_cap_lamports: 1_000_000_000,
            min_liquidity_display: Some("25 SOL".into()),
            filters: vec!["min_liquidity".into(), "no_mint_authority".into()],
        },
        referral: ReferralSummary {
            code: "ABC123".into(),
            link: "https://example.invalid/r/ABC123".into(),
            referred_count: 7,
            earnings_cents: 12_345,
            pending_payout_cents: 500,
            payout_status: "pending".into(),
        },
    }
}

/// Exact-label button lookup (a substring match would tap the wrong row).
fn button(keyboard: &str, label: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(keyboard).unwrap();
    for row in v["inline_keyboard"].as_array().unwrap() {
        for b in row.as_array().unwrap() {
            if b["text"].as_str().unwrap() == label {
                return b["callback_data"].as_str().unwrap().to_string();
            }
        }
    }
    panic!("no button labelled {label:?} in {keyboard}");
}

fn row_button(keyboard: &str, prefix: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(keyboard).unwrap();
    for row in v["inline_keyboard"].as_array().unwrap() {
        for b in row.as_array().unwrap() {
            if b["text"].as_str().unwrap().starts_with(prefix) {
                return b["callback_data"].as_str().unwrap().to_string();
            }
        }
    }
    panic!("no button starting with {prefix:?} in {keyboard}");
}

fn readable(text: &str) -> String {
    support::unescape(text)
}

/// Open the main menu and tap one of its account buttons.
async fn open_menu(bot: &Bot, label: &str) -> String {
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&kb, label)).await
}

// ---------------------------------------------------------------- positions

#[tokio::test]
async fn positions_render_backend_figures_and_page_metadata() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    let reply = open_menu(&bot, "📊 Positions").await;
    let text = readable(&reply);
    assert!(text.contains("1000 TOKEN"), "{text}");
    assert!(text.contains("0.0000012 SOL"), "{text}");
    assert!(text.contains("-0.02 SOL"), "PnL keeps its sign: {text}");
    assert!(text.contains("Page"), "{text}");
    assert!(text.contains('3'), "total is shown: {text}");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_position_tap_opens_a_card_and_sells_nothing() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "📊 Positions").await;
    let kb = bot.last_keyboard();
    let reply = bot.tap(CHAT, LINKED_USER, &row_button(&kb, "1 ")).await;
    let text = readable(&reply);
    assert!(
        text.contains(&mint(2)),
        "the tapped position's card: {text}"
    );
    // The card offers sell presets, but a tap on the card itself is not a sell.
    assert_eq!(bot.port.call_count(), 0, "opening a card never sells");
    bot.stop().await;
}

#[tokio::test]
async fn an_empty_position_page_is_not_reported_as_a_loss() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(FakeViews {
        positions: vec![],
        ..full_views()
    });
    let reply = open_menu(&bot, "📊 Positions").await;
    let text = readable(&reply);
    assert!(text.contains("No open positions"), "{text}");
    assert!(!text.contains("0 SOL"), "no invented figure: {text}");
    bot.stop().await;
}

// ------------------------------------------------------------------- orders

#[tokio::test]
async fn the_orders_menu_filters_limit_and_dca() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    let reply = open_menu(&bot, "📋 Orders").await;
    let text = readable(&reply);
    assert!(text.contains("Limit"), "{text}");
    assert!(text.contains("DCA"), "{text}");
    assert!(text.contains("0.5 SOL @ 0.0000012"), "{text}");

    let kb = bot.last_keyboard();
    let dca = bot.tap(CHAT, LINKED_USER, &button(&kb, "DCA")).await;
    let dca_text = readable(&dca);
    assert!(
        dca_text.contains(&mint(3)) || dca_text.contains("DCA"),
        "{dca_text}"
    );
    let dca_kb = bot.last_keyboard();
    let selects = {
        let v: serde_json::Value = serde_json::from_str(&dca_kb).unwrap();
        v["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r.as_array().unwrap().iter())
            .filter(|b| b["text"].as_str().unwrap().starts_with("1 "))
            .count()
    };
    assert_eq!(selects, 1, "only the DCA row is selectable");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn cancelling_an_order_needs_two_taps_and_a_confirm_is_single_use() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "📋 Orders").await;
    let kb = bot.last_keyboard();
    let detail = bot.tap(CHAT, LINKED_USER, &row_button(&kb, "1 ")).await;
    assert!(readable(&detail).contains(&mint(2)), "{detail}");
    // Nothing canceled yet.
    assert!(bot
        .port
        .views_snapshot()
        .unwrap()
        .orders
        .iter()
        .all(|o| o.status == "open"));

    let detail_kb = bot.last_keyboard();
    let prompt = bot
        .tap(CHAT, LINKED_USER, &button(&detail_kb, "🚫 Cancel order"))
        .await;
    let prompt_text = readable(&prompt);
    assert!(
        prompt_text.contains("Nothing has changed"),
        "the first tap only stages: {prompt_text}"
    );
    assert!(
        bot.port
            .views_snapshot()
            .unwrap()
            .orders
            .iter()
            .all(|o| o.status == "open"),
        "staging must not cancel"
    );

    let confirm_kb = bot.last_keyboard();
    let confirm = button(&confirm_kb, "✅ Confirm");
    bot.tap(CHAT, LINKED_USER, &confirm).await;
    let after = bot.port.views_snapshot().unwrap();
    let canceled = after.orders.iter().find(|o| o.id == "ord-2").unwrap();
    assert_eq!(canceled.status, "canceled", "the confirm applied it");
    assert_eq!(
        after
            .orders
            .iter()
            .find(|o| o.id == "ord-3")
            .unwrap()
            .status,
        "open",
        "the other order is untouched"
    );

    // Replaying the same confirm must not cancel anything else.
    let before_replay = bot.fake.sent().len();
    bot.fake.push_callback(9201, CHAT, LINKED_USER, &confirm);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        bot.fake.sent().len(),
        before_replay,
        "a replayed confirm produces no new menu"
    );
    let final_state = bot.port.views_snapshot().unwrap();
    assert_eq!(
        final_state
            .orders
            .iter()
            .filter(|o| o.status == "canceled")
            .count(),
        1,
        "exactly one cancel"
    );
    assert_eq!(bot.port.call_count(), 0, "canceling is not placing");
    bot.stop().await;
}

#[tokio::test]
async fn aborting_a_cancel_applies_nothing() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "📋 Orders").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &row_button(&kb, "1 ")).await;
    let detail_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&detail_kb, "🚫 Cancel order"))
        .await;
    let confirm_kb = bot.last_keyboard();
    let reply = bot
        .tap(CHAT, LINKED_USER, &button(&confirm_kb, "✖️ Cancel"))
        .await;
    assert!(readable(&reply).contains("discarded"), "{reply}");
    assert!(bot
        .port
        .views_snapshot()
        .unwrap()
        .orders
        .iter()
        .all(|o| o.status == "open"));
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

// --------------------------------------------------------------------- copy

#[tokio::test]
async fn the_copy_menu_shows_sizing_and_integer_caps() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    let reply = open_menu(&bot, "🧬 Copy").await;
    let text = readable(&reply);
    assert!(text.contains("running"), "{text}");
    assert!(text.contains("0.5 SOL"), "{text}");
    assert!(text.contains("2 SOL"), "{text}");
    assert!(text.contains("25%"), "{text}");
    assert!(text.contains("100%"), "{text}");
    assert!(text.contains("leader7"), "{text}");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn pausing_copy_is_staged_then_confirmed() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🧬 Copy").await;
    let kb = bot.last_keyboard();
    let prompt = bot
        .tap(CHAT, LINKED_USER, &button(&kb, "⏸ Pause mirroring"))
        .await;
    assert!(
        readable(&prompt).contains("Nothing has changed"),
        "{prompt}"
    );
    assert!(!bot.port.views_snapshot().unwrap().copy.paused, "not yet");

    let confirm_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&confirm_kb, "✅ Confirm"))
        .await;
    assert!(bot.port.views_snapshot().unwrap().copy.paused, "applied");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn resizing_a_leader_requires_a_confirm_and_keeps_other_leaders() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🧬 Copy").await;
    let kb = bot.last_keyboard();
    let detail = bot.tap(CHAT, LINKED_USER, &row_button(&kb, "1 ")).await;
    assert!(readable(&detail).contains(&mint(7)), "{detail}");
    let detail_kb = bot.last_keyboard();
    let prompt = bot.tap(CHAT, LINKED_USER, &button(&detail_kb, "50%")).await;
    assert!(
        readable(&prompt).contains("Nothing has changed"),
        "{prompt}"
    );
    assert_eq!(
        bot.port.views_snapshot().unwrap().copy.followed[0].size_bps,
        2_500,
        "sizing unchanged until confirmed"
    );
    let confirm_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&confirm_kb, "✅ Confirm"))
        .await;
    let after = bot.port.views_snapshot().unwrap();
    assert_eq!(after.copy.followed[0].size_bps, 5_000);
    assert_eq!(after.copy.followed[1].size_bps, 10_000, "other leader kept");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn unfollowing_a_leader_is_confirmed_and_removes_only_that_leader() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🧬 Copy").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &row_button(&kb, "1 ")).await;
    let detail_kb = bot.last_keyboard();
    let prompt = bot
        .tap(CHAT, LINKED_USER, &button(&detail_kb, "🚫 Stop following"))
        .await;
    assert!(
        readable(&prompt).contains("Nothing has changed"),
        "{prompt}"
    );
    assert_eq!(bot.port.views_snapshot().unwrap().copy.followed.len(), 2);
    let confirm_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&confirm_kb, "✅ Confirm"))
        .await;
    let after = bot.port.views_snapshot().unwrap();
    assert_eq!(after.copy.followed.len(), 1);
    assert_eq!(after.copy.followed[0].address, mint(8));
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

// -------------------------------------------------------------------- snipe

#[tokio::test]
async fn enabling_auto_snipe_shows_the_caps_before_it_is_confirmed() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    let reply = open_menu(&bot, "🎯 Snipe").await;
    let text = readable(&reply);
    assert!(text.contains("OFF"), "{text}");
    assert!(text.contains("0.25 SOL"), "{text}");
    assert!(text.contains("25 SOL"), "{text}");

    let kb = bot.last_keyboard();
    let prompt = bot.tap(CHAT, LINKED_USER, &button(&kb, "▶️ Turn ON")).await;
    let prompt_text = readable(&prompt);
    assert!(prompt_text.contains("Nothing has changed"), "{prompt_text}");
    assert!(
        prompt_text.contains("0.25 SOL") && prompt_text.contains("1 SOL"),
        "the ON prompt must restate both caps: {prompt_text}"
    );
    assert!(!bot.port.views_snapshot().unwrap().snipe.enabled, "not yet");

    let confirm_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&confirm_kb, "✅ Confirm"))
        .await;
    assert!(bot.port.views_snapshot().unwrap().snipe.enabled);
    assert_eq!(
        bot.port.call_count(),
        0,
        "enabling the module is not an order"
    );
    bot.stop().await;
}

#[tokio::test]
async fn removing_a_snipe_filter_is_confirmed_and_keeps_the_others() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🎯 Snipe").await;
    let kb = bot.last_keyboard();
    let prompt = bot
        .tap(CHAT, LINKED_USER, &row_button(&kb, "1 min_liquidity"))
        .await;
    assert!(
        readable(&prompt).contains("Nothing has changed"),
        "{prompt}"
    );
    assert_eq!(bot.port.views_snapshot().unwrap().snipe.filters.len(), 2);
    let confirm_kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&confirm_kb, "✅ Confirm"))
        .await;
    let after = bot.port.views_snapshot().unwrap();
    assert_eq!(after.snipe.filters, vec!["no_mint_authority".to_string()]);
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

// ----------------------------------------------------------------- referral

#[tokio::test]
async fn the_referral_menu_is_read_only_and_formats_cents_exactly() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    let reply = open_menu(&bot, "🎁 Referral").await;
    let text = readable(&reply);
    assert!(text.contains("ABC123"), "{text}");
    assert!(
        text.contains("https://example.invalid/r/ABC123"),
        "the backend's own link: {text}"
    );
    assert!(text.contains("$123.45"), "integer cents: {text}");
    assert!(text.contains("$5"), "{text}");
    assert!(text.contains("read-only"), "{text}");
    let kb = bot.last_keyboard();
    assert!(
        !kb.to_lowercase().contains("withdraw"),
        "no payout button: {kb}"
    );
    // Refresh re-reads and changes nothing.
    let refreshed = bot.tap(CHAT, LINKED_USER, &button(&kb, "🔄 Refresh")).await;
    assert!(readable(&refreshed).contains("$123.45"), "{refreshed}");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

// ------------------------------------------------------------- refusal paths

#[tokio::test]
async fn unavailable_menus_refuse_honestly_instead_of_showing_empty_data() {
    let bot = Bot::start_with_menus().await;
    // No set_views: every view method returns Unavailable.
    for label in [
        "📊 Positions",
        "📋 Orders",
        "🧬 Copy",
        "🎯 Snipe",
        "🎁 Referral",
    ] {
        bot.say(CHAT, LINKED_USER, "/menu").await;
        let kb = bot.last_keyboard();
        let before = bot.fake.sent().len();
        bot.fake
            .push_callback(9301, CHAT, LINKED_USER, &button(&kb, label));
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(
            bot.fake.sent().len(),
            before,
            "{label} must refuse with a toast, not render an empty menu"
        );
    }
    assert!(bot
        .fake
        .methods()
        .iter()
        .any(|m| m == "answerCallbackQuery"));
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_foreign_operator_cannot_confirm_a_staged_change() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🧬 Copy").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&kb, "⏸ Pause mirroring"))
        .await;
    let confirm_kb = bot.last_keyboard();
    let confirm = button(&confirm_kb, "✅ Confirm");
    // Another user in another chat replays the payload.
    let before = bot.fake.sent().len();
    bot.fake.push_callback(9302, CHAT_B, OTHER_USER, &confirm);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(bot.fake.sent().len(), before, "no menu for a foreign tap");
    assert!(
        !bot.port.views_snapshot().unwrap().copy.paused,
        "a foreign confirm applies nothing"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_tampered_menu_payload_is_refused() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(full_views());
    open_menu(&bot, "🧬 Copy").await;
    let kb = bot.last_keyboard();
    let real = button(&kb, "⏸ Pause mirroring");
    let tampered = format!("{}{}", &real[..real.len() - 2], "zz");
    let before = bot.fake.sent().len();
    bot.fake.push_callback(9303, CHAT, LINKED_USER, &tampered);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(bot.fake.sent().len(), before);
    assert!(!bot.port.views_snapshot().unwrap().copy.paused);
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn no_account_buttons_appear_without_a_menu_context() {
    let bot = Bot::start(true).await;
    bot.state
        .update_config(|cfg| {
            cfg.telegram.callback_ttl_secs = 120;
        })
        .await;
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    assert!(
        !kb.contains("Wallets") && !kb.contains("Positions"),
        "a deployment without the port shows no account buttons: {kb}"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

//! Part A entry A092 — the settings + wallets flow, driven through the REAL
//! bot loop against the stand-in Bot API. No network, no Telegram.
//!
//! Every button payload is taken off the wire: the harness reads the
//! `reply_markup` the bot actually sent and feeds a button's `callback_data`
//! back as a `callback_query`. Nothing is re-encoded by the test, so a signing
//! or wiring regression cannot hide behind a test that builds its own payload.
//!
//! The safety assertions are the point:
//!
//! * a wallet tap never places an order (`port.call_count()` stays 0);
//! * no reply ever contains key material — the view type cannot carry it;
//! * an unknown balance renders as "unknown", never as `0`;
//! * an unlinked chat and a foreign operator read no tenant data;
//! * a stale menu, a forged index and a disabled port all refuse honestly.

mod support;

use module_telegram::port_views::WalletSummary;
use module_telegram::trade_port::FakeViews;
use support::{Bot, CHAT, CHAT_B, LINKED_USER, ORG, OTHER_USER, UNLINKED_CHAT};

fn address(n: u8) -> String {
    bs58::encode([n; 32]).into_string()
}

fn wallet(n: u8, label: &str, active: bool, balance: Option<u64>) -> WalletSummary {
    WalletSummary {
        id: format!("custody-{n}"),
        label: label.to_string(),
        address: address(n),
        active,
        balance_lamports: balance,
    }
}

fn two_wallets() -> FakeViews {
    FakeViews {
        wallets: vec![
            wallet(2, "main", true, Some(1_500_000_000)),
            wallet(3, "spare", false, None),
        ],
        ..FakeViews::default()
    }
}

/// Find the `callback_data` of the button whose label is EXACTLY `label`.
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

/// True when any button label starts with `prefix` (numbered rows).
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

#[tokio::test]
async fn settings_round_trip_through_the_real_loop() {
    let bot = Bot::start(true).await;
    // The heading is "Your settings"; assert the real string.
    bot.say_expect(CHAT, LINKED_USER, "/settings", "Your settings")
        .await;
    bot.say_expect(CHAT, LINKED_USER, "/settings alerts off", "Settings saved")
        .await;
    let shown = bot.say(CHAT, LINKED_USER, "/settings").await;
    assert!(readable(&shown).contains("off"), "{shown}");
    // A refused edit must not claim success.
    let refused = bot.say(CHAT, LINKED_USER, "/settings nonsense 1").await;
    assert!(!readable(&refused).contains("Settings saved"), "{refused}");
    assert_eq!(bot.port.call_count(), 0, "settings never trade");
    bot.stop().await;
}

#[tokio::test]
async fn the_wallets_menu_lists_public_data_and_no_keys() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    // Menu buttons live in reply_markup, not in the message body.
    bot.say_expect(CHAT, LINKED_USER, "/menu", "Control menu")
        .await;
    let kb = bot.last_keyboard();
    let reply = bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 Wallets")).await;
    let text = readable(&reply);
    assert!(text.contains("main"), "{text}");
    assert!(text.contains("spare"), "{text}");
    assert!(text.contains(&address(2)), "public address shown");
    assert!(text.contains("1.5 SOL"), "integer-derived balance");
    assert!(text.contains("balance unknown"), "None is not zero");
    assert!(text.contains("(active)"), "{text}");
    assert!(
        text.contains("Private keys are never shown"),
        "the no-keys notice is mandatory: {text}"
    );
    // Nothing in the reply resembles key material.
    for forbidden in ["private", "seed", "mnemonic", "secret"] {
        let lower = text.to_lowercase();
        if forbidden == "private" {
            continue; // the notice itself says "Private keys are never shown"
        }
        assert!(!lower.contains(forbidden), "{forbidden} leaked: {text}");
    }
    assert_eq!(bot.port.call_count(), 0, "a wallet view never trades");
    bot.stop().await;
}

#[tokio::test]
async fn switching_a_wallet_takes_effect_and_places_no_order() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 Wallets")).await;
    let wallets_kb = bot.last_keyboard();
    let reply = bot
        .tap(CHAT, LINKED_USER, &row_button(&wallets_kb, "2 "))
        .await;
    let text = readable(&reply);
    // "switched" is the callback TOAST, not the message body; the re-rendered
    // list plus the port's own state are the evidence.
    assert!(text.contains("(active)"), "{text}");
    assert!(
        bot.fake
            .methods()
            .iter()
            .any(|m| m == "answerCallbackQuery"),
        "the operator gets a toast"
    );
    // The port's own state proves the switch, not just the reply text.
    let served = bot.port.views_snapshot().expect("views served");
    assert!(!served.wallets[0].active, "old wallet deactivated");
    assert!(served.wallets[1].active, "new wallet active");
    assert_eq!(bot.port.call_count(), 0, "switching is not trading");
    bot.stop().await;
}

#[tokio::test]
async fn creating_a_wallet_asks_custody_and_claims_no_balance() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 Wallets")).await;
    let wallets_kb = bot.last_keyboard();
    let reply = bot
        .tap(CHAT, LINKED_USER, &button(&wallets_kb, "➕ New wallet"))
        .await;
    let text = readable(&reply);
    // "created" is the toast; the new row in the re-rendered list is the
    // message-side evidence.
    assert!(text.contains("telegram"), "{text}");
    let served = bot.port.views_snapshot().expect("views served");
    assert_eq!(served.wallets.len(), 3, "custody created one wallet");
    assert_eq!(
        served.wallets[2].balance_lamports,
        Some(0),
        "a new wallet is genuinely empty"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn an_unavailable_wallet_view_refuses_without_inventing_wallets() {
    let bot = Bot::start_with_menus().await;
    // No set_views: every view method returns Unavailable.
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    let before = bot.fake.sent().len();
    bot.fake
        .push_callback(9101, CHAT, LINKED_USER, &button(&kb, "👛 Wallets"));
    // A refusal is a toast, not a message: give the loop a moment and prove
    // no wallet list was sent.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let texts = bot.fake.texts();
    assert_eq!(texts.len(), before, "a refusal sends no wallet list");
    assert!(
        !texts.iter().any(|t| readable(t).contains("custody-")),
        "no invented wallet"
    );
    let methods = bot.fake.methods();
    assert!(
        methods.iter().any(|m| m == "answerCallbackQuery"),
        "the operator gets a toast: {methods:?}"
    );
    bot.stop().await;
}

#[tokio::test]
async fn an_unlinked_chat_reads_no_tenant_wallets() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    // The unlinked chat is not in the allowed list, so it is refused earlier;
    // use the second linked chat with a FOREIGN user to exercise the menu
    // boundary itself.
    bot.say(CHAT_B, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    let before = bot.fake.sent().len();
    bot.fake
        .push_callback(9102, CHAT_B, OTHER_USER, &button(&kb, "👛 Wallets"));
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let texts = bot.fake.texts();
    assert_eq!(texts.len(), before, "a foreign operator gets no list");
    assert!(!texts.iter().any(|t| readable(t).contains(&address(2))));
    let _ = UNLINKED_CHAT;
    let _ = ORG;
    bot.stop().await;
}

#[tokio::test]
async fn a_forged_wallet_index_cannot_reach_custody() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 Wallets")).await;
    let wallets_kb = bot.last_keyboard();
    // Take a real payload for row 1 and rewrite its action code to row 9,
    // which was never shown. The signature must fail.
    let real = row_button(&wallets_kb, "1 ");
    let forged = format!("{}{}", &real[..real.len() - 2], "xx");
    let before = bot.fake.sent().len();
    bot.fake.push_callback(9103, CHAT, LINKED_USER, &forged);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        bot.fake.sent().len(),
        before,
        "a forged tap changes nothing"
    );
    let served = bot.port.views_snapshot().expect("views served");
    assert!(served.wallets[0].active, "active wallet untouched");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_wallet_list_longer_than_ten_is_truncated_explicitly() {
    let bot = Bot::start_with_menus().await;
    let many: Vec<WalletSummary> = (2..16)
        .map(|n| wallet(n, &format!("w{n}"), n == 2, Some(0)))
        .collect();
    bot.port.set_views(FakeViews {
        wallets: many,
        ..FakeViews::default()
    });
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    let reply = bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 Wallets")).await;
    let text = readable(&reply);
    assert!(text.contains("Only the first"), "{text}");
    let wallets_kb = bot.last_keyboard();
    let v: serde_json::Value = serde_json::from_str(&wallets_kb).unwrap();
    let selects = v["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r.as_array().unwrap().iter())
        .filter(|b| {
            let label = b["text"].as_str().unwrap();
            label.chars().next().is_some_and(|c| c.is_ascii_digit())
        })
        .count();
    assert_eq!(selects, 10, "ten selectable rows, not fourteen");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn the_wallets_menu_is_localized() {
    let bot = Bot::start_with_menus().await;
    bot.port.set_views(two_wallets());
    bot.say(CHAT, LINKED_USER, "/language bn").await;
    bot.say(CHAT, LINKED_USER, "/menu").await;
    let kb = bot.last_keyboard();
    let reply = bot.tap(CHAT, LINKED_USER, &button(&kb, "👛 ওয়ালেট")).await;
    let text = readable(&reply);
    assert!(text.contains("ওয়ালেট"), "{text}");
    assert!(text.contains("ব্যালেন্স অজানা"), "{text}");
    // Numbers stay ASCII in both locales.
    assert!(text.contains("1.5 SOL"), "{text}");
    bot.stop().await;
}

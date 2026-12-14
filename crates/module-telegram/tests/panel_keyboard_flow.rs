//! Part A entry A091 — the inline-keyboard flow, driven through the REAL bot
//! loop with REAL button payloads taken off the wire.
//!
//! The harness reads the `reply_markup` the bot actually sent, extracts a
//! preset button's `callback_data`, and feeds it back as a `callback_query`
//! update. Nothing is re-encoded by the test, so a signing or wiring
//! regression cannot hide behind a test that builds its own payload.
//!
//! The central assertion is the safety one: a preset tap produces console
//! command TEXT and leaves `port.call_count()` at 0. Money still moves only
//! through consent + the signed confirmation protocol.

mod support;

use support::{Bot, CHAT, CHAT_B, LINKED_USER, OTHER_USER};

fn mint() -> String {
    bs58::encode([2u8; 32]).into_string()
}

async fn panel_bot() -> Bot {
    let bot = Bot::start(true).await;
    bot.state
        .update_config(|cfg| {
            cfg.telegram.panel_enabled = true;
            cfg.telegram.callback_ttl_secs = 120;
            cfg.telegram.callback_rate_limit_per_min = 60;
        })
        .await;
    bot
}

/// Find the `callback_data` of the button whose label is EXACTLY `label`.
/// Exact matching matters: "1 SOL" is a substring of "0.1 SOL", and a harness
/// that tapped the wrong button would prove the wrong thing.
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

/// True when a message carries a REAL console command for `mint` (the card's
/// generic `/buy <mint> <sol>` hint does not count).
fn has_command(texts: &[String], mint: &str) -> bool {
    texts.iter().any(|t| {
        let r = support::unescape(t);
        r.contains(&format!("/buy {mint}")) || r.contains(&format!("/sell {mint}"))
    })
}

#[tokio::test]
async fn tapping_a_buy_preset_returns_console_text_and_executes_nothing() {
    let bot = panel_bot().await;
    let m = mint();
    bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    let kb = bot.fake.keyboards().pop().expect("keyboard on the wire");
    let data = button(&kb, "Buy 0.1 SOL");
    let expected = format!("/buy {m} 0.1");

    bot.fake.push_callback(9001, CHAT, LINKED_USER, &data);
    let texts = bot
        .fake
        .wait_for_text(&expected, std::time::Duration::from_secs(5))
        .await;
    let reply = texts
        .iter()
        .find(|t| support::unescape(t).contains(&expected))
        .cloned()
        .expect("preset reply");
    let readable = support::unescape(&reply);
    assert!(
        readable.contains(&expected),
        "exact console command expected: {readable}"
    );
    assert!(
        readable.contains("Nothing was executed"),
        "must state that nothing ran: {readable}"
    );
    assert!(readable.contains("/confirm"), "{readable}");
    assert_eq!(
        bot.port.call_count(),
        0,
        "a preset tap must never reach the trade port"
    );
    assert_eq!(bot.port.accepted_order_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn sell_presets_and_custom_buttons_resolve_to_the_right_commands() {
    let bot = panel_bot().await;
    let m = mint();
    bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    let kb = bot.fake.keyboards().pop().unwrap();

    for (label, expected) in [
        ("Sell 25%", format!("/sell {m} 25")),
        ("Sell 50%", format!("/sell {m} 50")),
        ("Sell 100%", format!("/sell {m} 100")),
        ("Buy 0.5 SOL", format!("/buy {m} 0.5")),
        ("Buy 1 SOL", format!("/buy {m} 1")),
    ] {
        let data = button(&kb, label);
        bot.fake
            .push_callback(9100 + label.len() as i64, CHAT, LINKED_USER, &data);
        let texts = bot
            .fake
            .wait_for_text(&expected, std::time::Duration::from_secs(5))
            .await;
        assert!(
            texts
                .iter()
                .any(|t| support::unescape(t).contains(&expected)),
            "{label} ⇒ {expected}"
        );
    }
    // The custom buttons show usage, not an amount.
    let custom = button(&kb, "Buy X SOL");
    bot.fake.push_callback(9200, CHAT, LINKED_USER, &custom);
    bot.fake
        .wait_for_text("<SOL>", std::time::Duration::from_secs(5))
        .await;
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn another_operator_cannot_tap_someone_elses_card() {
    let bot = panel_bot().await;
    let m = mint();
    bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    let kb = bot.fake.keyboards().pop().unwrap();
    let data = button(&kb, "Buy 1 SOL");

    // Same chat, different user: the context is per (chat, user).
    bot.fake.push_callback(9301, CHAT, OTHER_USER, &data);
    // Different chat, same user: also a different context.
    bot.fake.push_callback(9302, CHAT_B, LINKED_USER, &data);
    // A refusal is a toast (answerCallbackQuery), not a message, so wait for
    // the taps to be answered rather than for a message count.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let texts = bot.fake.texts();
    assert!(
        !has_command(&texts, &m),
        "a foreign tap must not produce a command: {texts:?}"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_forged_payload_is_refused_and_never_produces_a_command() {
    let bot = panel_bot().await;
    let m = mint();
    bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    let kb = bot.fake.keyboards().pop().unwrap();
    let data = button(&kb, "Buy 1 SOL");
    // Flip the last signature character: same shape, wrong signature.
    let mut forged = data.clone();
    let last = forged.pop().unwrap();
    forged.push(if last == '0' { '1' } else { '0' });
    assert_ne!(forged, data);

    let sent_before = bot.fake.sent().len();
    bot.fake.push_callback(9401, CHAT, LINKED_USER, &forged);
    // The bot answers the tap with a toast; it must not send a command.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let texts: Vec<String> = bot.fake.sent()[sent_before..]
        .iter()
        .map(|m| support::unescape(&m.text))
        .collect();
    assert!(
        !texts.iter().any(|t| t.contains(&format!("/buy {m}"))),
        "forged tap produced a command: {texts:?}"
    );
    assert!(
        bot.fake
            .methods()
            .contains(&"answerCallbackQuery".to_string()),
        "the tap must still be answered so the client stops spinning"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_tap_without_a_card_is_refused() {
    let bot = panel_bot().await;
    let m = mint();
    // Produce a keyboard in one chat, then tap it from a chat that never
    // opened a panel — the signature verifies but the context is absent.
    bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    let kb = bot.fake.keyboards().pop().unwrap();
    let data = button(&kb, "Buy 0.5 SOL");
    bot.fake.push_callback(9501, CHAT_B, LINKED_USER, &data);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !has_command(&bot.fake.texts(), &m),
        "no context ⇒ no command"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

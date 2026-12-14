//! Part A entry A090 — the paste-CA flow, driven through the REAL bot loop.
//!
//! This is not a unit test of the parser (those live in `panel::paste_ca`).
//! It starts `TelegramBot::run` against the stand-in Bot API, sends `/panel`
//! messages exactly as an operator would, and asserts on what came back on
//! the wire: the card, the keyboard, and the typed refusals.
//!
//! It also asserts the safety property that matters: pasting a link never
//! reaches the trade port. `port.call_count()` must stay 0 throughout.

mod support;

use support::{Bot, CHAT, LINKED_USER};

fn mint() -> String {
    bs58::encode([2u8; 32]).into_string()
}

/// A bot with the panel enabled. The shared `Bot::start` helper leaves the
/// panel off (its default), so this harness turns it on the same way a
/// deployment would: through config, before the loop starts.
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

#[tokio::test]
async fn a_bare_mint_renders_the_card_with_presets_and_honest_unknowns() {
    let bot = panel_bot().await;
    let m = mint();
    let reply = bot.say(CHAT, LINKED_USER, &format!("/panel {m}")).await;
    assert!(reply.contains(&m), "card must show the mint: {reply}");
    assert!(
        reply.contains("Market data unavailable"),
        "no source attached ⇒ honesty notice: {reply}"
    );
    assert!(reply.contains("Position: unknown"), "{reply}");
    assert!(reply.contains("Gates: unknown"), "{reply}");
    let keyboards = bot.fake.keyboards();
    assert_eq!(keyboards.len(), 1, "one card ⇒ one keyboard");
    let kb: serde_json::Value = serde_json::from_str(&keyboards[0]).unwrap();
    let rows = kb["inline_keyboard"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "buy row, sell row, custom row, back");
    assert_eq!(bot.port.call_count(), 0, "a panel must never trade");
    bot.stop().await;
}

#[tokio::test]
async fn pump_fun_and_solscan_token_links_resolve_to_the_same_card() {
    let bot = panel_bot().await;
    let m = mint();
    for url in [
        format!("https://pump.fun/coin/{m}"),
        format!("https://pump.fun/{m}"),
        format!("https://solscan.io/token/{m}"),
        format!("https://www.pump.fun/coin/{m}?utm_source=share"),
    ] {
        let reply = bot.say(CHAT, LINKED_USER, &format!("/panel {url}")).await;
        assert!(reply.contains(&m), "{url} ⇒ {reply}");
        assert!(
            !reply.contains("Unsupported"),
            "{url} must be accepted: {reply}"
        );
    }
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_dexscreener_chart_link_is_refused_because_it_is_a_pair_address() {
    let bot = panel_bot().await;
    let m = mint();
    let before = bot.fake.keyboards().len();
    let reply = bot
        .say(
            CHAT,
            LINKED_USER,
            &format!("/panel https://dexscreener.com/solana/{m}"),
        )
        .await;
    assert!(reply.contains("PAIR"), "must explain why: {reply}");
    assert!(reply.contains("mint"), "{reply}");
    assert!(
        !reply.contains(&m),
        "a refused paste must not echo a tradeable card: {reply}"
    );
    assert_eq!(
        bot.fake.keyboards().len(),
        before,
        "a refusal must carry no presets"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn ambiguous_and_lookalike_pastes_are_refused_with_a_reason() {
    let bot = panel_bot().await;
    let m = mint();
    let cases = [
        (format!("https://solscan.io/account/{m}"), "may be a wallet"),
        (
            format!("https://pump.fun.attacker.tld/coin/{m}"),
            "Unsupported site",
        ),
        (format!("https://evil.tld/coin/{m}"), "Unsupported site"),
        (
            format!("https://pump.fun/coin/{m}/extra"),
            "Unsupported page",
        ),
        (format!("{m} {m}"), "exactly one"),
        (
            "https://pump.fun/coin/not-a-mint".into(),
            "not a valid Solana mint",
        ),
    ];
    for (paste, needle) in cases {
        let reply = bot.say(CHAT, LINKED_USER, &format!("/panel {paste}")).await;
        assert!(reply.contains(needle), "{paste} ⇒ {reply}");
    }
    assert_eq!(bot.port.call_count(), 0, "no refusal may trade");
    bot.stop().await;
}

#[tokio::test]
async fn a_disabled_panel_refuses_even_a_valid_paste() {
    let bot = Bot::start(true).await;
    bot.state
        .update_config(|cfg| cfg.telegram.panel_enabled = false)
        .await;
    let reply = bot
        .say(CHAT, LINKED_USER, &format!("/panel {}", mint()))
        .await;
    assert!(reply.contains("disabled"), "{reply}");
    assert!(bot.fake.keyboards().is_empty());
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

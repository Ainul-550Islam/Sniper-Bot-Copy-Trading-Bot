//! Part A entry A075 — free text (a bare mint or a token-page link) opens the
//! token panel, driven through the REAL bot loop.
//!
//! The safety property under test is that this convenience adds **no** money
//! path and takes **nothing** away from the existing dispatcher:
//!
//! * a paste renders a card and places no order (`port.call_count()` == 0);
//! * every `/command` keeps its exact meaning, including `/buy`, `/confirm`
//!   and `/kill` — the consent flow is untouched;
//! * ordinary chat still produces the usual "Unknown command" reply;
//! * a refused paste (a DexScreener pair, a Solscan account, a hostile scheme)
//!   is explained, never silently treated as a mint;
//! * with `panel_enabled = false` a paste does not open a card.

mod support;

use support::{Bot, CHAT, LINKED_USER};

fn mint() -> String {
    bs58::encode([2u8; 32]).into_string()
}

async fn paste_bot() -> Bot {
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

fn readable(text: &str) -> String {
    support::unescape(text)
}

#[tokio::test]
async fn a_bare_mint_opens_the_card_without_a_command() {
    let bot = paste_bot().await;
    let m = mint();
    let reply = bot.say(CHAT, LINKED_USER, &m).await;
    let text = readable(&reply);
    assert!(text.contains(&m), "the card names the mint: {text}");
    assert!(
        !text.contains("Unknown command"),
        "a paste is not an unknown command: {text}"
    );
    assert_eq!(bot.port.call_count(), 0, "a paste never trades");
    bot.stop().await;
}

#[tokio::test]
async fn a_pump_fun_link_opens_the_same_card() {
    let bot = paste_bot().await;
    let m = mint();
    let reply = bot
        .say(CHAT, LINKED_USER, &format!("https://pump.fun/coin/{m}"))
        .await;
    let text = readable(&reply);
    assert!(text.contains(&m), "{text}");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_solscan_token_link_opens_the_card_but_an_account_link_is_refused() {
    let bot = paste_bot().await;
    let m = mint();
    let ok = bot
        .say(CHAT, LINKED_USER, &format!("https://solscan.io/token/{m}"))
        .await;
    assert!(readable(&ok).contains(&m), "{ok}");

    let refused = bot
        .say(
            CHAT,
            LINKED_USER,
            &format!("https://solscan.io/account/{m}"),
        )
        .await;
    let text = readable(&refused);
    assert!(
        text.to_lowercase().contains("account") || text.to_lowercase().contains("ambiguous"),
        "an account page must be explained, not charted: {text}"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_dexscreener_pair_link_is_refused_with_an_explanation() {
    let bot = paste_bot().await;
    let reply = bot
        .say(
            CHAT,
            LINKED_USER,
            "https://dexscreener.com/solana/9x9x9x9x9x9x9x9x9x9x9x9x9x9x9x9x",
        )
        .await;
    let text = readable(&reply);
    assert!(
        text.to_lowercase().contains("pair"),
        "a pair address is not a mint: {text}"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn ordinary_chat_is_still_an_unknown_command() {
    let bot = paste_bot().await;
    // NOTE: "buy the dip" is NOT ordinary chat — the pre-existing parser
    // accepts a bare `buy` token as a trade command. It is asserted separately
    // below so this batch cannot be blamed for changing that behaviour.
    for text in ["hello", "gm", "what is the price?", "wen moon"] {
        let reply = bot.say(CHAT, LINKED_USER, text).await;
        assert!(
            readable(&reply).contains("Unknown command"),
            "{text:?} should reach the normal dispatcher: {reply}"
        );
    }
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_bare_buy_sentence_still_reaches_the_consent_gate() {
    let bot = paste_bot().await;
    // Pre-existing behaviour: the console parses a bare `buy` token. The
    // free-text paste path must not steal it, and the consent gate must still
    // be the thing that answers.
    let reply = bot.say(CHAT, LINKED_USER, "buy the dip").await;
    let text = readable(&reply);
    assert!(
        text.contains("consent") || text.contains("Consent"),
        "the consent gate still owns a bare buy: {text}"
    );
    assert_eq!(bot.port.call_count(), 0, "still nothing executed");
    bot.stop().await;
}

#[tokio::test]
async fn a_sentence_containing_a_mint_is_not_a_paste() {
    let bot = paste_bot().await;
    let m = mint();
    let reply = bot
        .say(CHAT, LINKED_USER, &format!("please check {m} for me"))
        .await;
    assert!(
        readable(&reply).contains("Unknown command"),
        "a sentence is not a paste: {reply}"
    );
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn every_command_keeps_its_meaning_including_the_consent_flow() {
    let bot = paste_bot().await;
    let m = mint();
    // A buy command carrying a mint must still go to the console, not the panel.
    let reply = bot
        .say(CHAT, LINKED_USER, &format!("/buy {m} 0.05 100"))
        .await;
    let text = readable(&reply);
    assert!(
        text.contains("consent") || text.contains("Consent"),
        "the consent gate still answers /buy: {text}"
    );
    // The panel is not rendered for a command.
    assert!(
        !text.contains("Buy 0.1 SOL"),
        "no preset keyboard for a command: {text}"
    );

    // /kill and /status keep their own replies.
    let status = bot.say(CHAT, LINKED_USER, "/status").await;
    assert!(!readable(&status).contains("Unknown command"), "{status}");
    let panel = bot.say(CHAT, LINKED_USER, "/panel").await;
    assert!(readable(&panel).contains("/panel"), "usage: {panel}");
    assert_eq!(
        bot.port.call_count(),
        0,
        "nothing executed without consent + confirm"
    );
    bot.stop().await;
}

#[tokio::test]
async fn a_paste_with_the_panel_disabled_does_not_open_a_card() {
    let bot = Bot::start(true).await;
    bot.state
        .update_config(|cfg| {
            cfg.telegram.panel_enabled = false;
        })
        .await;
    let m = mint();
    let reply = bot.say(CHAT, LINKED_USER, &m).await;
    let text = readable(&reply);
    assert!(
        text.contains("disabled") || text.contains("Unknown command"),
        "a disabled panel must not render a card: {text}"
    );
    assert!(!text.contains("Buy 0.1 SOL"), "{text}");
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_hostile_scheme_is_never_opened() {
    let bot = paste_bot().await;
    for text in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://evil.tld/pump.fun/coin/abc",
    ] {
        let reply = bot.say(CHAT, LINKED_USER, text).await;
        assert!(
            !readable(&reply).contains("Buy 0.1 SOL"),
            "{text:?} must not render a card: {reply}"
        );
    }
    assert_eq!(bot.port.call_count(), 0);
    bot.stop().await;
}

#[tokio::test]
async fn a_pasted_card_still_only_produces_command_text() {
    let bot = paste_bot().await;
    let m = mint();
    bot.say(CHAT, LINKED_USER, &m).await;
    let kb = bot.last_keyboard();
    let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
    let mut data = None;
    for row in v["inline_keyboard"].as_array().unwrap() {
        for b in row.as_array().unwrap() {
            if b["text"].as_str().unwrap() == "Buy 0.1 SOL" {
                data = Some(b["callback_data"].as_str().unwrap().to_string());
            }
        }
    }
    let data = data.expect("a buy preset on the pasted card");
    let expected = format!("/buy {m} 0.1");
    bot.fake.push_callback(9401, CHAT, LINKED_USER, &data);
    let texts = bot
        .fake
        .wait_for_text(&expected, std::time::Duration::from_secs(5))
        .await;
    assert!(
        texts.iter().any(|t| readable(t).contains(&expected)),
        "the preset yields console TEXT: {texts:?}"
    );
    assert_eq!(
        bot.port.call_count(),
        0,
        "a preset tap still executes nothing"
    );
    bot.stop().await;
}

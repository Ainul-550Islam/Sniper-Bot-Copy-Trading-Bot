//! Live Polymarket CLOB order place+cancel round-trip (FUNDED collateral).
//! Part A batch 10.
//!
//! Env-gated honesty contract:
//!   * without `LIVE_POLYMARKET=1` → NOT_RUN;
//!   * with the opt-in but missing any required ref → EXTERNAL_REQUIRED (the
//!     orchestrator supplies only API key/secret, not the signing key, market
//!     token id, CLOB URL or exchange address, so this stays refused until an
//!     owner configures it);
//!   * `REQUIRE_LIVE_POLYMARKET=1` turns an absent environment into a hard
//!     failure;
//!   * only a real accepted order emits the `0x…` order id the orchestrator
//!     (`polymarket_order_roundtrip`) greps for.
//!
//! OWNER-ONLY. The live leg places a NON-MARKETABLE 1-cent limit order (price
//! 0.01, far from any market) and immediately cancels it — no fill is expected
//! or sought. No vendor URL or contract address is guessed: the CLOB URL and
//! exchange address are owner-supplied. NOT exercised against the live CLOB
//! here (NOT_RUN). A failed place/cancel is a FAILURE, never a synthetic id.
//!
//!   LIVE_POLYMARKET=1 POLYMARKET_API_KEY=… POLYMARKET_SECRET=… \
//!   POLYMARKET_PASSPHRASE=… POLYMARKET_PRIVATE_KEY=… POLYMARKET_TOKEN_ID=… \
//!   POLYMARKET_MAKER=0x… POLYMARKET_CLOB_URL=https://… POLYMARKET_EXCHANGE=0x… \
//!     cargo test -p sniper-suite --test live_polymarket_roundtrip -- --nocapture

use sniper_suite::ops::provider_contract::{ProviderCapability, ProviderContract, ProviderStatus};

use module_polymarket::auth::ApiKey;
use module_polymarket::clob::{build_signed_order, ClobClient};
use module_polymarket::orders::OrderParams;

fn opted_in() -> bool {
    std::env::var("LIVE_POLYMARKET").unwrap_or_default() == "1"
}
fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}
fn required() -> bool {
    std::env::var("REQUIRE_LIVE_POLYMARKET").unwrap_or_default() == "1"
}

const REQUIRED_REFS: &[&str] = &[
    "POLYMARKET_API_KEY",
    "POLYMARKET_SECRET",
    "POLYMARKET_PASSPHRASE",
    "POLYMARKET_PRIVATE_KEY",
    "POLYMARKET_TOKEN_ID",
    "POLYMARKET_MAKER",
    "POLYMARKET_CLOB_URL",
    "POLYMARKET_EXCHANGE",
];

fn contract() -> ProviderContract {
    ProviderContract::new(
        "polymarket_clob",
        ProviderCapability::SolanaRpc,
        REQUIRED_REFS.iter().map(|s| s.to_string()).collect(),
        "LIVE_POLYMARKET=1 POLYMARKET_API_KEY=… POLYMARKET_SECRET=… POLYMARKET_PRIVATE_KEY=… POLYMARKET_TOKEN_ID=… POLYMARKET_CLOB_URL=… POLYMARKET_EXCHANGE=… cargo test -p sniper-suite --test live_polymarket_roundtrip -- --nocapture",
        "order_id (0x…) of a placed then cancelled non-marketable 1-cent limit order",
    )
}

fn missing_refs() -> Vec<String> {
    REQUIRED_REFS
        .iter()
        .filter(|k| env_nonempty(k).is_none())
        .map(|s| s.to_string())
        .collect()
}

#[tokio::test]
async fn live_polymarket_roundtrip() {
    if !opted_in() {
        let c =
            contract().not_run("set LIVE_POLYMARKET=1 + the full Polymarket credential/market set");
        assert_eq!(c.status, ProviderStatus::NotRun);
        if required() {
            panic!("REQUIRE_LIVE_POLYMARKET=1 but LIVE_POLYMARKET!=1");
        }
        println!("NOT_RUN: live_polymarket_roundtrip {}", c.to_safe_json());
        return;
    }
    let missing = missing_refs();
    if !missing.is_empty() {
        let c = contract().external_required(format!(
            "LIVE_POLYMARKET=1 but missing: {}",
            missing.join(", ")
        ));
        assert_ne!(c.status, ProviderStatus::Pass);
        if required() {
            panic!(
                "REQUIRE_LIVE_POLYMARKET=1 but missing refs: {} — no local fallback",
                missing.join(", ")
            );
        }
        println!(
            "EXTERNAL_REQUIRED: live_polymarket_roundtrip {}",
            c.to_safe_json()
        );
        return;
    }

    // All refs present (checked above).
    let api_key = ApiKey {
        key: env_nonempty("POLYMARKET_API_KEY").unwrap(),
        secret: env_nonempty("POLYMARKET_SECRET").unwrap(),
        passphrase: env_nonempty("POLYMARKET_PASSPHRASE").unwrap(),
    };
    let maker = env_nonempty("POLYMARKET_MAKER").unwrap();
    let clob_url = env_nonempty("POLYMARKET_CLOB_URL").unwrap();
    let exchange = env_nonempty("POLYMARKET_EXCHANGE").unwrap();
    let token_id = env_nonempty("POLYMARKET_TOKEN_ID").unwrap();
    let chain_id: u64 = env_nonempty("POLYMARKET_CHAIN_ID")
        .and_then(|v| v.parse().ok())
        .unwrap_or(137);

    // Signing key from a 32-byte hex private key (never printed).
    let pk_hex = env_nonempty("POLYMARKET_PRIVATE_KEY").unwrap();
    let pk_hex = pk_hex.trim().trim_start_matches("0x");
    let pk_bytes = hex_decode(pk_hex).expect("POLYMARKET_PRIVATE_KEY must be 32-byte hex");
    let signing_key = k256::ecdsa::SigningKey::from_slice(&pk_bytes).expect("valid secp256k1 key");

    let client = ClobClient::new(clob_url, chain_id)
        .expect("clob client")
        .with_auth(maker.clone(), api_key);

    // Non-marketable 1-cent BUY limit; size is owner-supplied (default 5).
    let size: f64 = env_nonempty("POLYMARKET_ORDER_SIZE")
        .and_then(|v| v.parse().ok())
        .unwrap_or(5.0);
    let params = OrderParams {
        token_id: &token_id,
        is_buy: true,
        size,
        price: 0.01,
        tick_size: "0.01",
        neg_risk: false,
        chain_id,
        domain_version: "2",
        exchange_address: &exchange,
        neg_risk_exchange_address: &exchange,
        signature_type: 0,
        funder: None,
        expiration_timestamp: 0,
        created_at_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        builder_code: None,
    };
    let bundle = build_signed_order(&signing_key, &params).expect("sign order");
    let posted = client
        .post_order(&bundle, "GTC")
        .await
        .expect("place order");
    let order_id = posted
        .order_id
        .clone()
        .expect("the CLOB must return an order id for an accepted order");

    // Cancel immediately — the round-trip is place+cancel, never a fill.
    let _ = client.cancel_order(&order_id).await.expect("cancel order");

    let c = contract().pass(format!(
        "placed then cancelled non-marketable limit order id={order_id}"
    ));
    println!("order_id={order_id}");
    println!("PASSED: live_polymarket_roundtrip {}", c.to_safe_json());
}

/// Minimal hex decoder (avoids an extra dependency); refuses odd length / non-hex.
fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| format!("hex: {e}")))
        .collect()
}

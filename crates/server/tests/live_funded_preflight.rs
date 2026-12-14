//! Live Solana funded-wallet preflight (READ-ONLY). Part A batch 10.
//!
//! Env-gated honesty contract:
//!   * without `LIVE_SOLANA_FUNDED=1` → NOT_RUN;
//!   * with the opt-in but no `RPC_URL` / `SOLANA_KEYPAIR` → EXTERNAL_REQUIRED;
//!   * `REQUIRE_LIVE_SOLANA_FUNDED=1` turns an absent environment into a hard
//!     failure;
//!   * only a real probe emits the wallet-address attestation the orchestrator
//!     (`scripts/run-live-validation.sh`, category `solana_funded_preflight`)
//!     greps for.
//!
//! The live leg only reads `getBalance` + `getMinimumBalanceForRentExemption`.
//! It NEVER signs, NEVER sends a transaction, NEVER trades. The keypair is
//! parsed solely to derive the PUBLIC address; the secret is never printed.
//!
//!   LIVE_SOLANA_FUNDED=1 RPC_URL=<url> SOLANA_KEYPAIR=<keypair> \
//!     cargo test -p sniper-suite --test live_funded_preflight -- --nocapture

use sniper_suite::ops::provider_contract::{ProviderCapability, ProviderContract, ProviderStatus};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Signer;

fn opted_in() -> bool {
    std::env::var("LIVE_SOLANA_FUNDED").unwrap_or_default() == "1"
}
fn rpc_url() -> Option<String> {
    std::env::var("RPC_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}
fn keypair_present() -> bool {
    std::env::var("SOLANA_KEYPAIR")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}
fn required() -> bool {
    std::env::var("REQUIRE_LIVE_SOLANA_FUNDED").unwrap_or_default() == "1"
}

fn contract() -> ProviderContract {
    ProviderContract::new(
        "solana_rpc",
        ProviderCapability::FundedPreflight,
        vec!["RPC_URL".into(), "SOLANA_KEYPAIR".into()],
        "LIVE_SOLANA_FUNDED=1 RPC_URL=<url> SOLANA_KEYPAIR=<kp> cargo test -p sniper-suite --test live_funded_preflight -- --nocapture",
        "wallet address (public), balance_lamports, rent_exempt_lamports; read-only, never trades",
    )
}

/// Derive the PUBLIC address from `SOLANA_KEYPAIR` without ever exposing the
/// secret. Accepts the solana-keygen JSON byte array, a path to such a file,
/// or a base58-encoded 64-byte secret key.
fn pubkey_from_keypair_env() -> Result<Pubkey, String> {
    let raw = std::env::var("SOLANA_KEYPAIR").map_err(|_| "SOLANA_KEYPAIR unset")?;
    let trimmed = raw.trim();
    let bytes: Vec<u8> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|e| format!("keypair json: {e}"))?
    } else if std::path::Path::new(trimmed).exists() {
        let content = std::fs::read_to_string(trimmed).map_err(|e| format!("keypair file: {e}"))?;
        serde_json::from_str(content.trim()).map_err(|e| format!("keypair file json: {e}"))?
    } else {
        bs58::decode(trimmed)
            .into_vec()
            .map_err(|e| format!("keypair base58: {e}"))?
    };
    let kp = solana_sdk::signature::Keypair::try_from(&bytes[..])
        .map_err(|e| format!("keypair bytes: {e}"))?;
    Ok(kp.pubkey())
}

async fn rpc_u64(
    client: &reqwest::Client,
    url: &str,
    method: &str,
    params: serde_json::Value,
) -> Result<u64, String> {
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let resp = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("{method}: {e}"))?;
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("{method} decode: {e}"))?;
    if let Some(err) = v.get("error") {
        return Err(format!("{method} rpc error: {err}"));
    }
    // getBalance returns { value: <n> }; getMinimumBalanceForRentExemption returns <n>.
    let value = if v["result"].is_object() {
        &v["result"]["value"]
    } else {
        &v["result"]
    };
    value
        .as_u64()
        .ok_or_else(|| format!("{method}: unexpected result shape"))
}

#[tokio::test]
async fn live_funded_preflight() {
    if !opted_in() {
        let c = contract().not_run("set LIVE_SOLANA_FUNDED=1 + RPC_URL + funded SOLANA_KEYPAIR");
        assert_eq!(c.status, ProviderStatus::NotRun);
        if required() {
            panic!("REQUIRE_LIVE_SOLANA_FUNDED=1 but LIVE_SOLANA_FUNDED!=1");
        }
        println!("NOT_RUN: live_funded_preflight {}", c.to_safe_json());
        return;
    }
    let (Some(url), true) = (rpc_url(), keypair_present()) else {
        let c = contract()
            .external_required("LIVE_SOLANA_FUNDED=1 but RPC_URL or SOLANA_KEYPAIR is unset");
        assert_ne!(c.status, ProviderStatus::Pass);
        if required() {
            panic!(
                "REQUIRE_LIVE_SOLANA_FUNDED=1 but RPC_URL/SOLANA_KEYPAIR unset — no local fallback"
            );
        }
        println!(
            "EXTERNAL_REQUIRED: live_funded_preflight {}",
            c.to_safe_json()
        );
        return;
    };

    let pubkey = pubkey_from_keypair_env().expect("derive public address from keypair");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .expect("http client");

    let balance = rpc_u64(
        &client,
        &url,
        "getBalance",
        serde_json::json!([pubkey.to_string()]),
    )
    .await
    .expect("getBalance");
    let rent = rpc_u64(
        &client,
        &url,
        "getMinimumBalanceForRentExemption",
        serde_json::json!([0]),
    )
    .await
    .expect("getMinimumBalanceForRentExemption");

    let c = contract().pass(format!(
        "address={pubkey} balance_lamports={balance} rent_exempt_lamports={rent}; read-only preflight, no trade"
    ));
    // The orchestrator greps a base58 token (the public address) as attestation.
    println!("preflight_address={pubkey} balance_lamports={balance} rent_exempt_lamports={rent}");
    println!("PASSED: live_funded_preflight {}", c.to_safe_json());
}

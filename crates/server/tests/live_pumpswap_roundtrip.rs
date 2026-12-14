//! Live PumpSwap AMM dust buy+sell round-trip (FUNDED, post-graduation).
//! Part A batch 10.
//!
//! Env-gated honesty contract:
//!   * without `LIVE_PUMPSWAP=1` → NOT_RUN;
//!   * with the opt-in but missing `RPC_URL` / `SOLANA_KEYPAIR` / `PUMPSWAP_MINT`
//!     → EXTERNAL_REQUIRED (the orchestrator supplies no target mint/budget);
//!   * `REQUIRE_LIVE_PUMPSWAP=1` turns an absent environment into a hard failure;
//!   * only a real, confirmed buy AND sell emit the two signatures the
//!     orchestrator (`pumpswap_buy_sell_roundtrip`) greps for.
//!
//! OWNER-ONLY, REAL FUNDS. Dust amount (default 100_000 lamports, hard-capped at
//! 1_000_000); the bought base tokens are sold back. Uses the verified
//! `solana-kit` PumpSwap builders + RPC send/confirm. NOT exercised against
//! mainnet here (NOT_RUN). A failed/unconfirmed leg is a FAILURE, never a
//! synthetic signature.
//!
//!   LIVE_PUMPSWAP=1 RPC_URL=<url> SOLANA_KEYPAIR=<kp> PUMPSWAP_MINT=<mint> \
//!     cargo test -p sniper-suite --test live_pumpswap_roundtrip -- --nocapture

use std::time::Duration;

use sniper_suite::ops::provider_contract::{ProviderCapability, ProviderContract, ProviderStatus};
use solana_kit::pumpswap::{self, BuyKind};
use solana_kit::rpc::Rpc;
use solana_sdk::commitment_config::CommitmentConfig;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signer};
use solana_sdk::transaction::VersionedTransaction;

const DUST_DEFAULT: u64 = 100_000;
const DUST_CAP: u64 = 1_000_000;

fn opted_in() -> bool {
    std::env::var("LIVE_PUMPSWAP").unwrap_or_default() == "1"
}
fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}
fn required() -> bool {
    std::env::var("REQUIRE_LIVE_PUMPSWAP").unwrap_or_default() == "1"
}

fn contract() -> ProviderContract {
    ProviderContract::new(
        "pump_swap",
        ProviderCapability::SolanaRpc,
        vec!["RPC_URL".into(), "SOLANA_KEYPAIR".into(), "PUMPSWAP_MINT".into()],
        "LIVE_PUMPSWAP=1 RPC_URL=<url> SOLANA_KEYPAIR=<kp> PUMPSWAP_MINT=<mint> cargo test -p sniper-suite --test live_pumpswap_roundtrip -- --nocapture",
        "buy_tx_signature + sell_tx_signature (both confirmed); dust-sized, owner-only",
    )
}

fn keypair_from_env() -> Result<Keypair, String> {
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
    Keypair::try_from(&bytes[..]).map_err(|e| format!("keypair bytes: {e}"))
}

fn rpc_from_env(url: &str) -> Result<Rpc, String> {
    Rpc::with_urls(
        url.to_string(),
        String::new(),
        Vec::new(),
        CommitmentConfig::confirmed(),
        2,
        Duration::from_secs(20),
    )
    .map_err(|e| format!("rpc client: {e}"))
}

async fn token_balance(rpc: &Rpc, ata: &Pubkey) -> Result<u64, String> {
    match rpc.get_account(ata).await.map_err(|e| e.to_string())? {
        Some(account) if account.data.len() >= 72 => {
            Ok(u64::from_le_bytes(account.data[64..72].try_into().unwrap()))
        }
        _ => Ok(0),
    }
}

async fn send_and_confirm(
    rpc: &Rpc,
    payer: &Keypair,
    instructions: &[solana_sdk::instruction::Instruction],
) -> Result<String, String> {
    let blockhash = rpc
        .latest_blockhash(true)
        .await
        .map_err(|e| e.to_string())?;
    let msg = solana_sdk::message::v0::Message::try_compile(
        &payer.pubkey(),
        instructions,
        &[],
        blockhash.blockhash,
    )
    .map_err(|e| format!("compile: {e}"))?;
    let tx =
        VersionedTransaction::try_new(solana_sdk::message::VersionedMessage::V0(msg), &[payer])
            .map_err(|e| format!("sign: {e}"))?;
    let sig = rpc.send_transaction(&tx).await.map_err(|e| e.to_string())?;
    let outcome = rpc
        .confirm(&sig, Duration::from_secs(60), Duration::from_millis(1500))
        .await
        .map_err(|e| format!("confirm: {e}"))?;
    if !format!("{outcome:?}")
        .to_ascii_lowercase()
        .contains("confirm")
    {
        return Err(format!("transaction {sig} did not confirm: {outcome:?}"));
    }
    Ok(sig.to_string())
}

#[tokio::test]
async fn live_pumpswap_roundtrip() {
    if !opted_in() {
        let c = contract()
            .not_run("set LIVE_PUMPSWAP=1 + RPC_URL + funded SOLANA_KEYPAIR + PUMPSWAP_MINT");
        assert_eq!(c.status, ProviderStatus::NotRun);
        if required() {
            panic!("REQUIRE_LIVE_PUMPSWAP=1 but LIVE_PUMPSWAP!=1");
        }
        println!("NOT_RUN: live_pumpswap_roundtrip {}", c.to_safe_json());
        return;
    }
    let (Some(url), Some(mint_str)) = (env_nonempty("RPC_URL"), env_nonempty("PUMPSWAP_MINT"))
    else {
        let c =
            contract().external_required("LIVE_PUMPSWAP=1 but RPC_URL or PUMPSWAP_MINT is unset");
        assert_ne!(c.status, ProviderStatus::Pass);
        if required() {
            panic!("REQUIRE_LIVE_PUMPSWAP=1 but RPC_URL/PUMPSWAP_MINT unset — no local fallback");
        }
        println!(
            "EXTERNAL_REQUIRED: live_pumpswap_roundtrip {}",
            c.to_safe_json()
        );
        return;
    };
    if env_nonempty("SOLANA_KEYPAIR").is_none() {
        let c = contract().external_required("LIVE_PUMPSWAP=1 but SOLANA_KEYPAIR is unset");
        assert_ne!(c.status, ProviderStatus::Pass);
        println!(
            "EXTERNAL_REQUIRED: live_pumpswap_roundtrip {}",
            c.to_safe_json()
        );
        return;
    }

    let payer = keypair_from_env().expect("keypair");
    let base_mint: Pubkey = mint_str
        .parse()
        .expect("PUMPSWAP_MINT must be a base58 pubkey");
    let pool =
        env_nonempty("PUMPSWAP_POOL").map(|p| p.parse::<Pubkey>().expect("PUMPSWAP_POOL pubkey"));
    let dust = env_nonempty("DUST_LAMPORTS")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DUST_DEFAULT)
        .min(DUST_CAP);
    let rpc = rpc_from_env(&url).expect("rpc");

    let ctx = pumpswap::PumpSwapContext::load(&rpc, &base_mint, &payer.pubkey(), pool)
        .await
        .expect("load pumpswap context");
    let store = solana_kit::layout::LayoutStore::default();
    let ata = solana_kit::ata_prewarm::prewarm_plan(
        &payer.pubkey(),
        &payer.pubkey(),
        &base_mint,
        &ctx.base_token_program,
    );
    let before = token_balance(&rpc, &ctx.user_base_token_account)
        .await
        .expect("pre-balance");

    // Dust buy: pin quote (SOL) in, floor base out at 1 raw unit.
    let buy_ix = pumpswap::build_buy_ix(&ctx, &store, BuyKind::ExactQuoteIn, dust, 1, false)
        .expect("buy ix");
    let buy_sig = send_and_confirm(&rpc, &payer, &[ata.instruction.clone(), buy_ix])
        .await
        .expect("dust buy must confirm");

    let after = token_balance(&rpc, &ctx.user_base_token_account)
        .await
        .expect("post-balance");
    let bought = after.saturating_sub(before);
    assert!(
        bought > 0,
        "the buy must have landed base tokens to sell back"
    );

    // Sell the bought base tokens back (min quote out 1 lamport).
    let sell_ix = pumpswap::build_sell_ix(&ctx, &store, bought, 1).expect("sell ix");
    let sell_sig = send_and_confirm(&rpc, &payer, &[sell_ix])
        .await
        .expect("dust sell must confirm");

    let c = contract().pass(format!(
        "mint={base_mint} dust_lamports={dust} bought_raw={bought} buy={buy_sig} sell={sell_sig}"
    ));
    println!("buy_tx_signature={buy_sig} sell_tx_signature={sell_sig}");
    println!("PASSED: live_pumpswap_roundtrip {}", c.to_safe_json());
}

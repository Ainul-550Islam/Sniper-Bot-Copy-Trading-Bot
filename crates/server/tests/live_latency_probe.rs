//! Live Solana RPC latency probe (READ-ONLY). Part A batch 10.
//!
//! Env-gated honesty contract (the property that runs on every ordinary
//! `cargo test` and must never regress):
//!   * without `LIVE_LATENCY=1` → NOT_RUN, never a fabricated latency figure;
//!   * with the opt-in but no `RPC_URL` → EXTERNAL_REQUIRED, no local fallback;
//!   * `REQUIRE_LIVE_LATENCY=1` turns an absent environment into a hard failure;
//!   * only a real round-trip emits the `p50_ms=` attestation the orchestrator
//!     (`scripts/run-live-validation.sh`, category `latency_report`) greps for.
//!
//! The live leg only issues `getSlot` / `getLatestBlockhash` — it never signs,
//! never sends a transaction, never needs a keypair, never trades.
//!
//!   LIVE_LATENCY=1 RPC_URL=<url> \
//!     cargo test -p sniper-suite --test live_latency_probe -- --nocapture

use std::time::{Duration, Instant};

use sniper_suite::ops::provider_contract::{ProviderCapability, ProviderContract, ProviderStatus};

fn opted_in() -> bool {
    std::env::var("LIVE_LATENCY").unwrap_or_default() == "1"
}
fn rpc_url() -> Option<String> {
    std::env::var("RPC_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}
fn required() -> bool {
    std::env::var("REQUIRE_LIVE_LATENCY").unwrap_or_default() == "1"
}

fn contract() -> ProviderContract {
    ProviderContract::new(
        "solana_rpc",
        ProviderCapability::SolanaRpc,
        vec!["RPC_URL".into()],
        "LIVE_LATENCY=1 RPC_URL=<url> cargo test -p sniper-suite --test live_latency_probe -- --nocapture",
        "p50_ms / p95_ms of getSlot + getLatestBlockhash round-trips; read-only, no credentials",
    )
}

async fn rpc_call(
    client: &reqwest::Client,
    url: &str,
    method: &str,
) -> Result<serde_json::Value, String> {
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":[]});
    let resp = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("{method} transport: {e}"))?;
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("{method} decode: {e}"))?;
    if let Some(err) = v.get("error") {
        return Err(format!("{method} rpc error: {err}"));
    }
    Ok(v["result"].clone())
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct / 100).min(sorted.len() - 1);
    sorted[idx]
}

#[tokio::test]
async fn live_latency_probe() {
    if !opted_in() {
        let c = contract().not_run("set LIVE_LATENCY=1 + RPC_URL to probe RPC round-trip latency");
        assert_eq!(c.status, ProviderStatus::NotRun);
        if required() {
            panic!("REQUIRE_LIVE_LATENCY=1 but LIVE_LATENCY!=1 — the probe cannot prove itself");
        }
        println!("NOT_RUN: live_latency_probe {}", c.to_safe_json());
        return;
    }
    let Some(url) = rpc_url() else {
        let c = contract().external_required("LIVE_LATENCY=1 but RPC_URL is unset");
        assert_ne!(c.status, ProviderStatus::Pass);
        if required() {
            panic!("REQUIRE_LIVE_LATENCY=1 but RPC_URL is unset — no local fallback");
        }
        println!("EXTERNAL_REQUIRED: live_latency_probe {}", c.to_safe_json());
        return;
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("http client");
    let samples = 20usize;
    let mut slot_ms = Vec::with_capacity(samples);
    let mut blockhash_ms = Vec::with_capacity(samples);
    for _ in 0..samples {
        let t = Instant::now();
        rpc_call(&client, &url, "getSlot").await.expect("getSlot");
        slot_ms.push(t.elapsed().as_millis() as u64);
        let t = Instant::now();
        rpc_call(&client, &url, "getLatestBlockhash")
            .await
            .expect("getLatestBlockhash");
        blockhash_ms.push(t.elapsed().as_millis() as u64);
    }
    slot_ms.sort_unstable();
    blockhash_ms.sort_unstable();
    assert_eq!(
        slot_ms.len(),
        samples,
        "every probe must have round-tripped"
    );

    let p50 = percentile(&slot_ms, 50);
    let p95 = percentile(&slot_ms, 95);
    let bh_p50 = percentile(&blockhash_ms, 50);
    let c = contract().pass(format!(
        "getSlot p50={p50}ms p95={p95}ms; getLatestBlockhash p50={bh_p50}ms over {samples} samples"
    ));
    // The orchestrator greps `p50_ms=[0-9]+`; emit it explicitly.
    println!("p50_ms={p50} p95_ms={p95} getLatestBlockhash_p50_ms={bh_p50} samples={samples}");
    println!("PASSED: live_latency_probe {}", c.to_safe_json());
}

//! Offline landing benchmark (Part A batch 8).
//!
//! Run with: `cargo run -p solana-kit --example landing_benchmark`
//!
//! This exercises the tip policy and the sequential-vs-parallel router using
//! LOCAL in-process routes (a small sleep stands in for network latency). It
//! opens NO socket, signs NOTHING, and moves NO funds — it is a decision-path
//! micro-benchmark, not a live landing test. Live landing proof is owner-only
//! and env-gated elsewhere.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use bot_core::config::TipPolicyConfig;
use bot_core::error::{BotError, BotResult};
use solana_kit::landing::{LandingProvider, LandingService, SendReceipt, TipPolicy};

/// A local route: sleeps `delay` (simulated network latency), then accepts.
struct LocalRoute {
    label: &'static str,
    delay: Duration,
}

#[async_trait]
impl LandingProvider for LocalRoute {
    fn name(&self) -> &'static str {
        self.label
    }
    async fn send(&self, _tx: &str, sig: &str) -> BotResult<SendReceipt> {
        tokio::time::sleep(self.delay).await;
        if self.label == "dead" {
            return Err(BotError::rpc("local route refused"));
        }
        Ok(SendReceipt {
            provider: self.label.to_string(),
            signature: sig.to_string(),
            provider_receipt: None,
            accepted_at: Instant::now(),
        })
    }
}

async fn time_sends(service: &LandingService, iterations: u32) -> Duration {
    let start = Instant::now();
    for i in 0..iterations {
        let _ = service.send("AA==", &format!("sig-{i}")).await;
    }
    start.elapsed() / iterations
}

#[tokio::main]
async fn main() {
    println!("== solana-kit landing benchmark (OFFLINE — no network, no funds) ==\n");

    // --- Tip policy -------------------------------------------------------
    let policy = TipPolicy::from_config(&TipPolicyConfig {
        mode: "percentile".into(),
        floor_lamports: 1_000,
        ceiling_lamports: 1_000_000,
        percentile: 75,
        escalate_after_ms: 0,
    })
    .expect("valid tip policy");
    let sample = [5_000u64, 10_000, 20_000, 50_000, 100_000];
    println!("tip policy (percentile 75, floor 1000, ceiling 1_000_000):");
    println!(
        "  base tip on sample      : {} lamports",
        policy.base_tip(&sample)
    );
    println!(
        "  empty sample → floor    : {} lamports",
        policy.base_tip(&[])
    );
    println!(
        "  with provider min 200000: {} lamports",
        TipPolicy::with_provider_min(policy.base_tip(&sample), 200_000)
    );
    println!(
        "  escalated 2 steps       : {} lamports\n",
        policy.escalate(policy.base_tip(&sample), 2)
    );

    // --- Router latency ---------------------------------------------------
    // Route "a" is slower (20ms) but listed first; "b" is faster (5ms).
    // Sequential failover takes "a" (first acceptance in priority order);
    // parallel multi-send races them and "b" wins.
    let routes: Vec<Arc<dyn LandingProvider>> = vec![
        Arc::new(LocalRoute {
            label: "a",
            delay: Duration::from_millis(20),
        }),
        Arc::new(LocalRoute {
            label: "b",
            delay: Duration::from_millis(5),
        }),
    ];
    let iterations = 30;
    let sequential = LandingService::from_routes(routes.clone(), false, Duration::from_secs(2));
    let parallel = LandingService::from_routes(routes, true, Duration::from_secs(2));

    let seq_avg = time_sends(&sequential, iterations).await;
    let par_avg = time_sends(&parallel, iterations).await;
    println!("router decision latency over {iterations} sends (simulated latency):");
    println!("  sequential failover : {seq_avg:?} avg (takes first priority route)");
    println!("  parallel multi-send : {par_avg:?} avg (fastest acceptance wins)");

    println!("\nDone. No socket opened, nothing signed, no funds moved.");
}

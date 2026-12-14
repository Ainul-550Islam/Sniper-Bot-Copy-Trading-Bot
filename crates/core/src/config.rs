use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{BotError, BotResult};
use crate::maths::LAMPORTS_PER_SIGNATURE;
use crate::models::{BotModule, ExecutionMode, Venue};

/// Top-level configuration.
///
/// Resolution order (later wins):
///   1. compiled-in defaults (`Config::default()`)
///   2. `config.toml` (path from `--config` or `CONFIG_PATH`, default `./config.toml`)
///   3. environment variables (see `apply_env_overrides`)
///
/// Secrets are *only* read from the environment, never written into `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Config {
    pub network: NetworkConfig,
    pub execution: ExecutionConfig,
    pub risk: RiskConfig,
    /// TASK 5 — portfolio-level limits, kill switches and the reference
    /// currency of the global ledger.
    pub global_risk: GlobalRiskConfig,
    pub sniper: SniperConfig,
    pub copy: CopyConfig,
    pub polymarket: PolymarketConfig,
    pub contract: ContractConfig,
    pub telegram: TelegramConfig,
    pub api: ApiConfig,
    pub storage: StorageConfig,
    pub observability: ObservabilityConfig,
    pub recovery: RecoveryConfig,
    pub ha: HaConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub auth: AuthConfig,
    pub signing: SigningConfig,
    pub secrets: SecretConfig,
    /// On-chain platform-fee collection (GAP-MAP P1): a fee is taken from
    /// the swap notional and transferred to the vault inside the SAME
    /// transaction as the swap (atomic: fee lands or the swap does not).
    pub platform_fee: PlatformFeeConfig,
    /// Part A — realized platform revenue posting (the ledger side of the
    /// fee above). Assessment lives in `[platform_fee]`; this section only
    /// controls WHEN an assessed fee may be posted as earned revenue.
    pub platform_revenue: PlatformRevenueConfig,
    /// Part A — transaction landing routes (tip policy, parallel multi-send,
    /// provider registry). Every route is opt-in and must be verified.
    pub landing: LandingConfig,
    /// Part A — public market data derived from the trade tape (integer
    /// OHLC candles) plus the token-metadata cache.
    pub market_data: MarketDataConfig,
    /// Part A — SaaS billing settlement, including the on-chain (crypto)
    /// invoice path. Fiat providers keep their own environment secrets.
    pub billing: BillingConfig,
}

/// Part A — realized platform revenue posting.
///
/// A fee ASSESSED at intent time (`[platform_fee]`, migration 0076/0077) is
/// not revenue. Revenue is posted only against a proven fact, into
/// `platform_revenue_ledger` (0081), once per (organization, intent, surface).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlatformRevenueConfig {
    /// Post realized revenue rows at all. Off by default: a deployment that
    /// has not reconciled its fee model must not start claiming revenue.
    pub enabled: bool,
    /// Only `confirmed_fill` / `realized_settlement` evidence may be posted
    /// in live mode. Turning this off is NOT supported by the writer — it
    /// exists so validation can refuse a config that asks for it.
    pub confirmed_only: bool,
    /// Also post paper-mode rows (`evidence_kind = 'paper_model'`). They are
    /// labelled as paper and can never be reported as live money.
    pub post_paper: bool,
    /// Row ceiling for one operator CSV export (`0` = refuse the export).
    pub csv_max_rows: u64,
}

impl Default for PlatformRevenueConfig {
    fn default() -> Self {
        PlatformRevenueConfig {
            enabled: false,
            confirmed_only: true,
            post_paper: false,
            csv_max_rows: 100_000,
        }
    }
}

/// Part A — one landing route. A route is usable only when it is enabled,
/// has an explicit endpoint, and its wire layout has been VERIFIED against
/// the provider's current documentation or a recorded fixture. There is no
/// default endpoint: guessing a vendor URL is how funds get sent into a
/// black hole.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingProviderConfig {
    /// Route label. Must be one of the implemented adapters:
    /// `jito`, `helius`, `nozomi`, `zeroslot`, `nextblock`, `bloxroute`,
    /// `astralane`, `blockrazor`.
    pub name: String,
    /// Provider endpoint. EMPTY = the route refuses to send.
    pub url: String,
    pub enabled: bool,
    /// The provider's documented request/response layout was checked
    /// against current docs or a stored fixture. `false` = refuse to send,
    /// regardless of `enabled` (the `layout_verified` pattern).
    pub layout_verified: bool,
    /// Provider-specific minimum tip in lamports (`0` = none documented).
    /// A tip below a verified minimum is raised to it, never guessed down.
    pub min_tip_lamports: u64,
    /// Per-route request timeout. A hung route must fail inside the
    /// landing window, not after it.
    pub timeout_ms: u64,
}

impl Default for LandingProviderConfig {
    fn default() -> Self {
        LandingProviderConfig {
            name: String::new(),
            url: String::new(),
            enabled: false,
            layout_verified: false,
            min_tip_lamports: 0,
            timeout_ms: 1_500,
        }
    }
}

/// Part A — dynamic tip policy. Tips are INTEGER lamports; the percentile
/// input comes from the executor's existing fee/tip oracle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TipPolicyConfig {
    /// `fixed` keeps `floor_lamports`; `percentile` follows the observed tip
    /// distribution clamped to `[floor_lamports, ceiling_lamports]`.
    pub mode: String,
    pub floor_lamports: u64,
    pub ceiling_lamports: u64,
    /// Tip percentile for `percentile` mode (1..=100).
    pub percentile: u8,
    /// Raise the tip toward the ceiling when the previous attempt did not
    /// land within `escalate_after_ms` (`0` = never escalate).
    pub escalate_after_ms: u64,
}

impl Default for TipPolicyConfig {
    fn default() -> Self {
        TipPolicyConfig {
            mode: "fixed".into(),
            floor_lamports: 0,
            ceiling_lamports: 1_000_000,
            percentile: 50,
            escalate_after_ms: 0,
        }
    }
}

/// Part A — ShredStream-style early transaction intake. Compiled only with
/// the `shredstream` cargo feature; without the feature an enabled config is
/// REFUSED by validation instead of silently doing nothing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShredstreamConfig {
    pub enabled: bool,
    /// gRPC endpoint of the shred proxy. Empty = refuse.
    pub endpoint: String,
    /// Regions to subscribe to; empty = the proxy's default.
    pub regions: Vec<String>,
    pub auth_token_env: String,
}

impl Default for ShredstreamConfig {
    fn default() -> Self {
        ShredstreamConfig {
            enabled: false,
            endpoint: String::new(),
            regions: Vec::new(),
            auth_token_env: "SHREDSTREAM_AUTH_TOKEN".into(),
        }
    }
}

/// Part A — landing layer (`[landing]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LandingConfig {
    /// Use the landing router instead of the executor's built-in broadcast
    /// modes. Off by default so an unconfigured deployment is unchanged.
    pub enabled: bool,
    /// Routes, in preference order. Empty = the router refuses to send.
    pub providers: Vec<LandingProviderConfig>,
    /// Send the SAME signed bytes to every healthy route in parallel and
    /// take the first acceptance. The signature is identical on every
    /// route, so this can never produce two different transactions.
    pub parallel_send: bool,
    /// How long to wait for the FIRST acceptance before reporting an
    /// ambiguous outcome to the execution ledger.
    pub first_ack_timeout_ms: u64,
    /// Consecutive failures before a route is shed.
    pub breaker_failure_threshold: u32,
    /// How long a shed route stays open before one probe is allowed.
    pub breaker_open_ms: u64,
    pub tip: TipPolicyConfig,
    pub shredstream: ShredstreamConfig,
}

impl Default for LandingConfig {
    fn default() -> Self {
        LandingConfig {
            enabled: false,
            providers: Vec::new(),
            parallel_send: true,
            first_ack_timeout_ms: 2_000,
            breaker_failure_threshold: 3,
            breaker_open_ms: 15_000,
            tip: TipPolicyConfig::default(),
            shredstream: ShredstreamConfig::default(),
        }
    }
}

/// Part A — public market data (`[market_data]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarketDataConfig {
    /// Build integer OHLC candles from the observed trade tape.
    pub candles_enabled: bool,
    /// Timeframes to maintain. Vocabulary: `1s`, `1m`, `5m`, `1h`.
    pub timeframes: Vec<String>,
    /// Persist candles to `market_candles` (0083) when a database is
    /// attached. Off = in-memory ring only.
    pub persist: bool,
    /// How often the persistence pump drains changed buckets to the store
    /// (seconds; minimum 1). A failed write is retained and retried on the
    /// next pass, never reported as written.
    pub flush_interval_secs: u64,
    /// Drop buckets older than this many days (`0` = keep everything).
    pub retention_days: u64,
    /// Buckets kept per (mint, timeframe) in memory.
    pub max_buckets_per_series: usize,
    /// Emit flat, zero-volume buckets for periods with no trades. They are
    /// marked `is_gap_fill` and are never evidence of activity.
    pub gap_fill: bool,
    /// Fold a late trade into an already-written bucket (bounded by
    /// `late_correction_ms`) instead of dropping it.
    pub late_correction_ms: u64,
    /// Token-metadata cache TTL in seconds (`0` = no caching).
    pub token_meta_ttl_secs: u64,
    pub token_meta_max_entries: usize,
}

impl Default for MarketDataConfig {
    fn default() -> Self {
        MarketDataConfig {
            candles_enabled: false,
            timeframes: vec!["1m".into(), "5m".into(), "1h".into()],
            persist: false,
            flush_interval_secs: 5,
            retention_days: 30,
            max_buckets_per_series: 4_096,
            gap_fill: true,
            late_correction_ms: 5_000,
            token_meta_ttl_secs: 3_600,
            token_meta_max_entries: 4_096,
        }
    }
}

/// Part A — crypto (on-chain) SaaS settlement (`[billing.crypto]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CryptoBillingConfig {
    /// Accept on-chain settlement. Off by default; enabling requires a
    /// verified `pay_to` address and a rate source.
    pub enabled: bool,
    /// Settlement chain. Only `solana` has a verified adapter.
    pub chain: String,
    /// Settlement asset: `SOL` or `USDC`.
    pub asset: String,
    /// Receiving address (base58). EMPTY = the adapter refuses to quote.
    pub pay_to: String,
    /// SPL mint for `asset`. EMPTY = refuse (never guessed from a symbol).
    pub asset_mint: String,
    pub decimals: u8,
    /// Confirmations required before an invoice is credited.
    pub required_confirmations: u32,
    /// Invoice lifetime in seconds.
    pub invoice_ttl_secs: u64,
    /// Where the frozen quote rate comes from. Empty = refuse to quote:
    /// an unpriced invoice cannot be settled honestly.
    pub rate_source: String,
    /// Live network reads (balance/confirmation polling) require the same
    /// explicit opt-in as the fiat adapters.
    pub live_env: String,
}

impl Default for CryptoBillingConfig {
    fn default() -> Self {
        CryptoBillingConfig {
            enabled: false,
            chain: "solana".into(),
            asset: "USDC".into(),
            pay_to: String::new(),
            asset_mint: String::new(),
            decimals: 6,
            required_confirmations: 1,
            invoice_ttl_secs: 3_600,
            rate_source: String::new(),
            live_env: "LIVE_BILLING".into(),
        }
    }
}

/// Part A — SaaS billing (`[billing]`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BillingConfig {
    pub crypto: CryptoBillingConfig,
}

/// On-chain platform-fee settings (GAP-MAP P1).
///
/// The accounting side of the fee (journal postings, tenant entries) lives
/// in `bot_core::billing::platform_fee`; this struct only controls the
/// ON-CHAIN collection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlatformFeeConfig {
    /// Fee vault (base58). EMPTY = on-chain fee collection disabled — the
    /// vault is operator-specific and must never ship with a default that
    /// could receive funds by accident.
    pub vault: String,
    /// Initialized WSOL token account for Jupiter fees. Separate from the
    /// native SOL system-account vault used by direct transfer instructions.
    pub jupiter_fee_account: String,
    /// Fee in basis points of the swap notional (`100` = 1%).
    pub bps: u64,
    /// Fees below this many lamports are skipped (dust guard): collecting
    /// them would cost more in rent/egress than they are worth.
    pub min_fee_lamports: u64,
}

impl Default for PlatformFeeConfig {
    fn default() -> Self {
        PlatformFeeConfig {
            vault: String::new(),
            jupiter_fee_account: String::new(),
            bps: 0,
            // Ten thousand lamports (~0.00001 SOL): below this the transfer
            // is economically pointless.
            min_fee_lamports: 10_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// `mainnet-beta` or `devnet`.
    pub cluster: String,
    pub rpc_url: String,
    pub rpc_url_fallbacks: Vec<String>,
    pub ws_url: String,
    /// Geyser-style websocket (Yellowstone / Triton / Helius) used for
    /// `transactionSubscribe`, which is the lowest-latency copy-trade feed.
    pub geyser_ws_url: Option<String>,
    pub commitment: String,
    pub request_timeout_ms: u64,
    pub max_retries: u32,
    /// TTL for the warm account cache (semi-static reads: pump Global, mint
    /// owners, ATA existence). `0` disables cached reads entirely.
    /// Price-bearing accounts are never cached regardless of this value.
    pub account_cache_ttl_ms: u64,
    /// Maximum number of accounts held in the warm cache (FIFO eviction).
    pub account_cache_max_entries: usize,
    /// First retry delay of the RPC retry policy (exponential from here).
    pub retry_base_backoff_ms: u64,
    /// Ceiling for one retry delay.
    pub retry_max_backoff_ms: u64,
    /// Randomise every delay in `[0, computed]` (full jitter) so a fleet of
    /// replicas never retries in lock-step against a recovering provider.
    pub retry_jitter: bool,
    /// Minimum pause after an HTTP 429 / provider quota error before that
    /// provider is used again (a `Retry-After` hint, when present, wins).
    pub rate_limit_cooldown_ms: u64,
    /// Consecutive failures after which a provider is considered unhealthy
    /// and skipped for `provider_cooldown_ms` (automatic failover).
    pub provider_failure_threshold: u32,
    /// How long an unhealthy provider is skipped before it is probed again.
    pub provider_cooldown_ms: u64,
    /// Websocket stale-connection detector: with no inbound frame (data or
    /// pong) for this long the socket is closed and re-established with all
    /// subscriptions restored. `0` disables the detector.
    pub ws_stale_after_ms: u64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        NetworkConfig {
            cluster: "mainnet-beta".into(),
            rpc_url: "https://api.mainnet-beta.solana.com".into(),
            rpc_url_fallbacks: vec![
                "https://solana-api.projectserum.com".into(),
                "https://rpc.ankr.com/solana".into(),
            ],
            // Empty by design: `Rpc` derives the websocket URL from `rpc_url`
            // (https→wss) whenever this is blank, so overriding `rpc_url` alone
            // can never leave `ws_url` pointing at a stale mainnet endpoint.
            // Set it explicitly only for providers whose WS host differs.
            ws_url: String::new(),
            geyser_ws_url: None,
            commitment: "confirmed".into(),
            request_timeout_ms: 10_000,
            max_retries: 3,
            // pump.fun's Global account changes only on protocol-admin fee
            // updates; 30 s staleness is invisible to trading decisions but
            // removes a round trip from every snipe.
            account_cache_ttl_ms: 30_000,
            account_cache_max_entries: 5_000,
            retry_base_backoff_ms: 50,
            retry_max_backoff_ms: 2_000,
            retry_jitter: true,
            rate_limit_cooldown_ms: 1_000,
            provider_failure_threshold: 3,
            provider_cooldown_ms: 5_000,
            ws_stale_after_ms: 45_000,
        }
    }
}

impl NetworkConfig {
    pub fn is_devnet(&self) -> bool {
        self.cluster.contains("devnet") || self.rpc_url.contains("devnet")
    }

    /// Every configured HTTP endpoint, primary first, blanks and duplicates
    /// removed (the RPC provider pool is built from this list).
    pub fn rpc_endpoints(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(1 + self.rpc_url_fallbacks.len());
        for url in std::iter::once(&self.rpc_url).chain(self.rpc_url_fallbacks.iter()) {
            let u = url.trim();
            if !u.is_empty() && !out.iter().any(|x| x == u) {
                out.push(u.to_string());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExecutionConfig {
    /// `paper` | `simulate` | `live`.
    pub mode: ExecutionMode,
    /// Hard gate: even with `mode = "live"` nothing is broadcast unless this is
    /// true. Flip it deliberately, never by accident.
    pub allow_live_trading: bool,
    /// Route Solana transactions through a Jito bundle instead of plain RPC.
    pub use_jito: bool,
    pub jito_block_engine_url: String,
    pub jito_tip_lamports: u64,
    /// Race broadcast (GAP-MAP P1): send the SAME signed transaction via
    /// Jito and the staked RPC in parallel; first landing wins. Only
    /// meaningful when `use_jito` is true.
    pub jito_race: bool,
    /// Dynamic Jito tip (GAP-MAP P1): target this tip-floor percentile
    /// (25/50/75/95/99 buckets, values map UP to the nearest bucket)
    /// instead of the fixed `jito_tip_lamports`. `0` disables dynamic
    /// tips; the fixed tip remains the explicit override when a request
    /// sets one.
    pub jito_dynamic_tip_percentile: u8,
    /// Compute-unit price for the priority-fee instruction (micro-lamports).
    pub priority_fee_micro_lamports: u64,
    pub compute_unit_limit: u32,
    /// How long to wait for confirmation after broadcasting.
    pub confirm_timeout_ms: u64,
    /// Poll interval while waiting for confirmation.
    pub confirm_poll_ms: u64,
    /// Retry the whole build+send path this many times on a transient failure.
    pub send_retries: u32,
    /// Run `simulateTransaction` before broadcasting (default: true). Turning
    /// this off is the "simulate bypass" for latency-tuned setups (e.g. a
    /// warm Geyser feed + trusted builders) — it saves a round trip but lets
    /// failing transactions reach the network.
    pub simulate_first: bool,
    /// Treat a failed simulation as fatal for the attempt (default: true).
    /// When false, a failed simulation only warns and the send proceeds.
    pub abort_on_simulation_failure: bool,
    /// Fan out the signed broadcast to the primary RPC *and* every fallback
    /// endpoint concurrently; the first acceptance wins (default: false).
    /// Duplicate delivery is harmless — the leader dedupes by signature —
    /// and it materially raises the landing rate when one node lags.
    pub broadcast_fanout: bool,
    /// Priority-fee policy: `fixed` always uses `priority_fee_micro_lamports`
    /// (clamped to the bounds below); `adaptive` samples
    /// `getRecentPrioritizationFees` and pays the configured percentile of
    /// recent fees (never below `priority_fee_micro_lamports`, never above
    /// `fee_max_micro_lamports`).
    pub fee_mode: String,
    /// Lower bound for any priority fee the executor will set.
    pub fee_min_micro_lamports: u64,
    /// Upper bound: adaptive quotes and retry escalation are clamped here.
    pub fee_max_micro_lamports: u64,
    /// Emergency limit: a request that asks for MORE than this (explicitly
    /// or through escalation) is refused outright instead of clamped — a
    /// runaway fee is a bug, not a market condition.
    pub fee_emergency_max_micro_lamports: u64,
    /// Percentile (1–100) of recent prioritization fees used by `adaptive`.
    pub fee_percentile: u8,
    /// Fee increase per retry attempt, in percent of the previous attempt's
    /// fee (a blockhash-expired rebuild pays more to land faster).
    pub fee_escalation_pct: u64,
    /// How long one `getRecentPrioritizationFees` sample stays valid.
    pub fee_oracle_ttl_ms: u64,
    /// Maximum age of a cached blockhash the executor will still sign with;
    /// older hashes are refreshed before signing.
    pub max_blockhash_age_ms: u64,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        ExecutionConfig {
            mode: ExecutionMode::Paper,
            allow_live_trading: false,
            use_jito: false,
            jito_block_engine_url: "https://mainnet.block-engine.jito.wtf".into(),
            jito_tip_lamports: 1_000_000,
            jito_race: false,
            jito_dynamic_tip_percentile: 0,
            priority_fee_micro_lamports: 250_000,
            compute_unit_limit: 400_000,
            confirm_timeout_ms: 60_000,
            confirm_poll_ms: 1_000,
            send_retries: 2,
            simulate_first: true,
            abort_on_simulation_failure: true,
            broadcast_fanout: false,
            fee_mode: "fixed".into(),
            fee_min_micro_lamports: 0,
            fee_max_micro_lamports: 5_000_000,
            fee_emergency_max_micro_lamports: 20_000_000,
            fee_percentile: 75,
            fee_escalation_pct: 50,
            fee_oracle_ttl_ms: 2_000,
            max_blockhash_age_ms: 20_000,
        }
    }
}

impl ExecutionConfig {
    /// The single source of truth for "may I really broadcast?".
    pub fn live_allowed(&self) -> bool {
        self.mode.is_live() && self.allow_live_trading
    }

    /// `true` when the adaptive priority-fee oracle is enabled.
    pub fn fee_adaptive(&self) -> bool {
        self.fee_mode.trim().eq_ignore_ascii_case("adaptive")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskConfig {
    /// Global kill switch. When true, every module refuses to send anything and
    /// open positions are flattened by the risk sweeper.
    pub kill_switch: bool,
    /// Why the deployment was halted (written by an emergency stop / operator
    /// halt; empty when nothing halted it). Reported by `/resume` and by the
    /// status surface so a latch nobody explained is visible instead of silent.
    #[serde(default)]
    pub halt_reason: String,
    /// Max simultaneous open positions per module.
    pub max_open_positions: usize,
    /// Max fraction of quote balance in a single position (0.0 .. 1.0).
    pub max_position_fraction: f64,
    /// Absolute per-position cap in quote units (SOL for Solana, USDC for Poly).
    pub max_position_quote: f64,
    /// Stop trading for the day after losing this much quote.
    pub daily_loss_limit_quote: f64,
    /// Halt after this many consecutive failed orders.
    pub max_consecutive_failures: u32,
    /// Stop-loss as a fraction of entry (0.25 == -25%).
    pub default_stop_loss_pct: f64,
    /// Take-profit as a fraction of entry (1.0 == +100%).
    pub default_take_profit_pct: f64,
    /// Trailing stop as a fraction below the high-water mark.
    pub trailing_stop_pct: Option<f64>,
    /// Close a position after this many seconds regardless of PnL.
    pub max_hold_secs: Option<i64>,
    /// Hard cap on slippage we are willing to accept, in basis points.
    pub max_slippage_bps: u64,
    /// Minimum SOL that must remain in the wallet after any buy.
    pub min_sol_reserve: f64,
    /// Skip any token whose creator wallet has already launched and rugged.
    pub block_repeat_offender_creators: bool,
    /// Require at least this many socials (website/twitter/telegram).
    pub min_socials: usize,
    /// Skip tokens whose creator bought less than this many SOL at launch.
    pub min_creator_buy_sol: f64,
    /// Skip tokens that already launched with a market cap above this (SOL).
    pub max_launch_market_cap_sol: f64,
    /// Do not re-enter a token we already traded within this window.
    pub reentry_cooldown_secs: i64,
    /// Do not copy the same wallet+token more often than this.
    pub copy_cooldown_secs: i64,
    /// Drop any Polymarket market with less liquidity than this (USDC).
    pub poly_min_liquidity_usd: f64,
    /// Only take Polymarket positions when the model edge exceeds this.
    pub poly_min_edge: f64,
    /// Never buy above this price or below the complement on Polymarket.
    pub poly_price_floor: f64,
    pub poly_price_ceiling: f64,
    /// Sniper exposure controls (Module 1 only; every value `0` = inherit
    /// the generic limit above or disable the check) ----------------------
    /// Per-token cap for a sniper entry in SOL (`0` = `max_position_quote`).
    pub sniper_max_position_quote: f64,
    /// Cap on the SUM of open sniper exposure in SOL (`0` = the generic
    /// `max_position_quote × max_open_positions` envelope).
    pub sniper_max_total_exposure_quote: f64,
    /// Max simultaneously open sniper positions (`0` = `max_open_positions`).
    pub sniper_max_concurrent_positions: usize,
    /// Max sniper execution intents that are live in the execution ledger
    /// (created/validated/submitted/pending) at once (`0` = unlimited).
    pub sniper_max_pending_executions: usize,
    /// Minimum seconds between two entry ATTEMPTS on the same mint,
    /// regardless of outcome (`0` = off).
    pub sniper_token_cooldown_secs: i64,
    /// After an entry attempt FAILED (rejected by the chain, expired, no
    /// fill), refuse the same mint for this many seconds (`0` = off).
    pub sniper_failed_entry_cooldown_secs: i64,
    /// Sniper-only daily realized loss cap in SOL (`0` = off). Independent
    /// of — and evaluated in addition to — `daily_loss_limit_quote`.
    pub sniper_daily_loss_limit_quote: f64,
    /// Emergency disable: refuse EVERY new sniper entry while true. Exits
    /// keep running (reducing exposure is always allowed). Unlike the kill
    /// switch it affects only Module 1 and only entries.
    pub sniper_emergency_disable: bool,
    /// Copy-trading exposure controls (Module 2 only; every value `0` =
    /// inherit the generic limit above or disable the check) ---------------
    /// Per-token cap for a mirrored entry in SOL (`0` = `max_position_quote`).
    pub copy_max_position_quote: f64,
    /// Cap on the SUM of open copy exposure in SOL (`0` = the generic
    /// `max_position_quote × max_open_positions` envelope).
    pub copy_max_total_exposure_quote: f64,
    /// Max simultaneously open copy positions (`0` = `max_open_positions`).
    pub copy_max_concurrent_positions: usize,
    /// Max copy execution intents that are live in the execution ledger
    /// (created/validated/submitted/pending) at once (`0` = unlimited).
    pub copy_max_pending_executions: usize,
    /// After a mirrored entry attempt FAILED on a mint, refuse that mint for
    /// this many seconds (`0` = off).
    pub copy_failed_entry_cooldown_secs: i64,
    /// Copy-only daily realized loss cap in SOL (`0` = off). Independent of —
    /// and evaluated in addition to — `daily_loss_limit_quote`.
    pub copy_daily_loss_limit_quote: f64,
    /// Cap on the open exposure mirrored from ONE leader, in SOL (`0` = off).
    pub copy_max_leader_exposure_quote: f64,
    /// Emergency disable: refuse EVERY new mirrored entry while true. Exits
    /// (including mirrored exits) keep running.
    pub copy_emergency_disable: bool,
    /// Polymarket exposure controls (Module 3 only, TASK 4; every value
    /// `0` = inherit the generic limit above or disable the check) ----------
    /// Per-order USDC cap for a Polymarket entry (`0` = `max_position_quote`).
    pub poly_max_position_quote: f64,
    /// Cap on the SUM of open Polymarket exposure in USDC — open positions
    /// PLUS resting (unfilled) buy orders (`0` = the generic envelope).
    pub poly_max_total_exposure_quote: f64,
    /// Cap on the open exposure inside ONE market (condition id), USDC,
    /// positions plus resting orders (`0` = off).
    pub poly_max_market_exposure_quote: f64,
    /// Max simultaneously open Polymarket positions (`0` = `max_open_positions`).
    pub poly_max_concurrent_positions: usize,
    /// Max resting (non-terminal) CLOB orders at once (`0` = unlimited).
    pub poly_max_open_orders: usize,
    /// Polymarket-only daily realized loss cap in USDC (`0` = off).
    /// Independent of — and evaluated in addition to — `daily_loss_limit_quote`.
    pub poly_daily_loss_limit_quote: f64,
    /// Emergency disable: refuse EVERY new Polymarket entry while true.
    /// Cancels, exits and reconciliation keep running.
    pub poly_emergency_disable: bool,
}

impl Default for RiskConfig {
    fn default() -> Self {
        RiskConfig {
            kill_switch: false,
            halt_reason: String::new(),
            max_open_positions: 8,
            max_position_fraction: 0.10,
            max_position_quote: 0.5,
            daily_loss_limit_quote: 2.0,
            max_consecutive_failures: 5,
            default_stop_loss_pct: 0.30,
            default_take_profit_pct: 1.00,
            trailing_stop_pct: Some(0.25),
            max_hold_secs: Some(3600),
            max_slippage_bps: 3000,
            min_sol_reserve: 0.05,
            block_repeat_offender_creators: true,
            min_socials: 0,
            min_creator_buy_sol: 0.0,
            max_launch_market_cap_sol: 100.0,
            reentry_cooldown_secs: 600,
            copy_cooldown_secs: 120,
            poly_min_liquidity_usd: 1000.0,
            poly_min_edge: 0.03,
            poly_price_floor: 0.02,
            poly_price_ceiling: 0.98,
            sniper_max_position_quote: 0.0,
            sniper_max_total_exposure_quote: 0.0,
            sniper_max_concurrent_positions: 0,
            sniper_max_pending_executions: 2,
            sniper_token_cooldown_secs: 0,
            sniper_failed_entry_cooldown_secs: 120,
            sniper_daily_loss_limit_quote: 0.0,
            sniper_emergency_disable: false,
            copy_max_position_quote: 0.0,
            copy_max_total_exposure_quote: 0.0,
            copy_max_concurrent_positions: 0,
            copy_max_pending_executions: 0,
            copy_failed_entry_cooldown_secs: 0,
            copy_daily_loss_limit_quote: 0.0,
            copy_max_leader_exposure_quote: 0.0,
            copy_emergency_disable: false,
            poly_max_position_quote: 0.0,
            poly_max_total_exposure_quote: 0.0,
            poly_max_market_exposure_quote: 0.0,
            poly_max_concurrent_positions: 0,
            poly_max_open_orders: 0,
            poly_daily_loss_limit_quote: 0.0,
            poly_emergency_disable: false,
        }
    }
}

impl RiskConfig {
    /// Effective per-token cap for a sniper entry.
    pub fn sniper_position_cap(&self) -> f64 {
        if self.sniper_max_position_quote > 0.0 {
            self.sniper_max_position_quote
        } else {
            self.max_position_quote
        }
    }

    /// Effective concurrent-position cap for the sniper.
    pub fn sniper_position_limit(&self) -> usize {
        if self.sniper_max_concurrent_positions > 0 {
            self.sniper_max_concurrent_positions
        } else {
            self.max_open_positions
        }
    }

    /// Effective per-token cap for a mirrored (copy) entry.
    pub fn copy_position_cap(&self) -> f64 {
        if self.copy_max_position_quote > 0.0 {
            self.copy_max_position_quote
        } else {
            self.max_position_quote
        }
    }

    /// Effective concurrent-position cap for the copy module.
    pub fn copy_position_limit(&self) -> usize {
        if self.copy_max_concurrent_positions > 0 {
            self.copy_max_concurrent_positions
        } else {
            self.max_open_positions
        }
    }

    /// Effective per-order cap (USDC) for a Polymarket entry.
    pub fn poly_position_cap(&self) -> f64 {
        if self.poly_max_position_quote > 0.0 {
            self.poly_max_position_quote
        } else {
            self.max_position_quote
        }
    }

    /// Effective concurrent-position cap for the Polymarket module.
    pub fn poly_position_limit(&self) -> usize {
        if self.poly_max_concurrent_positions > 0 {
            self.poly_max_concurrent_positions
        } else {
            self.max_open_positions
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SniperConfig {
    pub enabled: bool,
    /// SOL to spend on each snipe.
    pub buy_sol: f64,
    /// Slippage tolerance in percent for the bonding-curve buy.
    pub slippage_pct: f64,
    /// Subscribe to PumpPortal's `subscribeNewToken` feed.
    pub use_pumpportal: bool,
    pub pumpportal_ws_url: String,
    pub pumpportal_api_key: Option<String>,
    /// Also watch native `logsSubscribe` on the pump program as a second source.
    pub use_log_subscription: bool,
    /// Also watch the pump program via Geyser `transactionSubscribe`
    /// (`network.geyser_ws_url` must be set). Lowest-latency launch source:
    /// processed-commitment notifications straight from a Geyser-enabled
    /// node, decoded through the same pump event parser as `logsSubscribe`.
    pub use_transaction_subscribe: bool,
    /// PumpSwap protocol: detect `CreatePoolEvent` launches on the AMM and
    /// route PumpSwap entries/exits directly through the AMM program (a
    /// pump.fun token that already graduated is routed here too). When
    /// false, PumpSwap launches are rejected with `INVALID_ROUTE` and
    /// graduated pump tokens use the Jupiter fallback only.
    pub trade_pumpswap: bool,
    /// Raydium AMM v4 protocol: detect `initialize2` pool creations and
    /// route entries/exits directly through the AMM v4 program.
    pub trade_raydium: bool,
    /// Raydium CPMM (cp-swap) protocol: detect `initialize` pool creations
    /// and route entries/exits directly through the CPMM program. Default
    /// OFF (Batch 07): the layouts are IDL-verified but no mainnet round
    /// trip is claimed, so direct trading is an explicit opt-in. With this
    /// off, CPMM launches still route through Jupiter when the fallback is
    /// on, and are still observed when dataset recording is on.
    pub trade_raydium_cpmm: bool,
    /// Raydium LaunchLab (launchpad) protocol: detect `initialize` pool
    /// creations and route entries/exits directly through the LaunchLab
    /// bonding curve while it is open. Default OFF (Batch 07), same
    /// rationale as `trade_raydium_cpmm`. A graduated LaunchLab pool falls
    /// back to Jupiter when the fallback is on.
    pub trade_raydium_launchlab: bool,
    /// Fall back to the Jupiter aggregator if no direct venue is found.
    pub use_jupiter_fallback: bool,
    /// Sell rules ----------------------------------------------------------
    pub take_profit_pct: Option<f64>,
    pub stop_loss_pct: Option<f64>,
    pub trailing_stop_pct: Option<f64>,
    pub max_hold_secs: Option<i64>,
    /// Sell this fraction of the position at take-profit, keep the rest.
    pub take_profit_sell_fraction: f64,
    /// Subscribe to `subscribeTokenTrade` for each open position to mark price.
    pub monitor_positions: bool,
    /// Account-layout template override for the pump `buy` instruction.
    ///
    /// Pump.fun has silently changed its required account list several times
    /// (volume accumulators, fee config, `bonding-curve-v2`). When a snipe
    /// fails with a custom program error, capture the account list of a
    /// *successful* transaction and paste the extra pubkeys here — they are
    /// appended after the derived accounts, in order.
    pub pump_extra_accounts: Vec<String>,
    /// Set false to stop appending `bonding-curve-v2` (only for old layouts).
    pub pump_append_bonding_curve_v2: bool,
    /// Learn the account layout by watching successful buys on chain.
    pub pump_learn_account_layout: bool,
    pub pump_layout_file: String,
    /// Latency budget from OBSERVING a launch to handing the transaction to
    /// the execution engine. Exceeding it rejects with `STALE_EVENT` right
    /// before submission (the edge is gone; do not chase it). `0` = off.
    pub max_entry_latency_ms: u64,
    /// Skip launches older than this many seconds by the time we see them.
    pub max_launch_age_secs: i64,
    /// Denylist of creator wallets (base58) that never get sniped.
    pub creator_denylist: Vec<String>,
    /// Denylist of keywords in the token name/symbol.
    pub keyword_denylist: Vec<String>,
    /// Slippage engine ------------------------------------------------------
    /// `"fixed"` uses `slippage_pct` as is; `"liquidity_aware"` widens the
    /// base tolerance for thin pools (up to the hard maximum) and tightens
    /// it for deep ones; `"price_impact"` sets the tolerance from the
    /// modelled price impact of the sized trade plus `slippage_pct` as a
    /// buffer. Every mode is clamped by `risk.max_slippage_bps`.
    pub slippage_mode: String,
    /// Per-protocol base slippage overrides in percent (`None` = inherit
    /// `slippage_pct`).
    pub pumpswap_slippage_pct: Option<f64>,
    pub raydium_slippage_pct: Option<f64>,
    pub raydium_cpmm_slippage_pct: Option<f64>,
    pub raydium_launchlab_slippage_pct: Option<f64>,
    /// Per-token slippage override in basis points, keyed by mint
    /// (`[sniper.slippage_overrides_bps]`). Still clamped by the hard max.
    pub slippage_overrides_bps: std::collections::BTreeMap<String, u64>,
    /// Reject an entry whose modelled price impact exceeds this (`0` = off).
    pub max_price_impact_bps: u64,
    /// Fee budget per entry transaction in lamports (`0` = off): the
    /// deterministic worst case of base fee (5 000 per signature) + priority
    /// fee at the ceiling the `[execution]` fee policy can settle on ×
    /// compute-unit limit + Jito tip (when `execution.use_jito`). Exceeding
    /// it rejects the entry as `FEE_LIMIT` before anything is built.
    pub max_entry_fee_lamports: u64,
    /// Safety gates ---------------------------------------------------------
    /// Minimum quote-side liquidity (SOL) in the curve/pool at decision time
    /// (`0` = off).
    pub min_liquidity_sol: f64,
    /// Require the mint authority to be revoked (nobody can inflate supply).
    /// Off by default: pump.fun revokes it, arbitrary Raydium tokens may not.
    pub require_mint_authority_revoked: bool,
    /// Require the freeze authority to be revoked (nobody can freeze your
    /// token account — the classic honeypot lever). pump.fun tokens always
    /// pass; this bites for Raydium-native launches.
    pub require_freeze_authority_revoked: bool,
    /// Sell-simulation gate (GAP-MAP P1): before entering, simulate the
    /// venue's SELL instruction with `simulateTransaction` and refuse tokens
    /// whose sell path is broken — the real honeypot check that supersedes
    /// "freeze authority present = warning". Costs one extra RPC round trip
    /// per candidate; turn off only for maximum-speed profiles.
    pub simulate_sell: bool,
    /// Treat an inconclusive or missing sell probe as a refusal
    /// (`SELL_PROBE_UNKNOWN`) instead of a skip. Defaults to on when
    /// `SNIPER_STRICT_GATES=1` and `SNIPER_REQUIRE_SELL_PROBE` is unset.
    pub require_sell_probe: bool,
    /// Concentration gate: reject when the creator's opening buy exceeds
    /// this many SOL (`0` = off). Only PumpPortal reports it.
    pub max_creator_initial_buy_sol: f64,
    /// Concentration gate for AMM launches: the fraction of the total supply
    /// that must sit inside the pool (`0` = off, e.g. `0.5` = at least half
    /// the supply is pooled; less means the rest can be dumped on you).
    pub min_pool_supply_fraction: f64,
    /// Holder gate (GAP-MAP P1): reject when any single NON-infrastructure
    /// holder controls more than this percent of the supply (`0` = off).
    /// Infrastructure accounts (bonding curve, pool, AMM vaults, burn) are
    /// excluded by the data layer before evaluation. Off by default because
    /// holder-list ingestion lands with the data plane (P2); until a holder
    /// table is ingested, enabling this REFUSES every snapshot (an enabled
    /// gate with no data fails closed, regardless of strict_gates).
    pub max_top_holder_pct: f64,
    /// Bundler gate (GAP-MAP P1): reject when the fraction of first-slot
    /// buyers flagged as bundler-coordinated reaches this ratio (`0` = off,
    /// e.g. `0.5` = refuse when half or more of the opening buyers look
    /// bundled). Same enablement note as `max_top_holder_pct`.
    pub max_bundler_ratio: f64,
    /// Reject when the market snapshot (curve/pool read) used for the
    /// decision is older than this at submission time.
    pub max_snapshot_age_ms: u64,
    /// Strict gates: when a gate cannot be evaluated because the protocol /
    /// feed does not expose the datum, REJECT instead of skipping the gate.
    pub strict_gates: bool,
    /// Exit hardening -------------------------------------------------------
    /// Force an exit when a position's mark price could not be refreshed for
    /// this many seconds (`0` = off). A blind exit at unknown price is the
    /// last resort, hence off by default.
    pub stale_position_exit_secs: i64,
    /// Minimum seconds between two exit attempts for the same position after
    /// a FAILED exit (prevents hammering the chain every sweep).
    pub exit_retry_backoff_secs: u64,
    /// Close (without selling) positions whose ENTRY provably never landed
    /// according to the execution ledger (failed / expired attempts).
    pub failed_entry_cleanup: bool,
    /// Advanced exit policy (GAP-MAP v2 P2): laddered take-profit,
    /// break-even stop, dev-sell trigger. Absent = the feature is inert and
    /// behaviour is exactly the classic single-TP/SL/trailing engine.
    #[serde(default)]
    pub advanced_exit: Option<AdvancedExitConfig>,
    /// Launch dataset recording (Batch 02 recorder, Batch 07 runtime):
    /// when true, the server spawns a `module-sniper` dataset `Recorder`,
    /// attaches its sink to the sniper (`Sniper::with_recorder`) and seals
    /// the manifest on graceful shutdown. Recording observes launches
    /// before any trading gate, so a capture run can leave every trading
    /// flag off. `LIVE_DATASET_CAPTURE=1` also enables it (the capture
    /// script's contract).
    pub record_launch_dataset: bool,
    /// Output directory for the recorded dataset (`DATASET_DIR`). Required
    /// when `record_launch_dataset` is on; there is no safe default that
    /// could silently write into the working tree.
    pub launch_dataset_dir: String,
    /// Optional dataset id; empty lets the recorder derive one.
    pub launch_dataset_id: String,
    /// Recorder chunk rotation: maximum records per chunk file.
    pub launch_dataset_chunk_max_records: usize,
    /// Recorder chunk rotation: maximum bytes per chunk file.
    pub launch_dataset_chunk_max_bytes: usize,
    /// Recorder channel capacity between the sniper and the writer task.
    pub launch_dataset_channel_capacity: usize,
    /// Part A — bonding-curve → AMM migration watcher (progress %, final
    /// stretch, PumpSwap `CreatePool` after completion, per-mint cooldown).
    pub migration: MigrationWatchConfig,
    /// Part A — social signal intake (contract-address extraction from
    /// X/Telegram). Signals are CANDIDATES, never authority to trade.
    pub social: SocialSignalConfig,
    /// Part A — third-party risk intelligence providers. Every provider is
    /// OFF by default and must be explicitly verified before use.
    pub risk_intel: RiskIntelConfig,
}

/// Part A — migration watcher (`[sniper.migration]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MigrationWatchConfig {
    pub enabled: bool,
    /// Poll the bonding curve this often while watching (milliseconds).
    pub poll_interval_ms: u64,
    /// Curve-progress percentage at which the "final stretch" watcher arms.
    pub final_stretch_pct: u8,
    /// After the curve completes, watch for the PumpSwap `CreatePool`
    /// instruction for this long before giving up (seconds).
    pub pool_watch_secs: u64,
    /// Minimum seconds between two migration actions on the SAME mint.
    pub per_mint_cooldown_secs: u64,
    /// Act on a completed migration (route the entry to the new pool).
    /// Off = observe and report only.
    pub act_on_migration: bool,
}

impl Default for MigrationWatchConfig {
    fn default() -> Self {
        MigrationWatchConfig {
            enabled: false,
            poll_interval_ms: 500,
            final_stretch_pct: 90,
            pool_watch_secs: 120,
            per_mint_cooldown_secs: 60,
            act_on_migration: false,
        }
    }
}

/// Part A — one social source. `layout_verified` gates the parser: an
/// unverified feed shape is refused, never guessed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocialSourceConfig {
    /// `x_feed` or `telegram_channels`.
    pub kind: String,
    pub enabled: bool,
    /// Endpoint / channel handle. Empty = refuse.
    pub target: String,
    /// Environment variable holding the credential, when one is needed.
    pub credential_env: String,
    /// The feed's payload shape was verified against current docs or a
    /// recorded fixture. `false` = the source refuses to parse.
    pub layout_verified: bool,
    pub poll_interval_secs: u64,
}

impl Default for SocialSourceConfig {
    fn default() -> Self {
        SocialSourceConfig {
            kind: String::new(),
            enabled: false,
            target: String::new(),
            credential_env: String::new(),
            layout_verified: false,
            poll_interval_secs: 15,
        }
    }
}

/// Part A — social signals (`[sniper.social]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SocialSignalConfig {
    pub enabled: bool,
    pub sources: Vec<SocialSourceConfig>,
    /// Maximum age of a social post for its contract address to be a
    /// candidate (seconds).
    pub max_post_age_secs: u64,
    /// A extracted mint must still pass EVERY sniper gate; a social mention
    /// never bypasses risk. This flag exists only to make that explicit in
    /// config review — validation refuses `false`.
    pub require_all_gates: bool,
}

impl Default for SocialSignalConfig {
    fn default() -> Self {
        SocialSignalConfig {
            enabled: false,
            sources: Vec::new(),
            max_post_age_secs: 120,
            require_all_gates: true,
        }
    }
}

/// Part A — one risk-intelligence provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskIntelProviderConfig {
    /// `rugcheck`, `goplus`, `birdeye` or `dexscreener`.
    pub name: String,
    pub enabled: bool,
    /// API base URL. Empty = refuse (no built-in vendor guess).
    pub base_url: String,
    pub api_key_env: String,
    /// Response schema verified against current docs or a stored fixture.
    pub layout_verified: bool,
    pub timeout_ms: u64,
    /// Consecutive failures before the provider is shed.
    pub breaker_failure_threshold: u32,
    pub breaker_open_ms: u64,
}

impl Default for RiskIntelProviderConfig {
    fn default() -> Self {
        RiskIntelProviderConfig {
            name: String::new(),
            enabled: false,
            base_url: String::new(),
            api_key_env: String::new(),
            layout_verified: false,
            timeout_ms: 2_000,
            breaker_failure_threshold: 3,
            breaker_open_ms: 30_000,
        }
    }
}

/// Part A — risk intelligence (`[sniper.risk_intel]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskIntelConfig {
    pub providers: Vec<RiskIntelProviderConfig>,
    /// When an ENABLED provider cannot answer, treat the gate as failed
    /// (refuse the entry) rather than skipping it. Defaults to on: an
    /// enabled check that silently passes is worse than no check.
    pub fail_closed: bool,
    /// Cache a provider verdict for this many seconds (`0` = no cache).
    pub verdict_ttl_secs: u64,
}

impl Default for RiskIntelConfig {
    fn default() -> Self {
        RiskIntelConfig {
            providers: Vec::new(),
            fail_closed: true,
            verdict_ttl_secs: 60,
        }
    }
}

/// One rung of the advanced take-profit ladder (GAP-MAP v2 P2).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TpLevelConfig {
    /// Fire when `mark >= avg_entry * trigger_multiple` (e.g. `2.0` = +100%).
    /// Values <= 1.0 are pruned by the policy engine.
    pub trigger_multiple: f64,
    /// Fraction of the CURRENT position sold at this rung (clamped to [0, 1]).
    pub sell_fraction: f64,
}

/// Break-even stop rule (GAP-MAP v2 P2): arms once the high-water mark
/// reaches `activation_multiple` × entry, then stops out at entry ×
/// (1 + `buffer`) so a winning trade cannot turn into a loss.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BreakEvenRuleConfig {
    /// High-water multiple that arms the stop (e.g. `1.5` = +50%).
    pub activation_multiple: f64,
    /// Fraction above entry for the armed stop (e.g. `0.02`).
    pub buffer: f64,
}

/// The advanced exit policy block (GAP-MAP v2 P2). Every field defaults
/// off/empty; an empty block is a no-op by design.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AdvancedExitConfig {
    /// Take-profit ladder rungs, fired in ascending trigger order.
    pub ladder: Vec<TpLevelConfig>,
    /// Break-even stop (None = off).
    pub break_even: Option<BreakEvenRuleConfig>,
    /// Flatten when a creator/dev sell was observed within this many seconds
    /// (`0` = off). Signals arrive from the risk_intel layer.
    pub dev_sell_ttl_secs: u64,
}

impl Default for SniperConfig {
    fn default() -> Self {
        SniperConfig {
            enabled: false,
            buy_sol: 0.01,
            slippage_pct: 15.0,
            use_pumpportal: true,
            pumpportal_ws_url: "wss://pumpportal.fun/api/data".into(),
            pumpportal_api_key: None,
            use_log_subscription: true,
            use_transaction_subscribe: false,
            trade_pumpswap: true,
            trade_raydium: true,
            trade_raydium_cpmm: false,
            trade_raydium_launchlab: false,
            use_jupiter_fallback: true,
            take_profit_pct: Some(1.0),
            stop_loss_pct: Some(0.3),
            trailing_stop_pct: Some(0.25),
            max_hold_secs: Some(3600),
            take_profit_sell_fraction: 1.0,
            monitor_positions: true,
            pump_extra_accounts: Vec::new(),
            pump_append_bonding_curve_v2: true,
            pump_learn_account_layout: true,
            pump_layout_file: "data/pump_account_layout.json".into(),
            max_entry_latency_ms: 1000,
            max_launch_age_secs: 30,
            creator_denylist: Vec::new(),
            keyword_denylist: vec![
                "rug".into(),
                "scam".into(),
                "honeypot".into(),
                "test".into(),
            ],
            slippage_mode: "fixed".into(),
            pumpswap_slippage_pct: None,
            raydium_slippage_pct: None,
            raydium_cpmm_slippage_pct: None,
            raydium_launchlab_slippage_pct: None,
            slippage_overrides_bps: std::collections::BTreeMap::new(),
            max_price_impact_bps: 2_500,
            max_entry_fee_lamports: 0,
            min_liquidity_sol: 0.0,
            require_mint_authority_revoked: false,
            require_freeze_authority_revoked: true,
            simulate_sell: true,
            require_sell_probe: false,
            max_creator_initial_buy_sol: 0.0,
            min_pool_supply_fraction: 0.0,
            max_top_holder_pct: 0.0,
            max_bundler_ratio: 0.0,
            max_snapshot_age_ms: 2_000,
            strict_gates: false,
            stale_position_exit_secs: 0,
            exit_retry_backoff_secs: 10,
            failed_entry_cleanup: true,
            advanced_exit: None,
            record_launch_dataset: false,
            launch_dataset_dir: String::new(),
            launch_dataset_id: String::new(),
            launch_dataset_chunk_max_records: 1_000,
            launch_dataset_chunk_max_bytes: 4 * 1024 * 1024,
            launch_dataset_channel_capacity: 1_024,
            migration: MigrationWatchConfig::default(),
            social: SocialSignalConfig::default(),
            risk_intel: RiskIntelConfig::default(),
        }
    }
}

impl SniperConfig {
    /// Normalised slippage mode (`fixed` | `liquidity_aware` | `price_impact`).
    pub fn slippage_mode_normalized(&self) -> String {
        self.slippage_mode
            .trim()
            .to_ascii_lowercase()
            .replace('-', "_")
    }
}

/// One wallet that Module 2 mirrors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyWallet {
    pub address: String,
    /// Optional human label shown in Telegram alerts.
    pub label: Option<String>,
    /// Spend this fixed amount of SOL per mirrored buy. If `None`, size
    /// proportionally from `copy_fraction_of_their_size`.
    pub fixed_sol: Option<f64>,
    /// Fraction of the whale's SOL size to mirror (0.05 == 5%).
    pub fraction_of_their_size: f64,
    /// Ceiling for the proportional size, in SOL.
    pub max_sol: f64,
    /// Floor: ignore buys smaller than this many SOL.
    pub min_sol: f64,
    /// Only mirror buys (`true`) or also mirror their sells (`false`).
    pub buys_only: bool,
    /// Per-wallet slippage override in percent.
    pub slippage_pct: Option<f64>,
    /// Skip if our node sees the trade later than this (we would be too late).
    pub max_staleness_secs: i64,
    /// Operator pause: keep following (events are still observed, counted
    /// and reconciled) but mirror nothing new. Hot-reloadable.
    pub paused: bool,
    /// Cap on the open exposure mirrored from THIS leader, in SOL (`0` =
    /// only the global `risk.copy_max_leader_exposure_quote` applies).
    pub max_exposure_sol: f64,
    /// Max simultaneously open positions mirrored from THIS leader
    /// (`0` = no per-leader limit).
    pub max_open_positions: usize,
}

impl Default for CopyWallet {
    fn default() -> Self {
        CopyWallet {
            address: String::new(),
            label: None,
            fixed_sol: None,
            fraction_of_their_size: 0.05,
            max_sol: 0.25,
            min_sol: 0.05,
            buys_only: false,
            slippage_pct: None,
            max_staleness_secs: 20,
            paused: false,
            max_exposure_sol: 0.0,
            max_open_positions: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CopyConfig {
    pub enabled: bool,
    pub wallets: Vec<CopyWallet>,
    /// Preferred feed: `pumpportal` (easiest), `transaction_subscribe`
    /// (fastest, needs Geyser) or `logs_poll` (works on any RPC).
    pub feed: String,
    /// Poll interval for the `logs_poll` fallback feed.
    pub poll_interval_ms: u64,
    /// How many recent signatures to fetch per poll.
    pub poll_signature_limit: usize,
    pub slippage_pct: f64,
    /// Also close our position when the whale sells (only if we still hold).
    pub mirror_exits: bool,
    /// Sell our whole position when the whale sells, even if they sell part.
    pub full_exit_on_their_exit: bool,
    /// Ignore whale trades on tokens we already hold from Module 1.
    pub skip_if_sniper_holds: bool,
    /// Never mirror a buy on a token older than this (seconds since launch).
    pub max_token_age_secs: Option<i64>,
    /// Venues we know how to decode. Anything else is logged and skipped.
    pub decode_pumpfun: bool,
    pub decode_pumpswap: bool,
    pub decode_raydium: bool,
    pub decode_jupiter: bool,
    /// Global ceiling on how old a leader trade may be when the pipeline
    /// picks it up (seconds since the chain/source produced it, falling back
    /// to local observation). A wallet's `max_staleness_secs` can only
    /// tighten this. `0` = off.
    pub max_event_age_secs: i64,
    /// Reject a leader event that arrives BEHIND that leader's newest
    /// processed slot (`OUT_OF_ORDER`) instead of mirroring it late.
    pub strict_ordering: bool,
    /// Global cap on one mirrored buy in SOL, applied after the per-wallet
    /// rule (`0` = off).
    pub max_sol_per_trade: f64,
    /// Global cap on one mirrored buy as a fraction of the spendable balance
    /// (`0` = off, `1` = the whole balance).
    pub max_balance_fraction: f64,
    /// Mirrors smaller than this many SOL are not worth a transaction fee
    /// and are refused as dust (`0` = off).
    pub min_mirror_sol: f64,
    /// How often leader activity is reconciled against our mirrored
    /// positions (seconds; `0` = never).
    pub reconcile_interval_secs: u64,
    /// When reconciliation finds a leader that fully exited a mint we still
    /// hold, sell through the normal mirrored-exit path. Off = flag only.
    pub reconcile_auto_exit: bool,
    /// After a restart, re-seed the dedup facade from the durable
    /// processed-event journal this far back (hours; `0` = off).
    pub recovery_lookback_hours: i64,
    /// Part A — durable feed replay: persist the per-leader signature cursor
    /// so a reconnect/restart resumes AFTER the last processed signature
    /// instead of re-mirroring history or silently skipping a gap.
    pub durable_replay: bool,
    /// Part A — leader discovery / scoring (realized PnL only).
    pub discovery: CopyDiscoveryConfig,
    /// Part A — tenant tracked-wallet registry (`wallet_tracker`, 0084).
    pub wallet_tracker: WalletTrackerConfig,
}

/// Part A — leader discovery (`[copy.discovery]`).
///
/// Ranking uses REALIZED PnL from closed round trips only. A wallet below
/// `min_samples` is never ranked, and wash/self-transfer patterns are
/// excluded before scoring. Discovery only PROPOSES wallets; following one
/// still goes through the tenant's own copy configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CopyDiscoveryConfig {
    pub enabled: bool,
    /// Recompute leader stats this often (seconds; `0` = never).
    pub refresh_interval_secs: u64,
    /// Closed round trips required before a wallet may be scored/ranked.
    pub min_samples: u32,
    /// Scoring windows. Vocabulary: `7d`, `30d`, `90d`, `all`.
    pub windows: Vec<String>,
    /// Exclude round trips whose legs look like self-transfers / wash trades.
    pub exclude_wash: bool,
    /// A round trip whose two legs are closer together than this is treated
    /// as wash-like (seconds).
    pub wash_min_hold_secs: u64,
    /// Maximum candidates returned by one discovery query.
    pub max_candidates: u32,
    /// Scoring recipe version, persisted with every derived row so a formula
    /// change cannot silently restate history.
    pub method_version: String,
}

impl Default for CopyDiscoveryConfig {
    fn default() -> Self {
        CopyDiscoveryConfig {
            enabled: false,
            refresh_interval_secs: 900,
            min_samples: 20,
            windows: vec!["7d".into(), "30d".into()],
            exclude_wash: true,
            wash_min_hold_secs: 3,
            max_candidates: 50,
            method_version: "leader-score-v1".into(),
        }
    }
}

/// Part A — tracked-wallet registry (`[copy.wallet_tracker]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WalletTrackerConfig {
    /// Mirror the tenant's watch list into `wallet_tracker` and resume from
    /// its durable cursor. Off = the configured `copy.wallets` list only.
    pub enabled: bool,
    /// Persist the replay cursor after every processed signature.
    pub persist_cursor: bool,
    /// How far back a FIRST observation may look (seconds). A wallet with no
    /// cursor never replays unlimited history.
    pub initial_lookback_secs: u64,
}

impl Default for WalletTrackerConfig {
    fn default() -> Self {
        WalletTrackerConfig {
            enabled: false,
            persist_cursor: true,
            initial_lookback_secs: 300,
        }
    }
}

impl Default for CopyConfig {
    fn default() -> Self {
        CopyConfig {
            enabled: false,
            wallets: Vec::new(),
            // Part A: the Geyser push feed is the default (lowest latency,
            // exact amounts, slot truth). PumpPortal is now OPT-IN — it only
            // sees trades its indexer carries and reports no slot. Without a
            // `network.geyser_ws_url` the feed degrades to `logs_poll`, which
            // works on any RPC, so the default is never a silent no-op.
            feed: "transaction_subscribe".into(),
            poll_interval_ms: 2_000,
            poll_signature_limit: 25,
            slippage_pct: 20.0,
            mirror_exits: true,
            full_exit_on_their_exit: true,
            skip_if_sniper_holds: false,
            max_token_age_secs: None,
            decode_pumpfun: true,
            decode_pumpswap: true,
            decode_raydium: true,
            decode_jupiter: true,
            max_event_age_secs: 30,
            strict_ordering: false,
            max_sol_per_trade: 0.0,
            max_balance_fraction: 0.0,
            min_mirror_sol: 0.0,
            reconcile_interval_secs: 60,
            reconcile_auto_exit: false,
            recovery_lookback_hours: 24,
            durable_replay: true,
            discovery: CopyDiscoveryConfig::default(),
            wallet_tracker: WalletTrackerConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolymarketConfig {
    pub enabled: bool,
    pub clob_url: String,
    pub gamma_url: String,
    pub data_url: String,
    pub ws_url: String,
    pub chain_id: u64,
    /// EIP-712 domain version for the Exchange. Polymarket moved to `"2"`
    /// with the 2026-04-28 CLOB V2 cutover; `"1"` orders are rejected with
    /// `order_version_mismatch`.
    pub exchange_domain_version: String,
    /// V2 exchange contracts (Polygon). Override only if Polymarket moves again.
    pub exchange_address: String,
    pub neg_risk_exchange_address: String,
    pub collateral_address: String,
    pub conditional_tokens_address: String,
    /// Polygon JSON-RPC endpoint used to read on-chain CTF (ERC-1155)
    /// balances — the fill-SETTLEMENT truth behind reconciliation (§Q/§D).
    /// Empty disables the CTF check (venue API remains the order-lifecycle
    /// truth); an unreadable RPC is "could not read", never "no balance".
    pub ctf_rpc_url: String,
    /// 0 = EOA, 1 = Polymarket proxy wallet, 2 = Gnosis Safe, 3 = deposit wallet.
    pub signature_type: u8,
    /// Address that actually holds the funds (the `maker`). For `signature_type`
    /// 0 this is the EOA itself; for 1/2/3 it is the proxy/safe/deposit wallet.
    pub funder_address: Option<String>,
    pub order_type: String,
    /// USDC per order.
    pub stake_usd: f64,
    /// Order lifetime in seconds for GTD orders (ignored when order_type=GTC).
    pub expiration_secs: i64,
    /// Strategy: which signal set to run.
    pub strategy: String,
    /// Buy when the market price is at least this far below our fair value.
    pub min_edge: f64,
    /// Rescan the catalogue this often.
    pub scan_interval_secs: u64,
    /// How many markets to hold at once.
    pub max_open_markets: usize,
    /// Subscribe to the CLOB websocket for live prices.
    pub use_websocket: bool,
    /// Send the `/heartbeat` dead-man's-switch so the CLOB cancels our resting
    /// orders if this process dies.
    pub heartbeat: bool,
    pub heartbeat_interval_secs: u64,
    /// Builder code (bytes32 hex) if you route through a builder; zeros otherwise.
    pub builder_code: Option<String>,
    /// Keywords used by the simple `search` strategy.
    pub watch_keywords: Vec<String>,
    /// Order pipeline / lifecycle controls (TASK 4) ----------------------
    /// Reject a decision when the quoted spread (`ask - bid`) is wider than
    /// this (probability units, `0` = off).
    pub max_spread: f64,
    /// Reject a decision when the market's Gamma liquidity figure is below
    /// this many USDC (`0` = off).
    pub min_liquidity_usd: f64,
    /// Reject a decision whose quote is older than this many seconds (`0` =
    /// off; quotes without a timestamp are treated as fresh).
    pub quote_max_age_secs: i64,
    /// Reject a decision when the market resolves within this many seconds
    /// (`0` = off). Protects against entering minutes before settlement.
    pub min_time_to_resolution_secs: i64,
    /// Smallest order the engine will place, in outcome tokens (the CLOB's
    /// own minimum is 5 shares).
    pub min_order_size: f64,
    /// Poll the CLOB for the status of resting orders this often (seconds).
    pub order_poll_interval_secs: u64,
    /// Cancel a resting order that has not filled after this many seconds
    /// (`0` = never; GTD expiry still applies).
    pub order_ttl_secs: i64,
    /// Cancel + let the next scan re-quote a resting BUY whose price sits
    /// more than this far below the current best ask (probability units,
    /// `0` = off).
    pub reprice_threshold: f64,
    /// Compare local order state with the venue's open-order list this often
    /// (seconds, `0` = off).
    pub reconcile_interval_secs: u64,
    /// Cancel venue orders that are open for our API key but unknown
    /// locally (found by reconciliation). `false` = report only.
    pub reconcile_cancel_orphans: bool,
    /// Subscribe to the authenticated `user` websocket channel for order /
    /// trade events (needs API credentials; polling always runs as well).
    pub use_user_websocket: bool,
    /// Cancel every resting order when the module shuts down.
    pub cancel_on_shutdown: bool,
    /// Wallets whose Polymarket trades are mirrored (copy-follow).
    ///
    /// Empty (the default) means the copy engine is never constructed, so no
    /// leader feed is polled and no order is ever produced from one.
    #[serde(default)]
    pub copy_followed_wallets: Vec<String>,
    /// How often the leader-trade feed is polled for each followed wallet.
    #[serde(default = "default_copy_poll_secs")]
    pub copy_poll_interval_secs: u64,
    /// Copy sizing: mirror the leader's USDC stake times this multiplier
    /// (1.0 = same size). The result is still clamped by
    /// `copy_min_stake_usd` / `copy_max_stake_usd`.
    #[serde(default = "default_copy_size_multiplier")]
    pub copy_size_multiplier: f64,
    /// Floor on the USDC stake of ONE mirrored copy trade.
    #[serde(default = "default_copy_min_stake_usd")]
    pub copy_min_stake_usd: f64,
    /// Ceiling on the USDC stake of ONE mirrored copy trade.
    #[serde(default = "default_copy_max_stake_usd")]
    pub copy_max_stake_usd: f64,
    /// Never pay more than this price for a mirrored outcome token (the
    /// chase cap: leaders moving a thin book must not drag followers into
    /// 0.98s).
    #[serde(default = "default_copy_max_price")]
    pub copy_max_price: f64,
    /// Slippage tolerance over the leader's fill price, in basis points.
    #[serde(default = "default_copy_slippage_bps")]
    pub copy_slippage_tolerance_bps: u32,
}

impl Default for PolymarketConfig {
    fn default() -> Self {
        PolymarketConfig {
            enabled: false,
            clob_url: "https://clob.polymarket.com".into(),
            gamma_url: "https://gamma-api.polymarket.com".into(),
            data_url: "https://data-api.polymarket.com".into(),
            ws_url: "wss://ws-subscriptions-clob.polymarket.com/ws/".into(),
            chain_id: 137,
            exchange_domain_version: "2".into(),
            exchange_address: "0xE111180000d2663C0091e4f400237545B87B996B".into(),
            neg_risk_exchange_address: "0xe2222d279d744050d28e00520010520000310F59".into(),
            collateral_address: "0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB".into(),
            conditional_tokens_address: "0x4D97DCd97eC945f40cF65F87097ACe5EA0476045".into(),
            ctf_rpc_url: "https://polygon-rpc.com".into(),
            signature_type: 0,
            funder_address: None,
            order_type: "GTC".into(),
            stake_usd: 5.0,
            expiration_secs: 3600,
            strategy: "value".into(),
            min_edge: 0.03,
            scan_interval_secs: 60,
            max_open_markets: 5,
            use_websocket: true,
            heartbeat: true,
            heartbeat_interval_secs: 10,
            builder_code: None,
            watch_keywords: Vec::new(),
            max_spread: 0.10,
            min_liquidity_usd: 0.0,
            quote_max_age_secs: 120,
            min_time_to_resolution_secs: 3600,
            min_order_size: 5.0,
            order_poll_interval_secs: 15,
            order_ttl_secs: 0,
            reprice_threshold: 0.0,
            reconcile_interval_secs: 60,
            reconcile_cancel_orphans: false,
            use_user_websocket: true,
            cancel_on_shutdown: true,
            copy_followed_wallets: Vec::new(),
            copy_poll_interval_secs: default_copy_poll_secs(),
            copy_size_multiplier: default_copy_size_multiplier(),
            copy_min_stake_usd: default_copy_min_stake_usd(),
            copy_max_stake_usd: default_copy_max_stake_usd(),
            copy_max_price: default_copy_max_price(),
            copy_slippage_tolerance_bps: default_copy_slippage_bps(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContractConfig {
    /// Deployed program id of `programs/staking-suite`.
    pub program_id: Option<String>,
    /// Mint the program manages (created by `initialize`).
    pub token_mint: Option<String>,
    pub token_name: String,
    pub token_symbol: String,
    pub token_decimals: u8,
    pub token_supply: u64,
    /// Protocol fee taken on staking deposits, in basis points.
    pub fee_bps: u16,
    /// Where fees are swept to.
    pub fee_treasury: Option<String>,
    /// Annual reward rate in basis points (1000 == 10%).
    pub reward_apy_bps: u64,
    /// Minimum stake, in whole tokens.
    pub min_stake_amount: u64,
    /// Cooldown before an unstake settles, in seconds.
    pub unstake_delay_secs: i64,
    /// Keypair allowed to run admin instructions.
    pub admin_pubkey: Option<String>,
    /// Emit the instructions the CLI should send (no signing) when true.
    pub dry_run: bool,
}

impl Default for ContractConfig {
    fn default() -> Self {
        ContractConfig {
            program_id: None,
            token_mint: None,
            token_name: "Sniper Suite Token".into(),
            token_symbol: "SNPR".into(),
            token_decimals: 9,
            token_supply: 1_000_000_000,
            fee_bps: 100,
            fee_treasury: None,
            reward_apy_bps: 1_000,
            min_stake_amount: 1,
            unstake_delay_secs: 86_400,
            admin_pubkey: None,
            dry_run: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelegramConfig {
    pub enabled: bool,
    /// Bot token comes from `TELOXIDE_TOKEN` / `TELEGRAM_BOT_TOKEN`.
    pub bot_token_env: String,
    /// Only these chat ids may issue control commands.
    pub allowed_chat_ids: Vec<i64>,
    /// Only these user ids may issue control commands (checked first).
    /// Equivalent to the `operator` role in `[auth]`.
    pub allowed_user_ids: Vec<i64>,
    /// Telegram user ids with full owner rights (emergency stop, mode
    /// changes). Empty => `allowed_user_ids` members are treated as owners
    /// (backward compatible with single-operator setups).
    pub owner_user_ids: Vec<i64>,
    /// Telegram user ids limited to read-only commands (status, positions,
    /// health). Allowed users always keep their control rights.
    pub readonly_user_ids: Vec<i64>,
    /// Chat that receives alerts. Defaults to the first allowed chat id.
    pub alert_chat_id: Option<i64>,
    pub poll_interval_secs: u64,
    pub parse_mode: String,
    /// Minimum seconds between two alerts of the same kind (anti-spam).
    pub alert_cooldown_secs: i64,
    /// Never send more than this many alerts per minute.
    pub max_alerts_per_minute: u32,
    /// Send a trade alert for every fill.
    pub alert_on_fill: bool,
    /// Send an alert when the risk engine rejects an order.
    pub alert_on_risk_reject: bool,
    /// Send an alert when a module's websocket drops.
    pub alert_on_disconnect: bool,
    /// Send an alert when the daily loss limit trips.
    pub alert_on_loss_limit: bool,
    /// Send an hourly summary of PnL and open positions.
    pub hourly_summary: bool,
    /// Message prefix, useful when several bots share a chat.
    pub prefix: String,
    /// Telegram trade console (Batch 04 commands, Batch 07 wiring): attach
    /// the consent-gated `/buy` + `/sell` console to the bot. Default OFF.
    /// Attaching additionally requires a database, the deployment
    /// organization, the Batch 04 trade tables, and the dedicated lamport
    /// caps below; every missing piece leaves the bot notify/control-only.
    pub trading_enabled: bool,
    /// Hard cap for ONE Telegram buy, in lamports. `0` = trading cannot
    /// attach (fail-closed); the console's per-org limit provider also
    /// refuses while this is zero.
    pub trading_max_order_lamports: u64,
    /// Hard cap for Telegram buys per rolling day, in lamports. `0` =
    /// trading cannot attach (fail-closed). Must be >= the per-order cap.
    pub trading_daily_cap_lamports: u64,
    /// Part A — default UI language for a user with no stored preference.
    /// Vocabulary: `en`, `bn`. Both locale files must carry identical keys.
    pub default_language: String,
    /// Part A — the token-card / paste-CA panel. Read-only market data plus
    /// the SAME consent-gated trade console; it adds no new money path.
    pub panel_enabled: bool,
    /// Part A — maximum age (seconds) of a persisted candle observation the
    /// panel may show. `0` = never show cached market figures (mint only).
    /// A stale or gap-fill candle is refused, never rendered as current.
    pub panel_max_age_secs: u64,
    /// Part A — lifetime of a signed callback payload (seconds). A tap on an
    /// expired button is refused, never replayed.
    pub callback_ttl_secs: u64,
    /// Part A — callback taps allowed per user per minute (`0` = refuse all
    /// callbacks, fail-closed).
    pub callback_rate_limit_per_min: u32,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        TelegramConfig {
            enabled: false,
            bot_token_env: "TELEGRAM_BOT_TOKEN".into(),
            allowed_chat_ids: Vec::new(),
            allowed_user_ids: Vec::new(),
            owner_user_ids: Vec::new(),
            readonly_user_ids: Vec::new(),
            alert_chat_id: None,
            poll_interval_secs: 2,
            parse_mode: "HTML".into(),
            alert_cooldown_secs: 5,
            max_alerts_per_minute: 20,
            alert_on_fill: true,
            alert_on_risk_reject: true,
            alert_on_disconnect: true,
            alert_on_loss_limit: true,
            hourly_summary: true,
            prefix: String::new(),
            trading_enabled: false,
            trading_max_order_lamports: 0,
            trading_daily_cap_lamports: 0,
            default_language: "en".into(),
            panel_enabled: false,
            panel_max_age_secs: 300,
            callback_ttl_secs: 120,
            callback_rate_limit_per_min: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiConfig {
    pub enabled: bool,
    pub bind_host: String,
    pub bind_port: u16,
    /// Shared secret required in the `x-api-key` header for mutating routes.
    /// Read from `API_KEY` when empty.
    pub api_key_env: String,
    pub cors_origins: Vec<String>,
    /// CIDRs allowed to supply client-IP headers; empty trusts no proxy.
    pub trusted_proxies: Vec<String>,
    /// Serve the embedded single-file dashboard at `/`.
    pub serve_dashboard: bool,
    /// Per-principal (or per-IP when unauthenticated) request budget, in
    /// requests per minute. `0` disables limiting.
    pub rate_limit_rpm: u32,
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig {
            enabled: true,
            // Safe default: bind to loopback only. To expose the control plane
            // on a reachable interface (e.g. "0.0.0.0" in a container) you MUST
            // also set an API key — the server refuses to start otherwise.
            bind_host: "127.0.0.1".into(),
            bind_port: 8080,
            api_key_env: "API_KEY".into(),
            cors_origins: vec!["*".into()],
            trusted_proxies: Vec::new(),
            serve_dashboard: true,
            rate_limit_rpm: 600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub data_dir: String,
    pub trades_file: String,
    pub positions_file: String,
    pub events_file: String,
    /// Flush the journal at least this often.
    pub flush_interval_ms: u64,
    /// Trim the in-memory event ring buffer to this many entries.
    pub max_events_in_memory: usize,
    /// Trim the in-memory trade list to this many entries.
    pub max_trades_in_memory: usize,
    /// Hard cap on the in-memory de-duplication sets and cooldown maps
    /// (seen launches, seen signatures, last-exit / last-copy timestamps).
    /// Prevents unbounded memory growth over long runs; the oldest entries
    /// are evicted once the cap is exceeded.
    pub max_dedup_entries: usize,
    /// Where deduplication keys live: `memory` (process-lifetime only),
    /// `redis` (shared window, survives restarts while Redis retains data)
    /// or `postgres` (durable, survives restarts — the production choice).
    /// With `redis`/`postgres` an in-memory L1 still fronts every lookup.
    pub dedup_backend: String,
    /// TTL for durable dedup keys (0 = keep forever). Signatures and launch
    /// mints older than this can never re-appear on a live feed.
    pub dedup_ttl_secs: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            data_dir: "data".into(),
            trades_file: "trades.jsonl".into(),
            positions_file: "positions.jsonl".into(),
            events_file: "events.jsonl".into(),
            flush_interval_ms: 1_000,
            max_events_in_memory: 2_000,
            max_trades_in_memory: 1_000,
            max_dedup_entries: 100_000,
            dedup_backend: "memory".into(),
            dedup_ttl_secs: 7 * 24 * 3600,
        }
    }
}

/// Logging, metrics and health-probe settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObservabilityConfig {
    /// Base log level (`error`/`warn`/`info`/`debug`/`trace`) used when the
    /// `RUST_LOG` environment variable is not set. `RUST_LOG` always wins so
    /// operators can override without editing files.
    pub log_level: String,
    /// Log format: `text` (human-readable, development) or `json` (structured,
    /// production log pipelines).
    pub log_format: String,
    /// Serve `GET /metrics` (Prometheus text format) and record HTTP request
    /// metrics. Event/state/rpc instrumentation is cheap and always on; this
    /// flag controls the exposition surface.
    pub metrics_enabled: bool,
    /// How often the state sampler refreshes gauges and health components.
    pub sample_interval_ms: u64,
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        ObservabilityConfig {
            log_level: "info".into(),
            log_format: "text".into(),
            metrics_enabled: true,
            sample_interval_ms: 5_000,
        }
    }
}

/// TASK 5 — the global risk / accounting layer (`docs/GLOBAL-RISK.md`).
///
/// Every limit is expressed in the REFERENCE currency (`reference_asset`,
/// default `USD`); native quote figures (SOL, USDC) are converted with the
/// operator-configured `reference_rates`. The suite fetches no prices for
/// this: a quote asset with open exposure but no rate makes every
/// reference-denominated check fail closed (`reference_rate_missing`).
/// Every limit defaults to `0` = off, so an unconfigured suite behaves as
/// before TASK 5.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalRiskConfig {
    /// Label of the reference currency the limits and the portfolio view
    /// are denominated in.
    pub reference_asset: String,
    /// Reference rate per quote asset (`quote → reference`), e.g.
    /// `SOL = 150.0`, `USDC = 1.0`. Operator-maintained; audited on reload.
    pub reference_rates: HashMap<String, f64>,
    /// Operator-declared capital base in reference units. Backs capital
    /// utilization and `max_drawdown_pct`. `0` = unknown.
    pub capital_base_ref: f64,
    /// Cap on total open exposure across every module (0 = off).
    pub max_portfolio_exposure_ref: f64,
    /// Cap on open exposure per wallet (0 = off).
    pub max_wallet_exposure_ref: f64,
    /// Cap on open exposure per venue (0 = off).
    pub max_venue_exposure_ref: f64,
    /// Cap on open exposure per strategy label (0 = off).
    pub max_strategy_exposure_ref: f64,
    /// Cap on open exposure per base asset (0 = off).
    pub max_asset_exposure_ref: f64,
    /// Cap on open aggregated positions across every module (0 = off).
    pub max_open_positions: usize,
    /// Cap on one order's notional (0 = off).
    pub max_order_notional_ref: f64,
    /// Stop opening once today's net realized loss reaches this (0 = off).
    pub max_daily_loss_ref: f64,
    /// Stop opening once the drawdown from the realized peak (incl.
    /// unrealized) reaches this absolute figure (0 = off).
    pub max_drawdown_ref: f64,
    /// Same, as a fraction of `capital_base_ref` (0 = off; needs the base).
    pub max_drawdown_pct: f64,
    /// Venues refused for NEW entries (`Venue::as_str` names, e.g.
    /// `polymarket`, `pump.fun`). Exits keep running.
    pub killed_venues: Vec<String>,
    /// Strategy labels refused for NEW entries (`sniper`, `copy:<leader>`,
    /// the Polymarket strategy name).
    pub killed_strategies: Vec<String>,
    /// How often the server reconciles module positions / trades against
    /// the global ledger (seconds; 0 = only at startup).
    pub accounting_reconcile_interval_secs: u64,
    /// How long an accepted-but-not-yet-settled entry keeps its aggregate
    /// capacity reserved (seconds). Too short and two concurrent entries can
    /// both pass a cap; too long and a crashed attempt holds capacity hostage.
    /// Must exceed the worst-case confirmation window of the slowest venue.
    pub entry_reservation_ttl_secs: u64,
}

impl Default for GlobalRiskConfig {
    fn default() -> Self {
        GlobalRiskConfig {
            reference_asset: "USD".into(),
            reference_rates: HashMap::from([("USDC".to_string(), 1.0)]),
            capital_base_ref: 0.0,
            max_portfolio_exposure_ref: 0.0,
            max_wallet_exposure_ref: 0.0,
            max_venue_exposure_ref: 0.0,
            max_strategy_exposure_ref: 0.0,
            max_asset_exposure_ref: 0.0,
            max_open_positions: 0,
            max_order_notional_ref: 0.0,
            max_daily_loss_ref: 0.0,
            max_drawdown_ref: 0.0,
            max_drawdown_pct: 0.0,
            killed_venues: Vec::new(),
            killed_strategies: Vec::new(),
            accounting_reconcile_interval_secs: 60,
            entry_reservation_ttl_secs: 300,
        }
    }
}

impl GlobalRiskConfig {
    /// `killed_venues` parsed (unknown names are rejected by validation).
    pub fn killed_venue_list(&self) -> Vec<Venue> {
        self.killed_venues
            .iter()
            .filter_map(|v| Venue::parse(v.trim()))
            .collect()
    }

    /// True when any limit that needs a reference conversion is on.
    pub fn needs_reference_rates(&self) -> bool {
        self.max_portfolio_exposure_ref > 0.0
            || self.max_wallet_exposure_ref > 0.0
            || self.max_venue_exposure_ref > 0.0
            || self.max_strategy_exposure_ref > 0.0
            || self.max_asset_exposure_ref > 0.0
            || self.max_order_notional_ref > 0.0
            || self.max_daily_loss_ref > 0.0
            || self.effective_drawdown_limit().is_some()
    }

    /// The drawdown limit in reference units: the tighter of the absolute
    /// figure and `capital_base_ref × max_drawdown_pct`; `None` when off.
    pub fn effective_drawdown_limit(&self) -> Option<f64> {
        let abs = (self.max_drawdown_ref > 0.0).then_some(self.max_drawdown_ref);
        let pct = (self.max_drawdown_pct > 0.0 && self.capital_base_ref > 0.0)
            .then_some(self.capital_base_ref * self.max_drawdown_pct);
        match (abs, pct) {
            (Some(a), Some(p)) => Some(a.min(p)),
            (Some(a), None) => Some(a),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        }
    }
}

/// Reconciliation & crash recovery (Prompt 2 §H): startup gate behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecoveryConfig {
    /// Seconds to run the reconciliation worker over pending claims BEFORE
    /// trading modules start (0 = do not wait; the blocking rule below still
    /// applies to whatever remains unresolved).
    pub startup_reconcile_secs: u64,
    /// Claim batch size per worker pass during the startup window.
    pub startup_batch: i64,
    /// Disable the trading modules associated with actively unresolved
    /// (pending/in_progress) reconciliation claims until an operator
    /// re-enables them. A module must never trade on state the venue has
    /// not confirmed. Claims already parked for operators (`failed` after
    /// max attempts) do not re-block on every restart — they were alerted
    /// when parked.
    pub block_modules_on_unresolved: bool,
    /// How often open LIVE Solana positions are re-verified against their
    /// aggregated on-chain balance (a safety net behind per-execution claims,
    /// not the primary control). Clamped to a 30 s floor.
    pub position_recheck_interval_secs: u64,
    /// Journal a durable intent BEFORE every money-moving broadcast (§I
    /// crash point C). One extra local INSERT per execution buys evidence
    /// when the process dies between broadcast and any other durable trace;
    /// orphaned intents are reconciled (never resubmitted) and gate their
    /// symbol. Default on: safety over a sub-millisecond of latency.
    pub intent_journal: bool,
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        RecoveryConfig {
            startup_reconcile_secs: 30,
            startup_batch: 64,
            block_modules_on_unresolved: true,
            position_recheck_interval_secs: 300,
            intent_journal: true,
        }
    }
}

/// Multi-replica / high-availability behaviour (Prompt 3).
///
/// Ownership authority: when `[database]` is enabled, Postgres is the
/// AUTHORITATIVE claim store (durable, transactional, auditable); Redis is
/// used only when Postgres is absent (short-lived coordination, per the
/// existing durability rule). With neither, claims are process-local
/// (single-instance semantics) and live multi-replica operation is a
/// misconfiguration — the startup log says so loudly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HaConfig {
    /// Explicit replica identity. Empty (default) = generated at startup as
    /// `{hostname}-{pid}-{random}`: unique among concurrent replicas,
    /// observable in logs/metrics/claims, free of secret material. A restart
    /// is a NEW replica; the previous life's claims expire by lease and are
    /// taken over (never reused silently).
    pub replica_id: String,
    /// Lease duration granted per execution claim. Renewed every lease/3
    /// while the owner works; after expiry another replica may take over
    /// (epoch increments, the stale owner is fenced). Clamped to a 5 s floor.
    pub claim_lease_secs: u64,
    /// How long a `handed_off` claim (execution ended AMBIGUOUS — e.g.
    /// SendUnknown — reconciliation owns the outcome) blocks re-acquisition
    /// of the same logical execution. Prevents a second replica resubmitting
    /// a transaction that may still be in flight. Clamped to a 60 s floor.
    pub claim_handoff_grace_secs: u64,
    /// Cross-replica runtime-flag sync interval (kill switch + module
    /// enabled flags propagate through Postgres/Redis). Clamped to 1 s.
    pub flag_sync_secs: u64,
    /// Cross-replica position-book refresh interval: open positions from the
    /// shared DB are merged into the local book so risk capacity (max open
    /// positions, per-symbol exposure) converges across replicas. Clamped
    /// to a 5 s floor.
    pub book_sync_secs: u64,
    /// TASK 6 — how this worker participates in the cluster:
    /// `single` (one worker owns everything), `active_passive` (standbys
    /// wait for the singleton leases to expire) or `active_active`
    /// (several workers process concurrently; per-execution claims keep
    /// them apart). Unknown values fall back to `single` with a warning.
    pub mode: String,
    /// TASK 6 — worker heartbeat period in seconds (clamped to a 1 s floor).
    pub heartbeat_secs: u64,
    /// TASK 6 — a worker is STALE after this long without a heartbeat.
    /// Leases of a stale worker are only taken over once they EXPIRE; this
    /// value only drives detection, metrics and audit. Clamped to a 5 s
    /// floor and to at least twice `heartbeat_secs`.
    pub heartbeat_timeout_secs: u64,
    /// TASK 6 — duration granted per singleton ROLE lease (reconciliation,
    /// recovery, accounting maintenance, state sync, each feed). Renewed
    /// every third of this. Clamped to a 5 s floor. Distinct from
    /// `claim_lease_secs`, which leases ONE execution intent.
    pub role_lease_secs: u64,
    /// TASK 6 — roles this worker must hold before it reports READY. Empty
    /// (default) = readiness does not depend on any lease, which is what a
    /// single worker with no standby wants.
    pub required_roles: Vec<String>,
}

impl Default for HaConfig {
    fn default() -> Self {
        HaConfig {
            replica_id: String::new(),
            claim_lease_secs: 45,
            claim_handoff_grace_secs: 900,
            flag_sync_secs: 5,
            book_sync_secs: 30,
            mode: "single".into(),
            heartbeat_secs: 10,
            heartbeat_timeout_secs: 45,
            role_lease_secs: 45,
            required_roles: Vec::new(),
        }
    }
}

impl HaConfig {
    /// The parsed HA mode (`single` when the string is unknown —
    /// validation warns).
    pub fn ha_mode(&self) -> crate::ha::HaMode {
        crate::ha::HaMode::parse(&self.mode).unwrap_or(crate::ha::HaMode::Single)
    }

    /// Effective heartbeat period (>= 1 s).
    pub fn heartbeat(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.heartbeat_secs.max(1))
    }

    /// Effective staleness timeout (>= 5 s and >= 2 × heartbeat).
    pub fn heartbeat_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(
            self.heartbeat_timeout_secs
                .max(5)
                .max(self.heartbeat_secs.saturating_mul(2)),
        )
    }

    /// Effective role-lease duration (>= 5 s).
    pub fn role_lease(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.role_lease_secs.max(5))
    }

    /// The parsed required roles (unknown names are dropped — validation
    /// rejects them before startup).
    pub fn required_role_list(&self) -> Vec<crate::ha::LeaseRole> {
        self.required_roles
            .iter()
            .filter_map(|r| crate::ha::LeaseRole::parse(r))
            .collect()
    }
}

/// PostgreSQL — durable relational state (orders, positions, audit, dedup).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    /// When false the whole DB layer stays off and every consumer keeps its
    /// in-memory/JSONL behaviour (default deployment has no hard DB dep).
    pub enabled: bool,
    /// Name of the env var holding the connection URL (the URL itself is a
    /// secret — it embeds credentials — so it is never stored in TOML).
    pub url_env: String,
    /// Require row-level security roles and per-request tenant context on the
    /// application pool. `open()` refuses an enabled database when this is
    /// false; direct `connect()` remains available to isolated legacy tests.
    pub rls_enabled: bool,
    /// Env var for the separately credentialed `bot_system` connection pool.
    pub system_url_env: String,
    /// Login role used by the application pool, granted membership in bot_app.
    pub app_login_role: String,
    /// Login role used by the trusted system pool, granted membership in bot_system.
    pub system_login_role: String,
    /// Env var for a schema-owner/migrator connection. Never reuse this pool
    /// for request queries.
    pub migration_url_env: String,
    /// When true, startup FAILS if the database is configured but cannot be
    /// reached or migrated. When false the app degrades to memory/JSONL.
    pub required: bool,
    /// Run embedded migrations automatically on connect.
    pub auto_migrate: bool,
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout_ms: u64,
    /// Per-statement server-side timeout (Postgres `statement_timeout`).
    pub statement_timeout_ms: u64,
    /// Per-operation client-side timeout applied around every query.
    pub query_timeout_ms: u64,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        DatabaseConfig {
            enabled: false,
            url_env: "POSTGRES_URL".into(),
            rls_enabled: false,
            system_url_env: "POSTGRES_SYSTEM_URL".into(),
            app_login_role: "sniper_app".into(),
            system_login_role: "sniper_system".into(),
            migration_url_env: "POSTGRES_DDL_URL".into(),
            required: false,
            auto_migrate: true,
            max_connections: 8,
            min_connections: 0,
            acquire_timeout_ms: 5_000,
            statement_timeout_ms: 10_000,
            query_timeout_ms: 5_000,
        }
    }
}

/// Redis — short-lived coordination only (locks, dedup windows, rate-limit
/// counters, ephemeral caches). Durable financial state NEVER lives here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RedisConfig {
    pub enabled: bool,
    /// Name of the env var holding the Redis URL (`redis://…`/`rediss://…`).
    pub url_env: String,
    pub required: bool,
    pub connect_timeout_ms: u64,
    pub operation_timeout_ms: u64,
    /// Default TTL for dedup-window keys written through Redis.
    pub dedup_ttl_secs: u64,
}

impl Default for RedisConfig {
    fn default() -> Self {
        RedisConfig {
            enabled: false,
            url_env: "REDIS_URL".into(),
            required: false,
            connect_timeout_ms: 3_000,
            operation_timeout_ms: 1_000,
            dedup_ttl_secs: 24 * 3600,
        }
    }
}

/// One API principal: the key itself is read from `key_env` at startup and
/// only ever handled as a SHA-256 hash afterwards.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthKeyConfig {
    pub label: String,
    /// Name of the env var holding the plaintext key.
    pub key_env: String,
    /// `owner` | `operator` | `readonly`.
    pub role: String,
}

impl Default for AuthKeyConfig {
    fn default() -> Self {
        AuthKeyConfig {
            label: "default".into(),
            key_env: String::new(),
            role: "readonly".into(),
        }
    }
}

/// Role-aware authorization for the control plane. The legacy
/// `[api].api_key_env` key keeps working and maps to the `owner` role, so
/// existing single-key deployments are unaffected.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct AuthConfig {
    pub keys: Vec<AuthKeyConfig>,
}

/// Logical identity of the wallet the whole app trades with. It is always
/// registered from the existing `SOLANA_KEYPAIR` wallet-loading path and can
/// never be redefined through `[[signing.identities]]`.
pub const PRIMARY_SIGNER_IDENTITY: &str = "primary_trading";

/// Key-custody backend used for Solana transaction signing.
///
/// Only [`SigningProvider::Local`] is implemented for OPERATOR mode in this
/// build. Selecting `vault`, `kms` or `hsm` parses, but startup fails with
/// `SignerError::UnsupportedBackend` instead of silently falling back to a
/// local keypair (see `solana_kit::signer::build_signer_registry`, pinned by
/// the test `build_registry_rejects_unsupported_backends_without_fallback`).
///
/// ## Why the variants stay (GAP-MAP v2 VERIFY, resolved 2026-10-08)
/// The GAP MAP asked to either wire operator mode to remote signers or
/// delete the variants. The verified resolution keeps them:
/// * **fail-fast is the honest behaviour** — an operator who configures
///   `SIGNING_PROVIDER=vault` gets a loud, actionable startup error naming
///   the backend, not a config-parse mystery and never a silent local key;
/// * **working Vault/KMS clients already exist on the tenant path** —
///   SaaS custody (`crates/server/src/saas/custody.rs`,
///   `custody_rotation.rs`, provider types `vault`/`kms`/`hsm` in
///   migration 0020) signs tenant keys through real Vault-transit and KMS
///   integrations. Remote signing for the product lives THERE, by design:
///   tenant keys are custodial, the operator wallet is deployment-local;
/// * deleting the variants would turn a clear runtime error into a schema
///   break for configs that already declare them, while adding zero safety.
///
/// When an operator-mode remote backend lands, it plugs into
/// `build_signer_registry`'s `is_supported()` gate — no config change
/// needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SigningProvider {
    /// Local keypair material (env/file), the existing wallet path.
    #[default]
    Local,
    /// HashiCorp Vault transit signing (not implemented in this build).
    Vault,
    /// Cloud KMS signing — AWS/GCP/Azure (not implemented in this build).
    Kms,
    /// Hardware security module (not implemented in this build).
    Hsm,
}

impl SigningProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            SigningProvider::Local => "local",
            SigningProvider::Vault => "vault",
            SigningProvider::Kms => "kms",
            SigningProvider::Hsm => "hsm",
        }
    }

    /// True when this build can actually provide signers for the backend.
    pub fn is_supported(&self) -> bool {
        matches!(self, SigningProvider::Local)
    }
}

/// One named signer identity in the registry.
///
/// Exactly one source must be set:
/// * `alias` — share an already-registered identity's signer (e.g. several
///   logical names mapping to the primary trading wallet);
/// * `keypair_env` — name of an environment variable holding a keypair spec
///   (same formats as `SOLANA_KEYPAIR`: path, base58, JSON array);
/// * `keypair_path` — filesystem path to a keypair file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignerIdentityConfig {
    pub name: String,
    pub alias: Option<String>,
    pub keypair_env: Option<String>,
    pub keypair_path: Option<String>,
}

impl SignerIdentityConfig {
    /// How many of the three mutually exclusive sources are set.
    fn source_count(&self) -> usize {
        self.alias.is_some() as usize
            + self.keypair_env.is_some() as usize
            + self.keypair_path.is_some() as usize
    }
}

/// `[signing]` — key-custody provider plus named signer identities.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SigningConfig {
    pub provider: SigningProvider,
    pub identities: Vec<SignerIdentityConfig>,
}

/// Secrets are *never* serialised to disk. They are filled from the environment.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretConfig {
    /// Solana keypair: a filesystem path, a base58 secret key, or a JSON array.
    pub solana_keypair: Option<String>,
    /// Polygon private key used to sign Polymarket orders (0x-prefixed or not).
    pub polygon_private_key: Option<String>,
    pub telegram_bot_token: Option<String>,
    pub api_key: Option<String>,
    /// Pre-derived Polymarket L2 credentials (skip the L1 derivation round-trip).
    pub poly_api_key: Option<String>,
    pub poly_api_secret: Option<String>,
    pub poly_api_passphrase: Option<String>,
}

/// Hand-written so that `{:?}` on `SecretConfig` (or anything embedding it,
/// like `Config`/`AppConfig`) can never emit secret material — only whether
/// each secret is present.
impl std::fmt::Debug for SecretConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn flag(v: &Option<String>) -> &'static str {
            match v {
                Some(s) if !s.is_empty() => "<set>",
                _ => "<unset>",
            }
        }
        f.debug_struct("SecretConfig")
            .field("solana_keypair", &flag(&self.solana_keypair))
            .field("polygon_private_key", &flag(&self.polygon_private_key))
            .field("telegram_bot_token", &flag(&self.telegram_bot_token))
            .field("api_key", &flag(&self.api_key))
            .field("poly_api_key", &flag(&self.poly_api_key))
            .field("poly_api_secret", &flag(&self.poly_api_secret))
            .field("poly_api_passphrase", &flag(&self.poly_api_passphrase))
            .finish()
    }
}

impl SecretConfig {
    /// Redacted view, safe to log or show on the dashboard.
    pub fn redacted(&self) -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert(
            "solana_keypair".into(),
            mask(self.solana_keypair.as_deref()),
        );
        m.insert(
            "polygon_private_key".into(),
            mask(self.polygon_private_key.as_deref()),
        );
        m.insert(
            "telegram_bot_token".into(),
            mask(self.telegram_bot_token.as_deref()),
        );
        m.insert("api_key".into(), mask(self.api_key.as_deref()));
        m.insert("poly_api_key".into(), mask(self.poly_api_key.as_deref()));
        m.insert(
            "poly_api_secret".into(),
            mask(self.poly_api_secret.as_deref()),
        );
        m.insert(
            "poly_api_passphrase".into(),
            mask(self.poly_api_passphrase.as_deref()),
        );
        m
    }
}

fn mask(v: Option<&str>) -> String {
    match v {
        None | Some("") => "—".into(),
        Some(s) => {
            let count = s.chars().count();
            if count <= 8 {
                "****".into()
            } else {
                let prefix: String = s.chars().take(4).collect();
                let suffix: String = s.chars().skip(count - 4).collect();
                format!("{prefix}…{suffix} ({count} chars)")
            }
        }
    }
}

/// `Config` plus the resolved keypair/pubkey material the rest of the app needs.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub raw: Config,
    /// Resolved path of the file the config was loaded from, if any.
    pub source_path: Option<PathBuf>,
    /// Warnings collected while loading (unknown env vars, missing keys…).
    pub warnings: Vec<String>,
}

impl AppConfig {
    pub fn load() -> BotResult<Self> {
        let path = std::env::var("CONFIG_PATH")
            .ok()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("config.toml"));
        Self::load_from(path)
    }

    pub fn load_from<P: AsRef<Path>>(path: P) -> BotResult<Self> {
        dotenvy::dotenv().ok();

        let path = path.as_ref();
        let mut config = if path.exists() {
            let text = std::fs::read_to_string(path)
                .map_err(|e| BotError::config(format!("cannot read {}: {e}", path.display())))?;
            toml::from_str::<Config>(&text)
                .map_err(|e| BotError::config(format!("cannot parse {}: {e}", path.display())))?
        } else {
            Config::default()
        };

        let mut warnings = Vec::new();
        if !path.exists() {
            warnings.push(format!(
                "config file {} not found — using built-in defaults",
                path.display()
            ));
        }

        apply_env_overrides(&mut config, &mut warnings);
        validate(&config, &mut warnings)?;

        Ok(AppConfig {
            raw: config,
            source_path: if path.exists() {
                Some(path.to_path_buf())
            } else {
                None
            },
            warnings,
        })
    }

    pub fn from_defaults() -> Self {
        AppConfig {
            raw: Config::default(),
            source_path: None,
            warnings: Vec::new(),
        }
    }

    pub fn cluster(&self) -> &str {
        &self.raw.network.cluster
    }

    pub fn live_allowed(&self) -> bool {
        self.raw.execution.live_allowed()
    }

    pub fn mode(&self) -> ExecutionMode {
        self.raw.execution.mode
    }

    pub fn data_dir(&self) -> PathBuf {
        PathBuf::from(&self.raw.storage.data_dir)
    }

    /// A one-line banner describing exactly how dangerous this run is.
    pub fn safety_banner(&self) -> String {
        let mode = self.raw.execution.mode.as_str();
        let live = self.raw.execution.allow_live_trading;
        let kill = self.raw.risk.kill_switch;
        format!(
            "mode={mode} allow_live_trading={live} kill_switch={kill} cluster={} jito={}",
            self.raw.network.cluster, self.raw.execution.use_jito
        )
    }

    pub fn enabled_modules(&self) -> Vec<BotModule> {
        let mut v = Vec::new();
        if self.raw.sniper.enabled {
            v.push(BotModule::Sniper);
        }
        if self.raw.copy.enabled {
            v.push(BotModule::Copy);
        }
        if self.raw.polymarket.enabled {
            v.push(BotModule::Polymarket);
        }
        if self.raw.contract.program_id.is_some() {
            v.push(BotModule::Contract);
        }
        if self.raw.telegram.enabled {
            v.push(BotModule::Telegram);
        }
        v
    }
}

/// Pull a value out of the environment, pushing a warning if it is malformed.
fn env_str(key: &str, warnings: &mut Vec<String>) -> Option<String> {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        Ok(_) => None,
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => {
            warnings.push(format!("env {key}: {e}"));
            None
        }
    }
}

fn env_bool(key: &str, warnings: &mut Vec<String>) -> Option<bool> {
    env_str(key, warnings).and_then(|v| match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => {
            warnings.push(format!(
                "env {key} is not a boolean (expected 1/0, true/false, yes/no or on/off); ignored"
            ));
            None
        }
    })
}

fn env_f64(key: &str, warnings: &mut Vec<String>) -> Option<f64> {
    env_str(key, warnings).and_then(|v| match v.parse::<f64>() {
        Ok(n) => Some(n),
        Err(e) => {
            warnings.push(format!("env {key} is not a number ({e})"));
            None
        }
    })
}

fn env_u64(key: &str, warnings: &mut Vec<String>) -> Option<u64> {
    env_str(key, warnings).and_then(|v| match v.parse::<u64>() {
        Ok(n) => Some(n),
        Err(e) => {
            warnings.push(format!("env {key} is not an integer ({e})"));
            None
        }
    })
}

fn env_i64(key: &str, warnings: &mut Vec<String>) -> Option<i64> {
    env_str(key, warnings).and_then(|v| match v.parse::<i64>() {
        Ok(n) => Some(n),
        Err(e) => {
            warnings.push(format!("env {key} is not an integer ({e})"));
            None
        }
    })
}

fn env_list(key: &str, warnings: &mut Vec<String>) -> Option<Vec<String>> {
    env_str(key, warnings).map(|v| {
        v.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

fn apply_env_overrides(c: &mut Config, w: &mut Vec<String>) {
    // --- network ---
    if let Some(v) = env_str("SOLANA_CLUSTER", w) {
        c.network.cluster = v.clone();
        // Keep the defaults coherent when only the cluster name is given.
        if v.contains("devnet") && c.network.rpc_url.contains("mainnet") {
            c.network.rpc_url = "https://api.devnet.solana.com".into();
            c.network.ws_url = "wss://api.devnet.solana.com".into();
        }
    }
    if let Some(v) = env_str("SOLANA_RPC_URL", w) {
        c.network.rpc_url = v;
    }
    if let Some(v) = env_str("SOLANA_WS_URL", w) {
        c.network.ws_url = v;
    }
    if let Some(v) = env_str("GEYSER_WS_URL", w) {
        c.network.geyser_ws_url = Some(v);
    }
    if let Some(v) = env_str("COMMITMENT", w) {
        c.network.commitment = v;
    }
    if let Some(v) = env_u64("ACCOUNT_CACHE_TTL_MS", w) {
        c.network.account_cache_ttl_ms = v;
    }
    if let Some(v) = env_u64("ACCOUNT_CACHE_MAX_ENTRIES", w) {
        c.network.account_cache_max_entries = v as usize;
    }
    if let Some(v) = env_u64("RPC_RETRY_BASE_BACKOFF_MS", w) {
        c.network.retry_base_backoff_ms = v;
    }
    if let Some(v) = env_u64("RPC_RETRY_MAX_BACKOFF_MS", w) {
        c.network.retry_max_backoff_ms = v;
    }
    if let Some(v) = env_bool("RPC_RETRY_JITTER", w) {
        c.network.retry_jitter = v;
    }
    if let Some(v) = env_u64("RPC_RATE_LIMIT_COOLDOWN_MS", w) {
        c.network.rate_limit_cooldown_ms = v;
    }
    if let Some(v) = env_u64("RPC_PROVIDER_FAILURE_THRESHOLD", w) {
        c.network.provider_failure_threshold = v.min(u32::MAX as u64) as u32;
    }
    if let Some(v) = env_u64("RPC_PROVIDER_COOLDOWN_MS", w) {
        c.network.provider_cooldown_ms = v;
    }
    if let Some(v) = env_u64("WS_STALE_AFTER_MS", w) {
        c.network.ws_stale_after_ms = v;
    }

    // --- global risk ---
    if let Some(v) = env_u64("GLOBAL_RISK_ENTRY_RESERVATION_TTL_SECS", w) {
        c.global_risk.entry_reservation_ttl_secs = v;
    }

    // --- execution ---
    if let Some(v) = env_str("EXECUTION_MODE", w) {
        match v.parse::<ExecutionMode>() {
            Ok(m) => c.execution.mode = m,
            Err(e) => w.push(format!("EXECUTION_MODE ignored: {e}")),
        }
    }
    if let Some(v) = env_bool("ALLOW_LIVE_TRADING", w) {
        c.execution.allow_live_trading = v;
    }
    if let Some(v) = env_bool("USE_JITO", w) {
        c.execution.use_jito = v;
    }
    if let Some(v) = env_str("JITO_BLOCK_ENGINE_URL", w) {
        c.execution.jito_block_engine_url = v;
    }
    if let Some(v) = env_u64("JITO_TIP_LAMPORTS", w) {
        c.execution.jito_tip_lamports = v;
    }
    if let Some(v) = env_bool("JITO_RACE", w) {
        c.execution.jito_race = v;
    }
    if let Some(v) = env_u64("JITO_DYNAMIC_TIP_PERCENTILE", w) {
        c.execution.jito_dynamic_tip_percentile = v.min(100) as u8;
    }

    // --- platform fee (on-chain collection) ---
    if let Some(v) = env_str("PLATFORM_FEE_VAULT", w) {
        c.platform_fee.vault = v;
    }
    if let Some(v) = env_str("PLATFORM_FEE_JUPITER_FEE_ACCOUNT", w) {
        c.platform_fee.jupiter_fee_account = v;
    }
    if let Some(v) = env_u64("PLATFORM_FEE_BPS", w) {
        c.platform_fee.bps = v.min(10_000);
    }
    if let Some(v) = env_u64("PLATFORM_FEE_MIN_LAMPORTS", w) {
        c.platform_fee.min_fee_lamports = v;
    }
    if let Some(v) = env_u64("PRIORITY_FEE_MICRO_LAMPORTS", w) {
        c.execution.priority_fee_micro_lamports = v;
    }
    if let Some(v) = env_str("COMPUTE_UNIT_LIMIT", w) {
        if let Ok(n) = v.parse::<u32>() {
            c.execution.compute_unit_limit = n;
        } else {
            w.push("COMPUTE_UNIT_LIMIT is not a u32".into());
        }
    }
    if let Some(v) = env_bool("SIMULATE_FIRST", w) {
        c.execution.simulate_first = v;
    }
    if let Some(v) = env_bool("ABORT_ON_SIMULATION_FAILURE", w) {
        c.execution.abort_on_simulation_failure = v;
    }
    if let Some(v) = env_bool("BROADCAST_FANOUT", w) {
        c.execution.broadcast_fanout = v;
    }
    if let Some(v) = env_str("FEE_MODE", w) {
        c.execution.fee_mode = v;
    }
    if let Some(v) = env_u64("FEE_MIN_MICRO_LAMPORTS", w) {
        c.execution.fee_min_micro_lamports = v;
    }
    if let Some(v) = env_u64("FEE_MAX_MICRO_LAMPORTS", w) {
        c.execution.fee_max_micro_lamports = v;
    }
    if let Some(v) = env_u64("FEE_EMERGENCY_MAX_MICRO_LAMPORTS", w) {
        c.execution.fee_emergency_max_micro_lamports = v;
    }
    if let Some(v) = env_u64("FEE_PERCENTILE", w) {
        c.execution.fee_percentile = v.min(100) as u8;
    }
    if let Some(v) = env_u64("FEE_ESCALATION_PCT", w) {
        c.execution.fee_escalation_pct = v;
    }
    if let Some(v) = env_u64("MAX_BLOCKHASH_AGE_MS", w) {
        c.execution.max_blockhash_age_ms = v;
    }

    // --- persistence / dedup ---
    if let Some(v) = env_str("DATABASE_URL_ENV", w) {
        c.database.url_env = v;
    }
    if let Some(v) = env_bool("DATABASE_ENABLED", w) {
        c.database.enabled = v;
    }
    if let Some(v) = env_bool("DATABASE_RLS_ENABLED", w) {
        c.database.rls_enabled = v;
    }
    if let Some(v) = env_bool("DATABASE_REQUIRED", w) {
        c.database.required = v;
    }
    if let Some(v) = env_bool("DATABASE_AUTO_MIGRATE", w) {
        c.database.auto_migrate = v;
    }
    if let Some(v) = env_u64("DATABASE_MAX_CONNECTIONS", w) {
        c.database.max_connections = v.clamp(1, u32::MAX as u64) as u32;
    }
    if let Some(v) = env_bool("REDIS_ENABLED", w) {
        c.redis.enabled = v;
    }
    if let Some(v) = env_bool("REDIS_REQUIRED", w) {
        c.redis.required = v;
    }
    if let Some(v) = env_str("DEDUP_BACKEND", w) {
        c.storage.dedup_backend = v;
    }
    if let Some(v) = env_u64("DEDUP_TTL_SECS", w) {
        c.storage.dedup_ttl_secs = v;
    }
    if let Some(v) = env_u64("RATE_LIMIT_RPM", w) {
        c.api.rate_limit_rpm = v.min(u32::MAX as u64) as u32;
    }

    // --- risk ---
    if let Some(v) = env_bool("KILL_SWITCH", w) {
        c.risk.kill_switch = v;
    }
    if let Some(v) = env_f64("MAX_POSITION_QUOTE", w) {
        c.risk.max_position_quote = v;
    }
    if let Some(v) = env_f64("MAX_POSITION_FRACTION", w) {
        c.risk.max_position_fraction = v;
    }
    if let Some(v) = env_f64("DAILY_LOSS_LIMIT_QUOTE", w) {
        c.risk.daily_loss_limit_quote = v;
    }
    if let Some(v) = env_f64("DEFAULT_STOP_LOSS_PCT", w) {
        c.risk.default_stop_loss_pct = v;
    }
    if let Some(v) = env_f64("DEFAULT_TAKE_PROFIT_PCT", w) {
        c.risk.default_take_profit_pct = v;
    }
    if let Some(v) = env_f64("MIN_SOL_RESERVE", w) {
        c.risk.min_sol_reserve = v;
    }
    if let Some(v) = env_u64("MAX_SLIPPAGE_BPS", w) {
        c.risk.max_slippage_bps = v;
    }
    if let Some(v) = env_i64("MAX_HOLD_SECS", w) {
        c.risk.max_hold_secs = if v <= 0 { None } else { Some(v) };
    }
    if let Some(v) = env_f64("TRAILING_STOP_PCT", w) {
        c.risk.trailing_stop_pct = if v <= 0.0 { None } else { Some(v) };
    }
    if let Some(v) = env_i64("REENTRY_COOLDOWN_SECS", w) {
        c.risk.reentry_cooldown_secs = v;
    }
    if let Some(v) = env_i64("COPY_COOLDOWN_SECS", w) {
        c.risk.copy_cooldown_secs = v;
    }
    if let Some(v) = env_u64("MAX_OPEN_POSITIONS", w) {
        c.risk.max_open_positions = v as usize;
    }

    // --- module 1 ---
    if let Some(v) = env_bool("SNIPER_ENABLED", w) {
        c.sniper.enabled = v;
    }
    if let Some(v) = env_f64("SNIPER_BUY_SOL", w) {
        c.sniper.buy_sol = v;
    }
    if let Some(v) = env_f64("SNIPER_SLIPPAGE_PCT", w) {
        c.sniper.slippage_pct = v;
    }
    if let Some(v) = env_str("PUMPPORTAL_WS_URL", w) {
        c.sniper.pumpportal_ws_url = v;
    }
    if let Some(v) = env_str("PUMPPORTAL_API_KEY", w) {
        c.sniper.pumpportal_api_key = Some(v);
    }
    if let Some(v) = env_list("SNIPER_CREATOR_DENYLIST", w) {
        c.sniper.creator_denylist = v;
    }
    if let Some(v) = env_list("SNIPER_KEYWORD_DENYLIST", w) {
        c.sniper.keyword_denylist = v;
    }
    if let Some(v) = env_list("PUMP_EXTRA_ACCOUNTS", w) {
        c.sniper.pump_extra_accounts = v;
    }
    if let Some(v) = env_bool("PUMP_APPEND_BONDING_CURVE_V2", w) {
        c.sniper.pump_append_bonding_curve_v2 = v;
    }
    if let Some(v) = env_i64("SNIPER_MAX_HOLD_SECS", w) {
        c.sniper.max_hold_secs = if v <= 0 { None } else { Some(v) };
    }
    if let Some(v) = env_i64("SNIPER_MAX_LAUNCH_AGE_SECS", w) {
        c.sniper.max_launch_age_secs = v;
    }
    if let Some(v) = env_u64("SNIPER_MAX_ENTRY_LATENCY_MS", w) {
        c.sniper.max_entry_latency_ms = v;
    }
    if let Some(v) = env_f64("SNIPER_TAKE_PROFIT_PCT", w) {
        c.sniper.take_profit_pct = if v <= 0.0 { None } else { Some(v) };
    }
    if let Some(v) = env_f64("SNIPER_STOP_LOSS_PCT", w) {
        c.sniper.stop_loss_pct = if v <= 0.0 { None } else { Some(v) };
    }
    if let Some(v) = env_bool("SNIPER_TRADE_PUMPSWAP", w) {
        c.sniper.trade_pumpswap = v;
    }
    if let Some(v) = env_bool("SNIPER_TRADE_RAYDIUM", w) {
        c.sniper.trade_raydium = v;
    }
    if let Some(v) = env_bool("SNIPER_TRADE_RAYDIUM_CPMM", w) {
        c.sniper.trade_raydium_cpmm = v;
    }
    if let Some(v) = env_bool("SNIPER_TRADE_RAYDIUM_LAUNCHLAB", w) {
        c.sniper.trade_raydium_launchlab = v;
    }
    if let Some(v) = env_f64("SNIPER_RAYDIUM_CPMM_SLIPPAGE_PCT", w) {
        c.sniper.raydium_cpmm_slippage_pct = Some(v);
    }
    if let Some(v) = env_f64("SNIPER_RAYDIUM_LAUNCHLAB_SLIPPAGE_PCT", w) {
        c.sniper.raydium_launchlab_slippage_pct = Some(v);
    }
    if let Some(v) = env_bool("SNIPER_RECORD_LAUNCH_DATASET", w) {
        c.sniper.record_launch_dataset = v;
    }
    if let Some(v) = env_bool("LIVE_DATASET_CAPTURE", w) {
        c.sniper.record_launch_dataset = v;
    }
    if let Some(v) = env_str("DATASET_DIR", w) {
        c.sniper.launch_dataset_dir = v;
    }
    if let Some(v) = env_str("DATASET_ID", w) {
        c.sniper.launch_dataset_id = v;
    }
    if let Some(v) = env_u64("DATASET_CHUNK_MAX_RECORDS", w) {
        c.sniper.launch_dataset_chunk_max_records = v as usize;
    }
    if let Some(v) = env_u64("DATASET_CHUNK_MAX_BYTES", w) {
        c.sniper.launch_dataset_chunk_max_bytes = v as usize;
    }
    if let Some(v) = env_u64("DATASET_CHANNEL_CAPACITY", w) {
        c.sniper.launch_dataset_channel_capacity = v as usize;
    }
    if let Some(v) = env_str("SNIPER_SLIPPAGE_MODE", w) {
        c.sniper.slippage_mode = v;
    }
    if let Some(v) = env_u64("SNIPER_MAX_PRICE_IMPACT_BPS", w) {
        c.sniper.max_price_impact_bps = v;
    }
    if let Some(v) = env_u64("SNIPER_MAX_ENTRY_FEE_LAMPORTS", w) {
        c.sniper.max_entry_fee_lamports = v;
    }
    if let Some(v) = env_f64("SNIPER_MIN_LIQUIDITY_SOL", w) {
        c.sniper.min_liquidity_sol = v;
    }
    if let Some(v) = env_bool("SNIPER_REQUIRE_MINT_AUTHORITY_REVOKED", w) {
        c.sniper.require_mint_authority_revoked = v;
    }
    if let Some(v) = env_bool("SNIPER_REQUIRE_FREEZE_AUTHORITY_REVOKED", w) {
        c.sniper.require_freeze_authority_revoked = v;
    }
    if let Some(v) = env_bool("SNIPER_SIMULATE_SELL", w) {
        c.sniper.simulate_sell = v;
    }
    if let Some(v) = env_bool("SNIPER_STRICT_GATES", w) {
        c.sniper.strict_gates = v;
    }
    match env_bool("SNIPER_REQUIRE_SELL_PROBE", w) {
        Some(v) => c.sniper.require_sell_probe = v,
        None if c.sniper.strict_gates => c.sniper.require_sell_probe = true,
        None => {}
    }
    if let Some(v) = env_f64("SNIPER_MAX_TOP_HOLDER_PCT", w) {
        c.sniper.max_top_holder_pct = v;
    }
    if let Some(v) = env_f64("SNIPER_MAX_BUNDLER_RATIO", w) {
        c.sniper.max_bundler_ratio = v;
    }
    if let Some(v) = env_i64("SNIPER_STALE_POSITION_EXIT_SECS", w) {
        c.sniper.stale_position_exit_secs = v;
    }
    // Sniper exposure controls live in [risk] but are Module-1 specific.
    if let Some(v) = env_bool("SNIPER_EMERGENCY_DISABLE", w) {
        c.risk.sniper_emergency_disable = v;
    }
    if let Some(v) = env_f64("SNIPER_MAX_POSITION_SOL", w) {
        c.risk.sniper_max_position_quote = v;
    }
    if let Some(v) = env_f64("SNIPER_MAX_TOTAL_EXPOSURE_SOL", w) {
        c.risk.sniper_max_total_exposure_quote = v;
    }
    if let Some(v) = env_u64("SNIPER_MAX_CONCURRENT_POSITIONS", w) {
        c.risk.sniper_max_concurrent_positions = v as usize;
    }
    if let Some(v) = env_u64("SNIPER_MAX_PENDING_EXECUTIONS", w) {
        c.risk.sniper_max_pending_executions = v as usize;
    }
    if let Some(v) = env_i64("SNIPER_TOKEN_COOLDOWN_SECS", w) {
        c.risk.sniper_token_cooldown_secs = v;
    }
    if let Some(v) = env_i64("SNIPER_FAILED_ENTRY_COOLDOWN_SECS", w) {
        c.risk.sniper_failed_entry_cooldown_secs = v;
    }
    if let Some(v) = env_f64("SNIPER_DAILY_LOSS_LIMIT_SOL", w) {
        c.risk.sniper_daily_loss_limit_quote = v;
    }

    // --- module 2 ---
    if let Some(v) = env_bool("COPY_ENABLED", w) {
        c.copy.enabled = v;
    }
    if let Some(v) = env_list("COPY_WALLETS", w) {
        // Preserve existing per-wallet tuning if the address already appears.
        let mut wallets: Vec<CopyWallet> = v
            .into_iter()
            .map(|addr| {
                c.copy
                    .wallets
                    .iter()
                    .find(|w| w.address == addr)
                    .cloned()
                    .unwrap_or(CopyWallet {
                        address: addr,
                        ..Default::default()
                    })
            })
            .collect();
        wallets.sort_by(|a, b| a.address.cmp(&b.address));
        wallets.dedup_by(|a, b| a.address == b.address);
        c.copy.wallets = wallets;
    }
    if let Some(v) = env_f64("COPY_FRACTION", w) {
        for wallet in &mut c.copy.wallets {
            wallet.fraction_of_their_size = v;
        }
    }
    if let Some(v) = env_f64("COPY_MAX_SOL", w) {
        for wallet in &mut c.copy.wallets {
            wallet.max_sol = v;
        }
    }
    if let Some(v) = env_str("COPY_FEED", w) {
        c.copy.feed = v;
    }
    if let Some(v) = env_i64("COPY_MAX_EVENT_AGE_SECS", w) {
        c.copy.max_event_age_secs = v;
    }
    if let Some(v) = env_bool("COPY_STRICT_ORDERING", w) {
        c.copy.strict_ordering = v;
    }
    if let Some(v) = env_f64("COPY_MAX_SOL_PER_TRADE", w) {
        c.copy.max_sol_per_trade = v;
    }
    if let Some(v) = env_f64("COPY_MAX_BALANCE_FRACTION", w) {
        c.copy.max_balance_fraction = v;
    }
    if let Some(v) = env_f64("COPY_MIN_MIRROR_SOL", w) {
        c.copy.min_mirror_sol = v;
    }
    if let Some(v) = env_u64("COPY_RECONCILE_INTERVAL_SECS", w) {
        c.copy.reconcile_interval_secs = v;
    }
    if let Some(v) = env_bool("COPY_RECONCILE_AUTO_EXIT", w) {
        c.copy.reconcile_auto_exit = v;
    }
    if let Some(v) = env_i64("COPY_RECOVERY_LOOKBACK_HOURS", w) {
        c.copy.recovery_lookback_hours = v;
    }
    // Copy exposure controls live in [risk] but are Module-2 specific.
    if let Some(v) = env_bool("COPY_EMERGENCY_DISABLE", w) {
        c.risk.copy_emergency_disable = v;
    }
    if let Some(v) = env_f64("COPY_MAX_POSITION_SOL", w) {
        c.risk.copy_max_position_quote = v;
    }
    if let Some(v) = env_f64("COPY_MAX_TOTAL_EXPOSURE_SOL", w) {
        c.risk.copy_max_total_exposure_quote = v;
    }
    if let Some(v) = env_u64("COPY_MAX_CONCURRENT_POSITIONS", w) {
        c.risk.copy_max_concurrent_positions = v as usize;
    }
    if let Some(v) = env_u64("COPY_MAX_PENDING_EXECUTIONS", w) {
        c.risk.copy_max_pending_executions = v as usize;
    }
    if let Some(v) = env_i64("COPY_FAILED_ENTRY_COOLDOWN_SECS", w) {
        c.risk.copy_failed_entry_cooldown_secs = v;
    }
    if let Some(v) = env_f64("COPY_DAILY_LOSS_LIMIT_SOL", w) {
        c.risk.copy_daily_loss_limit_quote = v;
    }
    if let Some(v) = env_f64("COPY_MAX_LEADER_EXPOSURE_SOL", w) {
        c.risk.copy_max_leader_exposure_quote = v;
    }

    // --- module 3 ---
    if let Some(v) = env_bool("POLYMARKET_ENABLED", w) {
        c.polymarket.enabled = v;
    }
    if let Some(v) = env_f64("POLYMARKET_STAKE_USD", w) {
        c.polymarket.stake_usd = v;
    }
    if let Some(v) = env_str("POLYMARKET_STRATEGY", w) {
        c.polymarket.strategy = v;
    }
    // Feed the public builder profile code into the same resolved config
    // used by strategy and copy order signing. Validation happens in the
    // Polymarket signer and rejects malformed nonempty values before POST.
    if let Some(v) = env_str("POLY_BUILDER_CODE", w) {
        c.polymarket.builder_code = Some(v);
    }
    if let Some(v) = env_str("CLOB_URL", w) {
        c.polymarket.clob_url = v;
    }
    if let Some(v) = env_str("GAMMA_URL", w) {
        c.polymarket.gamma_url = v;
    }
    if let Some(v) = env_str("EXCHANGE_ADDRESS", w) {
        c.polymarket.exchange_address = v;
    }
    if let Some(v) = env_str("NEG_RISK_EXCHANGE_ADDRESS", w) {
        c.polymarket.neg_risk_exchange_address = v;
    }
    if let Some(v) = env_str("POLYMARKET_DOMAIN_VERSION", w) {
        c.polymarket.exchange_domain_version = v;
    }
    if let Some(v) = env_str("POLYMARKET_FUNDER", w) {
        c.polymarket.funder_address = Some(v);
    }
    if let Some(v) = env_str("POLYMARKET_SIGNATURE_TYPE", w) {
        match v.parse::<u8>() {
            Ok(n @ 0..=3) => c.polymarket.signature_type = n,
            Ok(n) => w.push(format!("POLYMARKET_SIGNATURE_TYPE={n} out of range 0..=3")),
            Err(e) => w.push(format!("POLYMARKET_SIGNATURE_TYPE: {e}")),
        }
    }
    if let Some(v) = env_f64("POLYMARKET_MAX_SPREAD", w) {
        c.polymarket.max_spread = v;
    }
    if let Some(v) = env_f64("POLYMARKET_MIN_LIQUIDITY_USD", w) {
        c.polymarket.min_liquidity_usd = v;
    }
    if let Some(v) = env_i64("POLYMARKET_QUOTE_MAX_AGE_SECS", w) {
        c.polymarket.quote_max_age_secs = v;
    }
    if let Some(v) = env_i64("POLYMARKET_MIN_TIME_TO_RESOLUTION_SECS", w) {
        c.polymarket.min_time_to_resolution_secs = v;
    }
    if let Some(v) = env_f64("POLYMARKET_MIN_ORDER_SIZE", w) {
        c.polymarket.min_order_size = v;
    }
    if let Some(v) = env_u64("POLYMARKET_ORDER_POLL_INTERVAL_SECS", w) {
        c.polymarket.order_poll_interval_secs = v;
    }
    if let Some(v) = env_i64("POLYMARKET_ORDER_TTL_SECS", w) {
        c.polymarket.order_ttl_secs = v;
    }
    if let Some(v) = env_f64("POLYMARKET_REPRICE_THRESHOLD", w) {
        c.polymarket.reprice_threshold = v;
    }
    if let Some(v) = env_u64("POLYMARKET_RECONCILE_INTERVAL_SECS", w) {
        c.polymarket.reconcile_interval_secs = v;
    }
    if let Some(v) = env_bool("POLYMARKET_RECONCILE_CANCEL_ORPHANS", w) {
        c.polymarket.reconcile_cancel_orphans = v;
    }
    if let Some(v) = env_bool("POLYMARKET_USE_USER_WEBSOCKET", w) {
        c.polymarket.use_user_websocket = v;
    }
    if let Some(v) = env_bool("POLYMARKET_CANCEL_ON_SHUTDOWN", w) {
        c.polymarket.cancel_on_shutdown = v;
    }
    if let Some(v) = env_bool("POLY_EMERGENCY_DISABLE", w) {
        c.risk.poly_emergency_disable = v;
    }
    if let Some(v) = env_f64("POLY_MAX_POSITION_USD", w) {
        c.risk.poly_max_position_quote = v;
    }
    if let Some(v) = env_f64("POLY_MAX_TOTAL_EXPOSURE_USD", w) {
        c.risk.poly_max_total_exposure_quote = v;
    }
    if let Some(v) = env_f64("POLY_MAX_MARKET_EXPOSURE_USD", w) {
        c.risk.poly_max_market_exposure_quote = v;
    }
    if let Some(v) = env_u64("POLY_MAX_CONCURRENT_POSITIONS", w) {
        c.risk.poly_max_concurrent_positions = v as usize;
    }
    if let Some(v) = env_u64("POLY_MAX_OPEN_ORDERS", w) {
        c.risk.poly_max_open_orders = v as usize;
    }
    if let Some(v) = env_f64("POLY_DAILY_LOSS_LIMIT_USD", w) {
        c.risk.poly_daily_loss_limit_quote = v;
    }

    // --- module 4 ---
    if let Some(v) = env_str("STAKING_PROGRAM_ID", w) {
        c.contract.program_id = Some(v);
    }
    if let Some(v) = env_str("STAKING_TOKEN_MINT", w) {
        c.contract.token_mint = Some(v);
    }
    if let Some(v) = env_str("FEE_TREASURY", w) {
        c.contract.fee_treasury = Some(v);
    }

    // --- module 5 ---
    if let Some(v) = env_bool("TELEGRAM_ENABLED", w) {
        c.telegram.enabled = v;
    }
    if let Some(v) = env_list("TELEGRAM_ALLOWED_CHAT_IDS", w) {
        c.telegram.allowed_chat_ids = v
            .iter()
            .filter_map(|s| match s.parse::<i64>() {
                Ok(n) => Some(n),
                Err(_) => {
                    w.push(format!(
                        "TELEGRAM_ALLOWED_CHAT_IDS: '{s}' is not an integer"
                    ));
                    None
                }
            })
            .collect();
    }
    if let Some(v) = env_str("TELEGRAM_ALERT_CHAT_ID", w) {
        match v.parse::<i64>() {
            Ok(n) => c.telegram.alert_chat_id = Some(n),
            Err(e) => w.push(format!("TELEGRAM_ALERT_CHAT_ID: {e}")),
        }
    }
    if let Some(v) = env_bool("TELEGRAM_TRADING_ENABLED", w) {
        c.telegram.trading_enabled = v;
    }
    if let Some(v) = env_u64("TELEGRAM_TRADING_MAX_ORDER_LAMPORTS", w) {
        c.telegram.trading_max_order_lamports = v;
    }
    if let Some(v) = env_u64("TELEGRAM_TRADING_DAILY_CAP_LAMPORTS", w) {
        c.telegram.trading_daily_cap_lamports = v;
    }

    // --- api / storage ---
    // An explicitly empty override clears TOML trust. Empty entries inside
    // a non-empty list remain invalid instead of being silently ignored.
    if let Ok(value) = std::env::var("TRUSTED_PROXIES") {
        c.api.trusted_proxies = trusted_proxies_from_env(&value);
    }
    if let Some(v) = env_str("API_BIND_HOST", w) {
        c.api.bind_host = v;
    }
    if let Some(v) = env_str("API_BIND_PORT", w) {
        match v.parse::<u16>() {
            Ok(n) => c.api.bind_port = n,
            Err(e) => w.push(format!("API_BIND_PORT: {e}")),
        }
    }
    if let Some(v) = env_str("DATA_DIR", w) {
        c.storage.data_dir = v;
    }
    if let Some(v) = env_str("LOG_LEVEL", w) {
        c.observability.log_level = v;
    }
    if let Some(v) = env_str("LOG_FORMAT", w) {
        c.observability.log_format = v;
    }
    if let Some(v) = env_str("METRICS_ENABLED", w) {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => c.observability.metrics_enabled = true,
            "0" | "false" | "no" | "off" => c.observability.metrics_enabled = false,
            _ => w.push(format!(
                "METRICS_ENABLED: invalid boolean {v:?} (expected true/false), ignored"
            )),
        }
    }
    if let Some(v) = env_str("SAMPLE_INTERVAL_MS", w) {
        match v.parse::<u64>() {
            Ok(n) => c.observability.sample_interval_ms = n,
            Err(e) => w.push(format!("SAMPLE_INTERVAL_MS: {e}")),
        }
    }

    // --- recovery / reconciliation startup gate ---
    if let Some(v) = env_u64("RECOVERY_STARTUP_RECONCILE_SECS", w) {
        c.recovery.startup_reconcile_secs = v;
    }
    if let Some(v) = env_i64("RECOVERY_STARTUP_BATCH", w) {
        c.recovery.startup_batch = v.max(1);
    }
    if let Some(v) = env_bool("RECOVERY_BLOCK_MODULES_ON_UNRESOLVED", w) {
        c.recovery.block_modules_on_unresolved = v;
    }
    if let Some(v) = env_bool("RECOVERY_INTENT_JOURNAL", w) {
        c.recovery.intent_journal = v;
    }
    if let Some(v) = env_str("HA_REPLICA_ID", w) {
        c.ha.replica_id = v;
    }
    if let Some(v) = env_u64("HA_CLAIM_LEASE_SECS", w) {
        c.ha.claim_lease_secs = v.max(5);
    }
    if let Some(v) = env_u64("HA_CLAIM_HANDOFF_GRACE_SECS", w) {
        c.ha.claim_handoff_grace_secs = v.max(60);
    }
    if let Some(v) = env_u64("HA_FLAG_SYNC_SECS", w) {
        c.ha.flag_sync_secs = v.max(1);
    }
    if let Some(v) = env_u64("HA_BOOK_SYNC_SECS", w) {
        c.ha.book_sync_secs = v.max(5);
    }
    if let Some(v) = env_u64("RECOVERY_POSITION_RECHECK_SECS", w) {
        c.recovery.position_recheck_interval_secs = v.max(30);
    }

    // --- signing (key custody) ---
    if let Some(v) = env_str("SIGNING_PROVIDER", w) {
        match v.to_ascii_lowercase().as_str() {
            "local" => c.signing.provider = SigningProvider::Local,
            "vault" => c.signing.provider = SigningProvider::Vault,
            "kms" => c.signing.provider = SigningProvider::Kms,
            "hsm" => c.signing.provider = SigningProvider::Hsm,
            other => w.push(format!(
                "SIGNING_PROVIDER: unknown provider '{other}' (expected local/vault/kms/hsm) — \
                 keeping '{}'",
                c.signing.provider.as_str()
            )),
        }
    }

    // --- Part A: realized platform revenue -------------------------------
    if let Some(v) = env_bool("PLATFORM_REVENUE_ENABLED", w) {
        c.platform_revenue.enabled = v;
    }
    if let Some(v) = env_bool("PLATFORM_REVENUE_POST_PAPER", w) {
        c.platform_revenue.post_paper = v;
    }
    if let Some(v) = env_u64("PLATFORM_REVENUE_CSV_MAX_ROWS", w) {
        c.platform_revenue.csv_max_rows = v;
    }

    // --- Part A: landing routes / tip policy -----------------------------
    if let Some(v) = env_bool("LANDING_ENABLED", w) {
        c.landing.enabled = v;
    }
    if let Some(v) = env_bool("LANDING_PARALLEL_SEND", w) {
        c.landing.parallel_send = v;
    }
    if let Some(v) = env_u64("LANDING_FIRST_ACK_TIMEOUT_MS", w) {
        c.landing.first_ack_timeout_ms = v;
    }
    if let Some(v) = env_str("LANDING_TIP_MODE", w) {
        c.landing.tip.mode = v;
    }
    if let Some(v) = env_u64("LANDING_TIP_FLOOR_LAMPORTS", w) {
        c.landing.tip.floor_lamports = v;
    }
    if let Some(v) = env_u64("LANDING_TIP_CEILING_LAMPORTS", w) {
        c.landing.tip.ceiling_lamports = v;
    }
    if let Some(v) = env_u64("LANDING_TIP_PERCENTILE", w) {
        if v <= u8::MAX as u64 {
            c.landing.tip.percentile = v as u8;
        } else {
            w.push(format!(
                "LANDING_TIP_PERCENTILE: {v} is out of range (1..100)"
            ));
        }
    }
    if let Some(v) = env_bool("SHREDSTREAM_ENABLED", w) {
        c.landing.shredstream.enabled = v;
    }
    if let Some(v) = env_str("SHREDSTREAM_ENDPOINT", w) {
        c.landing.shredstream.endpoint = v;
    }

    // --- Part A: market data ---------------------------------------------
    if let Some(v) = env_bool("MARKET_DATA_CANDLES_ENABLED", w) {
        c.market_data.candles_enabled = v;
    }
    if let Some(v) = env_list("MARKET_DATA_TIMEFRAMES", w) {
        c.market_data.timeframes = v;
    }
    if let Some(v) = env_bool("MARKET_DATA_PERSIST", w) {
        c.market_data.persist = v;
    }
    if let Some(v) = env_u64("MARKET_DATA_FLUSH_INTERVAL_SECS", w) {
        c.market_data.flush_interval_secs = v;
    }
    if let Some(v) = env_u64("MARKET_DATA_RETENTION_DAYS", w) {
        c.market_data.retention_days = v;
    }
    if let Some(v) = env_u64("MARKET_DATA_TOKEN_META_TTL_SECS", w) {
        c.market_data.token_meta_ttl_secs = v;
    }

    // --- Part A: copy replay / discovery / wallet tracker ----------------
    if let Some(v) = env_bool("COPY_DURABLE_REPLAY", w) {
        c.copy.durable_replay = v;
    }
    if let Some(v) = env_bool("COPY_DISCOVERY_ENABLED", w) {
        c.copy.discovery.enabled = v;
    }
    if let Some(v) = env_u64("COPY_DISCOVERY_MIN_SAMPLES", w) {
        if v <= u32::MAX as u64 {
            c.copy.discovery.min_samples = v as u32;
        } else {
            w.push(format!("COPY_DISCOVERY_MIN_SAMPLES: {v} is out of range"));
        }
    }
    if let Some(v) = env_bool("COPY_WALLET_TRACKER_ENABLED", w) {
        c.copy.wallet_tracker.enabled = v;
    }

    // --- Part A: sniper migration / social / risk intel ------------------
    if let Some(v) = env_bool("SNIPER_MIGRATION_ENABLED", w) {
        c.sniper.migration.enabled = v;
    }
    if let Some(v) = env_u64("SNIPER_MIGRATION_FINAL_STRETCH_PCT", w) {
        if v <= 100 {
            c.sniper.migration.final_stretch_pct = v as u8;
        } else {
            w.push(format!(
                "SNIPER_MIGRATION_FINAL_STRETCH_PCT: {v} is out of range (0..100)"
            ));
        }
    }
    if let Some(v) = env_bool("SNIPER_SOCIAL_ENABLED", w) {
        c.sniper.social.enabled = v;
    }
    if let Some(v) = env_bool("SNIPER_RISK_INTEL_FAIL_CLOSED", w) {
        c.sniper.risk_intel.fail_closed = v;
    }

    // --- Part A: telegram UX ---------------------------------------------
    if let Some(v) = env_str("TELEGRAM_DEFAULT_LANGUAGE", w) {
        c.telegram.default_language = v;
    }
    if let Some(v) = env_bool("TELEGRAM_PANEL_ENABLED", w) {
        c.telegram.panel_enabled = v;
    }
    if let Some(v) = env_u64("TELEGRAM_PANEL_MAX_AGE_SECS", w) {
        c.telegram.panel_max_age_secs = v;
    }
    if let Some(v) = env_u64("TELEGRAM_CALLBACK_TTL_SECS", w) {
        c.telegram.callback_ttl_secs = v;
    }
    if let Some(v) = env_u64("TELEGRAM_CALLBACK_RATE_LIMIT_PER_MIN", w) {
        if v <= u32::MAX as u64 {
            c.telegram.callback_rate_limit_per_min = v as u32;
        } else {
            w.push(format!(
                "TELEGRAM_CALLBACK_RATE_LIMIT_PER_MIN: {v} is out of range"
            ));
        }
    }

    // --- Part A: crypto billing ------------------------------------------
    if let Some(v) = env_bool("BILLING_CRYPTO_ENABLED", w) {
        c.billing.crypto.enabled = v;
    }
    if let Some(v) = env_str("BILLING_CRYPTO_PAY_TO", w) {
        c.billing.crypto.pay_to = v;
    }
    if let Some(v) = env_str("BILLING_CRYPTO_ASSET", w) {
        c.billing.crypto.asset = v;
    }
    if let Some(v) = env_str("BILLING_CRYPTO_ASSET_MINT", w) {
        c.billing.crypto.asset_mint = v;
    }
    if let Some(v) = env_str("BILLING_CRYPTO_RATE_SOURCE", w) {
        c.billing.crypto.rate_source = v;
    }
    if let Some(v) = env_u64("BILLING_CRYPTO_REQUIRED_CONFIRMATIONS", w) {
        if v <= u32::MAX as u64 {
            c.billing.crypto.required_confirmations = v as u32;
        } else {
            w.push(format!(
                "BILLING_CRYPTO_REQUIRED_CONFIRMATIONS: {v} is out of range"
            ));
        }
    }

    // --- secrets (env only) ---
    c.secrets.solana_keypair = env_str("SOLANA_KEYPAIR", w)
        .or_else(|| env_str("KEYPAIR_PATH", w))
        .or_else(|| env_str("WALLET_PATH", w));
    c.secrets.polygon_private_key =
        env_str("POLYGON_PRIVATE_KEY", w).or_else(|| env_str("POLYMARKET_PRIVATE_KEY", w));
    c.secrets.telegram_bot_token =
        env_str(&c.telegram.bot_token_env.clone(), w).or_else(|| env_str("TELOXIDE_TOKEN", w));
    c.secrets.api_key = env_str(&c.api.api_key_env.clone(), w);
    c.secrets.poly_api_key = env_str("POLY_API_KEY", w);
    c.secrets.poly_api_secret = env_str("POLY_API_SECRET", w);
    c.secrets.poly_api_passphrase = env_str("POLY_API_PASSPHRASE", w);
}

/// Resolve the legacy control-plane API key: `secrets.api_key` first (it is
/// filled from the env var named by `[api].api_key_env` during load), then
/// the env var directly. `None` when no key is configured (open dev mode).
pub fn resolve_api_key(c: &Config) -> Option<String> {
    if let Some(k) = &c.secrets.api_key {
        if !k.trim().is_empty() {
            return Some(k.clone());
        }
    }
    std::env::var(&c.api.api_key_env)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// Reject non-finite settings without changing existing finite-value policy.
fn require_finite_config(label: &str, value: f64) -> BotResult<()> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(BotError::config(format!("{label} must be finite")))
    }
}

/// Part A vocabulary checks. Every list here is CLOSED: an unknown provider,
/// timeframe, window or language is a config error, never a silent default.
const LANDING_PROVIDERS: [&str; 8] = [
    "jito",
    "helius",
    "nozomi",
    "zeroslot",
    "nextblock",
    "bloxroute",
    "astralane",
    "blockrazor",
];
const CANDLE_TIMEFRAMES: [&str; 4] = ["1s", "1m", "5m", "1h"];
const DISCOVERY_WINDOWS: [&str; 4] = ["7d", "30d", "90d", "all"];
const RISK_INTEL_PROVIDERS: [&str; 4] = ["rugcheck", "goplus", "birdeye", "dexscreener"];
const SOCIAL_SOURCE_KINDS: [&str; 2] = ["x_feed", "telegram_channels"];
const UI_LANGUAGES: [&str; 2] = ["en", "bn"];

/// Reject a duplicate entry in a closed-vocabulary list. Duplicates are a
/// config bug (two routes with the same name would race each other), not a
/// harmless repetition.
fn reject_duplicates(label: &str, values: &[String]) -> BotResult<()> {
    let mut seen = std::collections::BTreeSet::new();
    for v in values {
        let key = v.trim().to_ascii_lowercase();
        if !seen.insert(key) {
            return Err(BotError::config(format!(
                "{label} contains the duplicate entry '{v}'"
            )));
        }
    }
    Ok(())
}

/// Part A validation: revenue posting, landing routes, market data, copy
/// discovery, sniper intelligence, Telegram UX and crypto billing.
///
/// The governing rule is the repo's `layout_verified` pattern: an enabled
/// integration whose endpoint or wire layout has not been verified REFUSES
/// to start. Nothing here guesses a vendor URL, a minimum tip or a schema.
fn validate_part_a(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    // ---- realized platform revenue --------------------------------------
    let rev = &c.platform_revenue;
    if !rev.confirmed_only {
        return Err(BotError::config(
            "platform_revenue.confirmed_only must be true — an unproven broadcast is not revenue",
        ));
    }
    if rev.enabled && rev.csv_max_rows == 0 {
        return Err(BotError::config(
            "platform_revenue.csv_max_rows must be > 0 when platform_revenue.enabled is on",
        ));
    }

    // ---- landing ---------------------------------------------------------
    let landing = &c.landing;
    if landing.enabled && landing.providers.is_empty() {
        return Err(BotError::config(
            "landing.enabled requires at least one [[landing.providers]] entry",
        ));
    }
    if landing.first_ack_timeout_ms == 0 {
        return Err(BotError::config("landing.first_ack_timeout_ms must be > 0"));
    }
    if landing.breaker_failure_threshold == 0 {
        return Err(BotError::config(
            "landing.breaker_failure_threshold must be >= 1",
        ));
    }
    if landing.breaker_open_ms == 0 {
        return Err(BotError::config("landing.breaker_open_ms must be > 0"));
    }
    let names: Vec<String> = landing.providers.iter().map(|p| p.name.clone()).collect();
    reject_duplicates("landing.providers", &names)?;
    for p in &landing.providers {
        let name = p.name.trim().to_ascii_lowercase();
        if !LANDING_PROVIDERS.contains(&name.as_str()) {
            return Err(BotError::config(format!(
                "landing.providers: unknown provider '{}' (expected one of {})",
                p.name,
                LANDING_PROVIDERS.join("/")
            )));
        }
        if p.timeout_ms == 0 {
            return Err(BotError::config(format!(
                "landing.providers[{name}].timeout_ms must be > 0"
            )));
        }
        if p.enabled {
            if p.url.trim().is_empty() {
                return Err(BotError::config(format!(
                    "landing.providers[{name}].url must be set — no endpoint is guessed"
                )));
            }
            if !p.layout_verified {
                return Err(BotError::config(format!(
                    "landing.providers[{name}].layout_verified must be true before the route may send \
                     (verify the provider's current docs or record a fixture first)"
                )));
            }
        }
    }
    let tip = &landing.tip;
    match tip.mode.trim().to_ascii_lowercase().as_str() {
        "fixed" | "percentile" => {}
        other => {
            return Err(BotError::config(format!(
                "landing.tip.mode = {other:?} — must be \"fixed\" or \"percentile\""
            )));
        }
    }
    if tip.floor_lamports > tip.ceiling_lamports {
        return Err(BotError::config(
            "landing.tip.floor_lamports must be <= landing.tip.ceiling_lamports",
        ));
    }
    if tip.percentile == 0 || tip.percentile > 100 {
        return Err(BotError::config(
            "landing.tip.percentile must be in 1..=100",
        ));
    }
    if landing.shredstream.enabled && landing.shredstream.endpoint.trim().is_empty() {
        return Err(BotError::config(
            "landing.shredstream.endpoint must be set when landing.shredstream.enabled is on",
        ));
    }
    if landing.shredstream.enabled && !landing.enabled {
        w.push(
            "landing.shredstream.enabled is on but landing.enabled is off — intake will not be used"
                .into(),
        );
    }

    // ---- market data -----------------------------------------------------
    let md = &c.market_data;
    if md.timeframes.is_empty() {
        return Err(BotError::config("market_data.timeframes must not be empty"));
    }
    reject_duplicates("market_data.timeframes", &md.timeframes)?;
    for tf in &md.timeframes {
        if !CANDLE_TIMEFRAMES.contains(&tf.trim().to_ascii_lowercase().as_str()) {
            return Err(BotError::config(format!(
                "market_data.timeframes: unknown timeframe '{tf}' (expected {})",
                CANDLE_TIMEFRAMES.join("/")
            )));
        }
    }
    if md.max_buckets_per_series == 0 {
        return Err(BotError::config(
            "market_data.max_buckets_per_series must be > 0",
        ));
    }
    if md.persist && !md.candles_enabled {
        return Err(BotError::config(
            "market_data.persist requires market_data.candles_enabled",
        ));
    }
    if md.candles_enabled && md.flush_interval_secs == 0 {
        return Err(BotError::config(
            "market_data.flush_interval_secs must be > 0 when candles_enabled",
        ));
    }
    if md.token_meta_ttl_secs > 0 && md.token_meta_max_entries == 0 {
        return Err(BotError::config(
            "market_data.token_meta_max_entries must be > 0 when token_meta_ttl_secs > 0",
        ));
    }

    // ---- copy discovery / wallet tracker ---------------------------------
    let disc = &c.copy.discovery;
    if disc.min_samples == 0 {
        return Err(BotError::config(
            "copy.discovery.min_samples must be >= 1 (an unsampled wallet is never ranked)",
        ));
    }
    if disc.windows.is_empty() {
        return Err(BotError::config("copy.discovery.windows must not be empty"));
    }
    reject_duplicates("copy.discovery.windows", &disc.windows)?;
    for window in &disc.windows {
        if !DISCOVERY_WINDOWS.contains(&window.trim().to_ascii_lowercase().as_str()) {
            return Err(BotError::config(format!(
                "copy.discovery.windows: unknown window '{window}' (expected {})",
                DISCOVERY_WINDOWS.join("/")
            )));
        }
    }
    if disc.method_version.trim().is_empty() {
        return Err(BotError::config(
            "copy.discovery.method_version must not be empty",
        ));
    }
    if disc.enabled {
        if disc.refresh_interval_secs == 0 {
            return Err(BotError::config(
                "copy.discovery.refresh_interval_secs must be > 0 when copy.discovery.enabled is on",
            ));
        }
        if disc.max_candidates == 0 {
            return Err(BotError::config(
                "copy.discovery.max_candidates must be > 0 when copy.discovery.enabled is on",
            ));
        }
        if !disc.exclude_wash {
            w.push(
                "copy.discovery.exclude_wash is off — wash/self-transfer round trips will inflate leader scores"
                    .into(),
            );
        }
    }
    if c.copy.wallet_tracker.enabled && c.copy.wallet_tracker.initial_lookback_secs == 0 {
        return Err(BotError::config(
            "copy.wallet_tracker.initial_lookback_secs must be > 0 when the tracker is enabled",
        ));
    }

    // ---- sniper migration / social / risk intel ---------------------------
    let mig = &c.sniper.migration;
    if mig.final_stretch_pct == 0 || mig.final_stretch_pct > 100 {
        return Err(BotError::config(
            "sniper.migration.final_stretch_pct must be in 1..=100",
        ));
    }
    if mig.enabled {
        if mig.poll_interval_ms == 0 {
            return Err(BotError::config(
                "sniper.migration.poll_interval_ms must be > 0 when the watcher is enabled",
            ));
        }
        if mig.pool_watch_secs == 0 {
            return Err(BotError::config(
                "sniper.migration.pool_watch_secs must be > 0 when the watcher is enabled",
            ));
        }
    }
    let social = &c.sniper.social;
    if !social.require_all_gates {
        return Err(BotError::config(
            "sniper.social.require_all_gates must be true — a social mention never bypasses a risk gate",
        ));
    }
    if social.enabled && social.sources.is_empty() {
        return Err(BotError::config(
            "sniper.social.enabled requires at least one [[sniper.social.sources]] entry",
        ));
    }
    for s in &social.sources {
        let kind = s.kind.trim().to_ascii_lowercase();
        if !SOCIAL_SOURCE_KINDS.contains(&kind.as_str()) {
            return Err(BotError::config(format!(
                "sniper.social.sources: unknown kind '{}' (expected {})",
                s.kind,
                SOCIAL_SOURCE_KINDS.join("/")
            )));
        }
        if s.enabled {
            if s.target.trim().is_empty() {
                return Err(BotError::config(format!(
                    "sniper.social.sources[{kind}].target must be set"
                )));
            }
            if !s.layout_verified {
                return Err(BotError::config(format!(
                    "sniper.social.sources[{kind}].layout_verified must be true before the feed is parsed"
                )));
            }
            if s.poll_interval_secs == 0 {
                return Err(BotError::config(format!(
                    "sniper.social.sources[{kind}].poll_interval_secs must be > 0"
                )));
            }
        }
    }
    let intel = &c.sniper.risk_intel;
    let intel_names: Vec<String> = intel.providers.iter().map(|p| p.name.clone()).collect();
    reject_duplicates("sniper.risk_intel.providers", &intel_names)?;
    for p in &intel.providers {
        let name = p.name.trim().to_ascii_lowercase();
        if !RISK_INTEL_PROVIDERS.contains(&name.as_str()) {
            return Err(BotError::config(format!(
                "sniper.risk_intel.providers: unknown provider '{}' (expected {})",
                p.name,
                RISK_INTEL_PROVIDERS.join("/")
            )));
        }
        if p.timeout_ms == 0 {
            return Err(BotError::config(format!(
                "sniper.risk_intel.providers[{name}].timeout_ms must be > 0"
            )));
        }
        if p.breaker_failure_threshold == 0 {
            return Err(BotError::config(format!(
                "sniper.risk_intel.providers[{name}].breaker_failure_threshold must be >= 1"
            )));
        }
        if p.enabled {
            if p.base_url.trim().is_empty() {
                return Err(BotError::config(format!(
                    "sniper.risk_intel.providers[{name}].base_url must be set — no endpoint is guessed"
                )));
            }
            if !p.layout_verified {
                return Err(BotError::config(format!(
                    "sniper.risk_intel.providers[{name}].layout_verified must be true before the \
                     provider is queried (current docs or a recorded fixture)"
                )));
            }
        }
    }
    if !intel.fail_closed && intel.providers.iter().any(|p| p.enabled) {
        w.push(
            "sniper.risk_intel.fail_closed is off while a provider is enabled — an unreachable \
             provider will SKIP its gate instead of refusing the entry"
                .into(),
        );
    }

    // ---- telegram UX -----------------------------------------------------
    let tg = &c.telegram;
    if !UI_LANGUAGES.contains(&tg.default_language.trim().to_ascii_lowercase().as_str()) {
        return Err(BotError::config(format!(
            "telegram.default_language = {:?} — must be one of {}",
            tg.default_language,
            UI_LANGUAGES.join("/")
        )));
    }
    if tg.callback_ttl_secs == 0 {
        return Err(BotError::config("telegram.callback_ttl_secs must be > 0"));
    }
    if tg.panel_enabled && !tg.enabled {
        return Err(BotError::config(
            "telegram.panel_enabled requires telegram.enabled",
        ));
    }
    if tg.enabled && tg.callback_rate_limit_per_min == 0 {
        w.push(
            "telegram.callback_rate_limit_per_min = 0 refuses every inline-button tap (fail-closed)"
                .into(),
        );
    }

    // ---- crypto billing --------------------------------------------------
    let crypto = &c.billing.crypto;
    if crypto.enabled {
        if !crypto.chain.trim().eq_ignore_ascii_case("solana") {
            return Err(BotError::config(
                "billing.crypto.chain must be \"solana\" — no other chain adapter is verified",
            ));
        }
        if !matches!(
            crypto.asset.trim().to_ascii_uppercase().as_str(),
            "SOL" | "USDC"
        ) {
            return Err(BotError::config(
                "billing.crypto.asset must be \"SOL\" or \"USDC\"",
            ));
        }
        if crypto.pay_to.trim().is_empty() {
            return Err(BotError::config(
                "billing.crypto.pay_to must be set — an invoice with no receiving address is refused",
            ));
        }
        if crypto.asset_mint.trim().is_empty() {
            return Err(BotError::config(
                "billing.crypto.asset_mint must be set explicitly (never derived from a symbol)",
            ));
        }
        if crypto.required_confirmations == 0 {
            return Err(BotError::config(
                "billing.crypto.required_confirmations must be >= 1",
            ));
        }
        if crypto.invoice_ttl_secs == 0 {
            return Err(BotError::config(
                "billing.crypto.invoice_ttl_secs must be > 0",
            ));
        }
        if crypto.rate_source.trim().is_empty() {
            return Err(BotError::config(
                "billing.crypto.rate_source must be set — an unpriced invoice cannot be settled",
            ));
        }
    }
    if crypto.decimals > 18 {
        return Err(BotError::config("billing.crypto.decimals must be <= 18"));
    }
    Ok(())
}

/// Sniper-engine specific validation (slippage engine, safety gates, exit
/// hardening, exposure controls). Split out so the rules stay readable.
fn validate_sniper_engine(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    let sn = &c.sniper;
    for (label, value) in [
        ("sniper.take_profit_pct", sn.take_profit_pct),
        ("sniper.stop_loss_pct", sn.stop_loss_pct),
        ("sniper.trailing_stop_pct", sn.trailing_stop_pct),
    ] {
        if let Some(value) = value {
            require_finite_config(label, value)?;
        }
    }
    if let Some(advanced) = &sn.advanced_exit {
        for level in &advanced.ladder {
            require_finite_config(
                "sniper.advanced_exit.ladder.trigger_multiple",
                level.trigger_multiple,
            )?;
            require_finite_config(
                "sniper.advanced_exit.ladder.sell_fraction",
                level.sell_fraction,
            )?;
        }
        if let Some(rule) = advanced.break_even {
            require_finite_config(
                "sniper.advanced_exit.break_even.activation_multiple",
                rule.activation_multiple,
            )?;
            require_finite_config("sniper.advanced_exit.break_even.buffer", rule.buffer)?;
        }
    }
    let mode = sn.slippage_mode_normalized();
    if !matches!(mode.as_str(), "fixed" | "liquidity_aware" | "price_impact") {
        return Err(BotError::config(format!(
            "sniper.slippage_mode = \"{}\" — expected \"fixed\", \"liquidity_aware\" or \"price_impact\"",
            sn.slippage_mode
        )));
    }
    for (label, v) in [
        ("sniper.pumpswap_slippage_pct", sn.pumpswap_slippage_pct),
        ("sniper.raydium_slippage_pct", sn.raydium_slippage_pct),
        (
            "sniper.raydium_cpmm_slippage_pct",
            sn.raydium_cpmm_slippage_pct,
        ),
        (
            "sniper.raydium_launchlab_slippage_pct",
            sn.raydium_launchlab_slippage_pct,
        ),
    ] {
        if let Some(v) = v {
            if !v.is_finite() || !(0.0..=100.0).contains(&v) {
                return Err(BotError::config(format!("{label} must be in [0, 100]")));
            }
        }
    }
    for (mint, bps) in &sn.slippage_overrides_bps {
        if mint.trim().is_empty() {
            return Err(BotError::config(
                "sniper.slippage_overrides_bps contains an empty mint key",
            ));
        }
        if *bps > 10_000 {
            return Err(BotError::config(format!(
                "sniper.slippage_overrides_bps[{mint}] = {bps} must be <= 10000"
            )));
        }
        if *bps > c.risk.max_slippage_bps {
            w.push(format!(
                "sniper.slippage_overrides_bps[{mint}] = {bps} exceeds risk.max_slippage_bps = {} — it will be clamped",
                c.risk.max_slippage_bps
            ));
        }
    }
    if sn.max_price_impact_bps > 10_000 {
        return Err(BotError::config(
            "sniper.max_price_impact_bps must be <= 10000",
        ));
    }
    if sn.max_entry_fee_lamports > 0 {
        if sn.max_entry_fee_lamports < LAMPORTS_PER_SIGNATURE {
            return Err(BotError::config(format!(
                "sniper.max_entry_fee_lamports must be 0 (off) or >= {LAMPORTS_PER_SIGNATURE} \
                 (the base fee of one signature)"
            )));
        }
        // The configured first-attempt fee alone must fit, or every entry is
        // FEE_LIMIT before it starts (the pipeline also prices retries and
        // the adaptive ceiling; this is the floor of that estimate).
        let ex = &c.execution;
        let priority = (ex.priority_fee_micro_lamports as u128 * ex.compute_unit_limit as u128)
            .div_ceil(1_000_000);
        let tip = if ex.use_jito { ex.jito_tip_lamports } else { 0 };
        let floor = (LAMPORTS_PER_SIGNATURE as u128)
            .saturating_add(priority)
            .saturating_add(tip as u128);
        if floor > sn.max_entry_fee_lamports as u128 {
            w.push(format!(
                "sniper.max_entry_fee_lamports = {} is below the fee of the configured first \
                 attempt ({floor} lamports = {LAMPORTS_PER_SIGNATURE} base + \
                 priority_fee_micro_lamports × compute_unit_limit{}) — every sniper entry will \
                 be rejected as FEE_LIMIT",
                sn.max_entry_fee_lamports,
                if ex.use_jito {
                    " + jito_tip_lamports"
                } else {
                    ""
                }
            ));
        }
    }
    if !sn.min_liquidity_sol.is_finite() || sn.min_liquidity_sol < 0.0 {
        return Err(BotError::config("sniper.min_liquidity_sol must be >= 0"));
    }
    if !sn.max_creator_initial_buy_sol.is_finite() || sn.max_creator_initial_buy_sol < 0.0 {
        return Err(BotError::config(
            "sniper.max_creator_initial_buy_sol must be >= 0",
        ));
    }
    if !sn.min_pool_supply_fraction.is_finite()
        || !(0.0..=1.0).contains(&sn.min_pool_supply_fraction)
    {
        return Err(BotError::config(
            "sniper.min_pool_supply_fraction must be in [0, 1]",
        ));
    }
    if !sn.max_top_holder_pct.is_finite() || !(0.0..=100.0).contains(&sn.max_top_holder_pct) {
        return Err(BotError::config(
            "sniper.max_top_holder_pct must be in [0, 100]",
        ));
    }
    if !sn.max_bundler_ratio.is_finite() || !(0.0..=1.0).contains(&sn.max_bundler_ratio) {
        return Err(BotError::config(
            "sniper.max_bundler_ratio must be in [0, 1]",
        ));
    }
    if sn.max_snapshot_age_ms == 0 {
        return Err(BotError::config("sniper.max_snapshot_age_ms must be > 0"));
    }
    if sn.stale_position_exit_secs < 0 {
        return Err(BotError::config(
            "sniper.stale_position_exit_secs must be >= 0 (0 = off)",
        ));
    }
    if sn.exit_retry_backoff_secs == 0 {
        w.push(
            "sniper.exit_retry_backoff_secs = 0 — a failed exit is retried on every sweep".into(),
        );
    }
    if !(0.0..=1.0).contains(&sn.take_profit_sell_fraction) {
        return Err(BotError::config(
            "sniper.take_profit_sell_fraction must be in [0, 1]",
        ));
    }
    if sn.trade_raydium && !sn.use_log_subscription && !sn.use_transaction_subscribe {
        w.push(
            "sniper.trade_raydium is on but neither use_log_subscription nor use_transaction_subscribe is — Raydium pools are only detectable through a Solana websocket feed"
                .into(),
        );
    }
    if sn.trade_pumpswap && !sn.use_log_subscription && !sn.use_transaction_subscribe {
        w.push(
            "sniper.trade_pumpswap is on but neither use_log_subscription nor use_transaction_subscribe is — PumpSwap pool creations are only detectable through a Solana websocket feed"
                .into(),
        );
    }
    if sn.trade_raydium_cpmm && !sn.use_log_subscription && !sn.use_transaction_subscribe {
        w.push(
            "sniper.trade_raydium_cpmm is on but neither use_log_subscription nor use_transaction_subscribe is — CPMM pools are only detectable through a Solana websocket feed"
                .into(),
        );
    }
    if sn.trade_raydium_launchlab && !sn.use_log_subscription && !sn.use_transaction_subscribe {
        w.push(
            "sniper.trade_raydium_launchlab is on but neither use_log_subscription nor use_transaction_subscribe is — LaunchLab pools are only detectable through a Solana websocket feed"
                .into(),
        );
    }
    if sn.record_launch_dataset {
        if sn.launch_dataset_dir.trim().is_empty() {
            return Err(BotError::config(
                "sniper.record_launch_dataset is on but sniper.launch_dataset_dir / DATASET_DIR is empty",
            ));
        }
        if sn.launch_dataset_chunk_max_records == 0 {
            return Err(BotError::config(
                "sniper.launch_dataset_chunk_max_records must be > 0",
            ));
        }
        if sn.launch_dataset_chunk_max_bytes == 0 {
            return Err(BotError::config(
                "sniper.launch_dataset_chunk_max_bytes must be > 0",
            ));
        }
        if sn.launch_dataset_channel_capacity == 0 {
            return Err(BotError::config(
                "sniper.launch_dataset_channel_capacity must be > 0",
            ));
        }
        if !sn.use_log_subscription && !sn.use_transaction_subscribe && !sn.use_pumpportal {
            w.push(
                "sniper.record_launch_dataset is on but no launch feed is enabled — the recorder will seal an empty dataset"
                    .into(),
            );
        }
    }
    let r = &c.risk;
    for (label, v) in [
        (
            "risk.sniper_max_position_quote",
            r.sniper_max_position_quote,
        ),
        (
            "risk.sniper_max_total_exposure_quote",
            r.sniper_max_total_exposure_quote,
        ),
        (
            "risk.sniper_daily_loss_limit_quote",
            r.sniper_daily_loss_limit_quote,
        ),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if r.sniper_token_cooldown_secs < 0 || r.sniper_failed_entry_cooldown_secs < 0 {
        return Err(BotError::config(
            "risk.sniper_token_cooldown_secs / sniper_failed_entry_cooldown_secs must be >= 0",
        ));
    }
    if r.sniper_max_position_quote > r.max_position_quote && r.max_position_quote > 0.0 {
        w.push(format!(
            "risk.sniper_max_position_quote = {} exceeds risk.max_position_quote = {} — the generic cap still applies",
            r.sniper_max_position_quote, r.max_position_quote
        ));
    }
    if r.sniper_emergency_disable {
        w.push("risk.sniper_emergency_disable is set — every sniper ENTRY will be refused".into());
    }
    Ok(())
}

/// Copy-trading engine settings (TASK 3): the `[copy]` pipeline knobs and
/// the Module-2 exposure controls in `[risk]`.
fn validate_copy_engine(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    let cp = &c.copy;
    require_finite_config("copy.slippage_pct", cp.slippage_pct)?;
    if cp.max_event_age_secs < 0 {
        return Err(BotError::config(
            "copy.max_event_age_secs must be >= 0 (0 = off)",
        ));
    }
    for (label, v) in [
        ("copy.max_sol_per_trade", cp.max_sol_per_trade),
        ("copy.min_mirror_sol", cp.min_mirror_sol),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if !cp.max_balance_fraction.is_finite() || !(0.0..=1.0).contains(&cp.max_balance_fraction) {
        return Err(BotError::config(
            "copy.max_balance_fraction must be in [0, 1] (0 = off)",
        ));
    }
    if cp.recovery_lookback_hours < 0 {
        return Err(BotError::config(
            "copy.recovery_lookback_hours must be >= 0 (0 = off)",
        ));
    }
    for wallet in &cp.wallets {
        for (label, value) in [
            ("copy.wallets.fixed_sol", wallet.fixed_sol),
            (
                "copy.wallets.fraction_of_their_size",
                Some(wallet.fraction_of_their_size),
            ),
            ("copy.wallets.max_sol", Some(wallet.max_sol)),
            ("copy.wallets.min_sol", Some(wallet.min_sol)),
            ("copy.wallets.slippage_pct", wallet.slippage_pct),
        ] {
            if let Some(value) = value {
                require_finite_config(label, value)?;
            }
        }
        if !wallet.max_exposure_sol.is_finite() || wallet.max_exposure_sol < 0.0 {
            return Err(BotError::config(format!(
                "copy wallet {} max_exposure_sol must be >= 0 (0 = off)",
                wallet.address
            )));
        }
        if wallet.max_staleness_secs < 0 {
            return Err(BotError::config(format!(
                "copy wallet {} max_staleness_secs must be >= 0 (0 = off)",
                wallet.address
            )));
        }
    }
    if cp.enabled && cp.reconcile_auto_exit {
        w.push(
            "copy.reconcile_auto_exit is on — reconciliation may SELL a mirrored position whose leader fully exited"
                .into(),
        );
    }
    if cp.enabled && cp.reconcile_interval_secs == 0 {
        w.push("copy.reconcile_interval_secs = 0 — leader activity is never reconciled against mirrored positions".into());
    }
    if cp.enabled && cp.wallets.iter().all(|wl| wl.paused) && !cp.wallets.is_empty() {
        w.push(
            "copy trading enabled but every configured wallet is paused — nothing will be mirrored"
                .into(),
        );
    }
    let r = &c.risk;
    for (label, v) in [
        ("risk.copy_max_position_quote", r.copy_max_position_quote),
        (
            "risk.copy_max_total_exposure_quote",
            r.copy_max_total_exposure_quote,
        ),
        (
            "risk.copy_daily_loss_limit_quote",
            r.copy_daily_loss_limit_quote,
        ),
        (
            "risk.copy_max_leader_exposure_quote",
            r.copy_max_leader_exposure_quote,
        ),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if r.copy_failed_entry_cooldown_secs < 0 {
        return Err(BotError::config(
            "risk.copy_failed_entry_cooldown_secs must be >= 0",
        ));
    }
    if r.copy_max_position_quote > r.max_position_quote && r.max_position_quote > 0.0 {
        w.push(format!(
            "risk.copy_max_position_quote = {} exceeds risk.max_position_quote = {} — the generic cap still applies",
            r.copy_max_position_quote, r.max_position_quote
        ));
    }
    if r.copy_emergency_disable {
        w.push("risk.copy_emergency_disable is set — every mirrored ENTRY will be refused".into());
    }
    Ok(())
}

/// TASK 4: Polymarket order-pipeline and exposure-control invariants.
fn validate_polymarket_engine(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    let p = &c.polymarket;
    for (label, value) in [
        ("polymarket.copy_size_multiplier", p.copy_size_multiplier),
        ("polymarket.copy_min_stake_usd", p.copy_min_stake_usd),
        ("polymarket.copy_max_stake_usd", p.copy_max_stake_usd),
        ("polymarket.copy_max_price", p.copy_max_price),
    ] {
        require_finite_config(label, value)?;
    }
    for (label, v) in [
        ("polymarket.stake_usd", p.stake_usd),
        ("polymarket.min_order_size", p.min_order_size),
    ] {
        if !v.is_finite() || v <= 0.0 {
            return Err(BotError::config(format!("{label} must be > 0")));
        }
    }
    for (label, v) in [
        ("polymarket.min_edge", p.min_edge),
        ("polymarket.min_liquidity_usd", p.min_liquidity_usd),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0")));
        }
    }
    for (label, v) in [
        ("polymarket.max_spread", p.max_spread),
        ("polymarket.reprice_threshold", p.reprice_threshold),
    ] {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(BotError::config(format!(
                "{label} must be in [0, 1] (probability units, 0 = off)"
            )));
        }
    }
    for (label, v) in [
        ("polymarket.quote_max_age_secs", p.quote_max_age_secs),
        (
            "polymarket.min_time_to_resolution_secs",
            p.min_time_to_resolution_secs,
        ),
        ("polymarket.order_ttl_secs", p.order_ttl_secs),
        ("polymarket.expiration_secs", p.expiration_secs),
    ] {
        if v < 0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if p.order_poll_interval_secs == 0 {
        return Err(BotError::config(
            "polymarket.order_poll_interval_secs must be > 0",
        ));
    }
    let order_type = p.order_type.trim().to_ascii_uppercase();
    if !matches!(order_type.as_str(), "GTC" | "GTD" | "FOK" | "FAK") {
        return Err(BotError::config(format!(
            "polymarket.order_type = \"{}\" — expected GTC, GTD, FOK or FAK",
            p.order_type
        )));
    }
    if order_type == "GTD" && p.expiration_secs == 0 {
        return Err(BotError::config(
            "polymarket.order_type = GTD requires expiration_secs > 0",
        ));
    }
    if p.max_open_markets == 0 {
        return Err(BotError::config("polymarket.max_open_markets must be > 0"));
    }
    if p.enabled && p.reconcile_interval_secs == 0 {
        w.push(
            "polymarket.reconcile_interval_secs = 0 — local orders are never compared with the venue"
                .into(),
        );
    }
    if p.enabled && p.reconcile_cancel_orphans {
        w.push(
            "polymarket.reconcile_cancel_orphans is on — reconciliation will CANCEL venue orders it does not recognise"
                .into(),
        );
    }
    if p.enabled && !p.cancel_on_shutdown && !p.heartbeat {
        w.push(
            "polymarket.cancel_on_shutdown and heartbeat are both off — resting orders survive a crash unattended"
                .into(),
        );
    }
    let r = &c.risk;
    for (label, v) in [
        ("risk.poly_max_position_quote", r.poly_max_position_quote),
        (
            "risk.poly_max_total_exposure_quote",
            r.poly_max_total_exposure_quote,
        ),
        (
            "risk.poly_max_market_exposure_quote",
            r.poly_max_market_exposure_quote,
        ),
        (
            "risk.poly_daily_loss_limit_quote",
            r.poly_daily_loss_limit_quote,
        ),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if r.poly_max_position_quote > r.max_position_quote && r.max_position_quote > 0.0 {
        w.push(format!(
            "risk.poly_max_position_quote = {} exceeds risk.max_position_quote = {} — the generic cap still applies",
            r.poly_max_position_quote, r.max_position_quote
        ));
    }
    if r.poly_emergency_disable {
        w.push(
            "risk.poly_emergency_disable is set — every Polymarket ENTRY will be refused".into(),
        );
    }
    Ok(())
}

/// TASK 6 `[ha]` sanity: a known mode, sane heartbeat/lease windows and
/// only known role names in `required_roles`.
fn validate_ha(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    let ha = &c.ha;
    if crate::ha::HaMode::parse(&ha.mode).is_none() {
        return Err(BotError::config(format!(
            "ha.mode '{}' is unknown (use single | active_passive | active_active)",
            ha.mode
        )));
    }
    if ha.heartbeat_secs == 0 {
        return Err(BotError::config("ha.heartbeat_secs must be >= 1"));
    }
    if ha.heartbeat_timeout_secs > 0
        && ha.heartbeat_timeout_secs < ha.heartbeat_secs.saturating_mul(2)
    {
        w.push(format!(
            "ha.heartbeat_timeout_secs ({}) is less than twice ha.heartbeat_secs ({}); a single missed beat would mark this worker stale — the effective timeout is raised to {}s",
            ha.heartbeat_timeout_secs,
            ha.heartbeat_secs,
            ha.heartbeat_timeout().as_secs()
        ));
    }
    if ha.role_lease_secs > 0 && ha.role_lease_secs < 5 {
        w.push(format!(
            "ha.role_lease_secs ({}) is below the 5s floor; the floor is used",
            ha.role_lease_secs
        ));
    }
    for r in &ha.required_roles {
        if crate::ha::LeaseRole::parse(r).is_none() {
            return Err(BotError::config(format!(
                "ha.required_roles: unknown role '{r}' (use reconciliation | recovery | accounting_maintenance | state_sync | feed:<name>)"
            )));
        }
    }
    if ha.ha_mode().is_clustered() && !c.database.enabled {
        return Err(BotError::config(format!(
            "ha.mode = '{}' needs [database].enabled = true: worker registration, leases and cursors must be durable and shared, and the in-memory store is process-local",
            ha.mode
        )));
    }
    Ok(())
}

/// TASK 5 `[global_risk]` sanity: finite non-negative limits, positive
/// rates, known venue names, a fraction for the drawdown percentage.
fn validate_global_risk(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    let g = &c.global_risk;
    // The reservation window is a safety bound, not a tuning knob: 0 would
    // release capacity instantly (two entries could both pass a cap) and an
    // unbounded value would let one crashed attempt block the deployment.
    if !(1..=3600).contains(&g.entry_reservation_ttl_secs) {
        return Err(BotError::config(format!(
            "global_risk.entry_reservation_ttl_secs must be in 1..=3600 (got {})",
            g.entry_reservation_ttl_secs
        )));
    }
    if g.reference_asset.trim().is_empty() {
        return Err(BotError::config(
            "global_risk.reference_asset must not be empty",
        ));
    }
    for (label, v) in [
        ("global_risk.capital_base_ref", g.capital_base_ref),
        (
            "global_risk.max_portfolio_exposure_ref",
            g.max_portfolio_exposure_ref,
        ),
        (
            "global_risk.max_wallet_exposure_ref",
            g.max_wallet_exposure_ref,
        ),
        (
            "global_risk.max_venue_exposure_ref",
            g.max_venue_exposure_ref,
        ),
        (
            "global_risk.max_strategy_exposure_ref",
            g.max_strategy_exposure_ref,
        ),
        (
            "global_risk.max_asset_exposure_ref",
            g.max_asset_exposure_ref,
        ),
        (
            "global_risk.max_order_notional_ref",
            g.max_order_notional_ref,
        ),
        ("global_risk.max_daily_loss_ref", g.max_daily_loss_ref),
        ("global_risk.max_drawdown_ref", g.max_drawdown_ref),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(BotError::config(format!("{label} must be >= 0 (0 = off)")));
        }
    }
    if !g.max_drawdown_pct.is_finite() || !(0.0..=1.0).contains(&g.max_drawdown_pct) {
        return Err(BotError::config(
            "global_risk.max_drawdown_pct must be in [0, 1] (0 = off)",
        ));
    }
    if g.max_drawdown_pct > 0.0 && g.capital_base_ref <= 0.0 {
        w.push(
            "global_risk.max_drawdown_pct is set but capital_base_ref is 0 — the percentage limit is inactive"
                .into(),
        );
    }
    for (asset, rate) in &g.reference_rates {
        if asset.trim().is_empty() {
            return Err(BotError::config(
                "global_risk.reference_rates: asset name must not be empty",
            ));
        }
        if !rate.is_finite() || *rate <= 0.0 {
            return Err(BotError::config(format!(
                "global_risk.reference_rates.{asset} must be a positive number"
            )));
        }
    }
    for v in &g.killed_venues {
        if Venue::parse(v.trim()).is_none() {
            return Err(BotError::config(format!(
                "global_risk.killed_venues: unknown venue '{v}' (use Venue names such as polymarket, pump.fun, pumpswap, raydium-amm-v4, raydium-clmm, jupiter, paper)"
            )));
        }
    }
    for st in &g.killed_strategies {
        if st.trim().is_empty() {
            return Err(BotError::config(
                "global_risk.killed_strategies: strategy label must not be empty",
            ));
        }
    }
    if g.needs_reference_rates() && !g.reference_rates.contains_key("SOL") {
        w.push(
            "global_risk: reference-denominated limits are on but reference_rates has no SOL entry — Solana entries will be refused (reference_rate_missing) until one is configured"
                .into(),
        );
    }
    Ok(())
}

/// Parse one CIDR. Shared with the server's tenant allowlist and proxy trust
/// policy so configuration validation and enforcement cannot drift.
pub fn parse_cidr(value: &str) -> Option<(std::net::IpAddr, u8)> {
    let (address, prefix) = value.trim().split_once('/')?;
    let address: std::net::IpAddr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    let max = if address.is_ipv4() { 32 } else { 128 };
    if prefix > max {
        return None;
    }
    Some((address, prefix))
}

fn trusted_proxies_from_env(value: &str) -> Vec<String> {
    if value.trim().is_empty() {
        Vec::new()
    } else {
        value.split(',').map(|v| v.trim().to_string()).collect()
    }
}

/// Whether the configured bind is local-only. Shared by startup and preflight.
pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]" | ""
    )
}

fn validate(c: &Config, w: &mut Vec<String>) -> BotResult<()> {
    for cidr in &c.api.trusted_proxies {
        if parse_cidr(cidr).is_none() {
            return Err(BotError::config(format!(
                "invalid api.trusted_proxies CIDR: {cidr:?}"
            )));
        }
    }
    // --- signing identities (key-custody boundary) ---
    let mut seen: Vec<&str> = Vec::new();
    seen.push(PRIMARY_SIGNER_IDENTITY);
    for id in &c.signing.identities {
        let name = id.name.trim();
        if name.is_empty() {
            return Err(BotError::config(
                "signing.identities: name must not be empty",
            ));
        }
        if name == PRIMARY_SIGNER_IDENTITY {
            return Err(BotError::config(format!(
                "signing.identities: '{PRIMARY_SIGNER_IDENTITY}' is reserved for the main wallet \
                 and cannot be redefined"
            )));
        }
        if seen.contains(&name) {
            return Err(BotError::config(format!(
                "signing.identities: duplicate identity '{name}'"
            )));
        }
        match id.source_count() {
            1 => {}
            0 => {
                return Err(BotError::config(format!(
                    "signing.identities[{name}]: exactly one of alias / keypair_env / \
                     keypair_path must be set"
                )))
            }
            _ => {
                return Err(BotError::config(format!(
                    "signing.identities[{name}]: alias / keypair_env / keypair_path are \
                     mutually exclusive (exactly one must be set)"
                )))
            }
        }
        if let Some(alias) = &id.alias {
            let alias = alias.trim();
            if !seen.contains(&alias) {
                return Err(BotError::config(format!(
                    "signing.identities[{name}]: alias '{alias}' must reference \
                     '{PRIMARY_SIGNER_IDENTITY}' or an identity defined earlier in the list"
                )));
            }
        }
        if let Some(env) = &id.keypair_env {
            if env.trim().is_empty() {
                return Err(BotError::config(format!(
                    "signing.identities[{name}]: keypair_env must not be empty"
                )));
            }
        }
        if let Some(path) = &id.keypair_path {
            if path.trim().is_empty() {
                return Err(BotError::config(format!(
                    "signing.identities[{name}]: keypair_path must not be empty"
                )));
            }
        }
        seen.push(name);
    }

    if c.execution.mode.is_live() && !c.execution.allow_live_trading {
        w.push(
            "EXECUTION_MODE=live but ALLOW_LIVE_TRADING is not true — falling back to simulate"
                .into(),
        );
    }
    // --- execution reliability: fee policy + retry policy ---
    if !matches!(
        c.execution.fee_mode.trim().to_ascii_lowercase().as_str(),
        "fixed" | "adaptive"
    ) {
        return Err(BotError::config(format!(
            "execution.fee_mode = {:?} — must be \"fixed\" or \"adaptive\"",
            c.execution.fee_mode
        )));
    }
    if c.execution.fee_min_micro_lamports > c.execution.fee_max_micro_lamports {
        return Err(BotError::config(
            "execution.fee_min_micro_lamports must be <= execution.fee_max_micro_lamports",
        ));
    }
    if c.execution.fee_max_micro_lamports > c.execution.fee_emergency_max_micro_lamports {
        return Err(BotError::config(
            "execution.fee_max_micro_lamports must be <= execution.fee_emergency_max_micro_lamports",
        ));
    }
    if c.execution.priority_fee_micro_lamports > c.execution.fee_emergency_max_micro_lamports {
        return Err(BotError::config(
            "execution.priority_fee_micro_lamports exceeds execution.fee_emergency_max_micro_lamports",
        ));
    }
    if c.execution.priority_fee_micro_lamports > c.execution.fee_max_micro_lamports {
        w.push(format!(
            "execution.priority_fee_micro_lamports ({}) is above fee_max_micro_lamports ({}) — \
             the executor clamps every fee to the maximum",
            c.execution.priority_fee_micro_lamports, c.execution.fee_max_micro_lamports
        ));
    }
    if c.execution.fee_percentile == 0 || c.execution.fee_percentile > 100 {
        return Err(BotError::config(
            "execution.fee_percentile must be in [1, 100]",
        ));
    }
    if c.execution.fee_escalation_pct > 1_000 {
        return Err(BotError::config(
            "execution.fee_escalation_pct must be <= 1000",
        ));
    }
    if c.execution.max_blockhash_age_ms == 0 || c.execution.max_blockhash_age_ms > 90_000 {
        return Err(BotError::config(
            "execution.max_blockhash_age_ms must be in (0, 90000] (a blockhash lives ~60-90 s)",
        ));
    }
    if c.network.retry_base_backoff_ms == 0 {
        return Err(BotError::config(
            "network.retry_base_backoff_ms must be > 0",
        ));
    }
    if c.network.retry_max_backoff_ms < c.network.retry_base_backoff_ms {
        return Err(BotError::config(
            "network.retry_max_backoff_ms must be >= network.retry_base_backoff_ms",
        ));
    }
    if c.network.provider_failure_threshold == 0 {
        return Err(BotError::config(
            "network.provider_failure_threshold must be >= 1",
        ));
    }
    if c.network.rpc_endpoints().is_empty() {
        return Err(BotError::config("network.rpc_url must not be empty"));
    }
    if c.network.ws_stale_after_ms != 0 && c.network.ws_stale_after_ms < 5_000 {
        w.push(format!(
            "network.ws_stale_after_ms = {} is very aggressive — the client pings every 20 s, \
             values under 5000 will reconnect constantly",
            c.network.ws_stale_after_ms
        ));
    }
    // TOML and environment overrides can contain NaN/infinity. Reject them
    // before comparisons, which do not enforce bounds on NaN.
    for (name, value) in [
        ("max_position_fraction", c.risk.max_position_fraction),
        ("max_position_quote", c.risk.max_position_quote),
        ("daily_loss_limit_quote", c.risk.daily_loss_limit_quote),
        ("default_stop_loss_pct", c.risk.default_stop_loss_pct),
        ("default_take_profit_pct", c.risk.default_take_profit_pct),
        ("min_sol_reserve", c.risk.min_sol_reserve),
        ("min_creator_buy_sol", c.risk.min_creator_buy_sol),
        (
            "max_launch_market_cap_sol",
            c.risk.max_launch_market_cap_sol,
        ),
        ("poly_min_liquidity_usd", c.risk.poly_min_liquidity_usd),
        ("poly_min_edge", c.risk.poly_min_edge),
        ("poly_price_floor", c.risk.poly_price_floor),
        ("poly_price_ceiling", c.risk.poly_price_ceiling),
    ] {
        if !value.is_finite() {
            return Err(BotError::config(format!("risk.{name} must be finite")));
        }
    }
    if c.risk
        .trailing_stop_pct
        .is_some_and(|value| !value.is_finite())
    {
        return Err(BotError::config("risk.trailing_stop_pct must be finite"));
    }
    if c.risk.max_position_fraction <= 0.0 || c.risk.max_position_fraction > 1.0 {
        return Err(BotError::config(
            "risk.max_position_fraction must be in (0, 1]",
        ));
    }
    if c.risk.default_stop_loss_pct < 0.0 || c.risk.default_stop_loss_pct > 1.0 {
        return Err(BotError::config(
            "risk.default_stop_loss_pct must be in [0, 1]",
        ));
    }
    if !c.sniper.slippage_pct.is_finite()
        || c.sniper.slippage_pct < 0.0
        || c.sniper.slippage_pct > 100.0
    {
        return Err(BotError::config("sniper.slippage_pct must be in [0, 100]"));
    }
    if !c.sniper.buy_sol.is_finite() || c.sniper.buy_sol <= 0.0 {
        return Err(BotError::config("sniper.buy_sol must be > 0"));
    }
    if c.risk.max_slippage_bps > 10_000 {
        return Err(BotError::config("risk.max_slippage_bps must be <= 10000"));
    }
    validate_sniper_engine(c, w)?;
    validate_copy_engine(c, w)?;
    validate_polymarket_engine(c, w)?;
    validate_global_risk(c, w)?;
    validate_ha(c, w)?;
    validate_part_a(c, w)?;
    if c.polymarket.signature_type > 3 {
        return Err(BotError::config(
            "polymarket.signature_type must be 0, 1, 2 or 3",
        ));
    }
    if c.polymarket.signature_type != 0 && c.polymarket.funder_address.is_none() {
        w.push(
            "polymarket.signature_type != 0 but funder_address is empty — orders will be rejected"
                .into(),
        );
    }
    if c.polymarket.exchange_domain_version != "2" {
        w.push(format!(
            "polymarket.exchange_domain_version = \"{}\" — Polymarket CLOB V2 requires \"2\"",
            c.polymarket.exchange_domain_version
        ));
    }
    if c.polymarket.enabled && c.secrets.polygon_private_key.is_none() {
        w.push("polymarket enabled but POLYGON_PRIVATE_KEY is not set".into());
    }
    if (c.sniper.enabled || c.copy.enabled) && c.secrets.solana_keypair.is_none() {
        w.push(
            "sniper/copy enabled but SOLANA_KEYPAIR is not set — running in paper mode only".into(),
        );
    }
    if c.telegram.enabled {
        if c.secrets.telegram_bot_token.is_none() {
            w.push(format!(
                "telegram enabled but {} / TELOXIDE_TOKEN is not set",
                c.telegram.bot_token_env
            ));
        }
        if c.telegram.allowed_chat_ids.is_empty() && c.telegram.allowed_user_ids.is_empty() {
            w.push(
                "telegram has no allowed_chat_ids / allowed_user_ids — control commands will be refused"
                    .into(),
            );
        }
    }
    if c.telegram.trading_enabled {
        if !c.telegram.enabled {
            return Err(BotError::config(
                "telegram.trading_enabled requires telegram.enabled",
            ));
        }
        if c.telegram.trading_max_order_lamports == 0 {
            return Err(BotError::config(
                "telegram.trading_max_order_lamports must be > 0 when telegram.trading_enabled is on (0 is the fail-closed default)",
            ));
        }
        if c.telegram.trading_daily_cap_lamports == 0 {
            return Err(BotError::config(
                "telegram.trading_daily_cap_lamports must be > 0 when telegram.trading_enabled is on (0 is the fail-closed default)",
            ));
        }
        if c.telegram.trading_daily_cap_lamports < c.telegram.trading_max_order_lamports {
            return Err(BotError::config(
                "telegram.trading_daily_cap_lamports must be >= telegram.trading_max_order_lamports",
            ));
        }
        if c.telegram.allowed_chat_ids.is_empty()
            && c.telegram.allowed_user_ids.is_empty()
            && c.telegram.owner_user_ids.is_empty()
        {
            return Err(BotError::config(
                "telegram.trading_enabled requires at least one of allowed_chat_ids / allowed_user_ids / owner_user_ids (the bot role gate runs before the trade console)",
            ));
        }
    }
    if c.copy.enabled && c.copy.wallets.is_empty() {
        w.push("copy trading enabled but no wallets are configured".into());
    }
    for wallet in &c.copy.wallets {
        if wallet.address.trim().is_empty() {
            return Err(BotError::config("copy.wallets contains an empty address"));
        }
        if wallet.fraction_of_their_size <= 0.0 {
            return Err(BotError::config(
                "copy wallet fraction_of_their_size must be > 0",
            ));
        }
    }
    if c.api.bind_port == 0 {
        return Err(BotError::config("api.bind_port must not be 0"));
    }
    if c.observability.log_level.trim().is_empty() {
        return Err(BotError::config(
            "observability.log_level must not be empty",
        ));
    }
    if !matches!(
        c.observability.log_level.to_ascii_lowercase().as_str(),
        "error" | "warn" | "warning" | "info" | "debug" | "trace" | "off"
    ) {
        w.push(format!(
            "observability.log_level = {:?} is not a recognised level \
             (error/warn/info/debug/trace) — EnvFilter may reject it at startup",
            c.observability.log_level
        ));
    }
    match c.observability.log_format.as_str() {
        "text" | "json" => {}
        other => {
            return Err(BotError::config(format!(
                "observability.log_format = {other:?} is invalid — expected \"text\" or \"json\""
            )));
        }
    }
    if c.observability.sample_interval_ms < 100 {
        return Err(BotError::config(
            "observability.sample_interval_ms must be >= 100",
        ));
    }
    match c.storage.dedup_backend.as_str() {
        "memory" | "redis" | "postgres" => {}
        other => {
            return Err(BotError::config(format!(
                "storage.dedup_backend = {other:?} is invalid — expected \"memory\", \"redis\" or \"postgres\""
            )))
        }
    }
    if c.storage.dedup_backend == "postgres" && !c.database.enabled {
        return Err(BotError::config(
            "storage.dedup_backend = \"postgres\" requires [database] enabled = true",
        ));
    }
    if c.storage.dedup_backend == "redis" && !c.redis.enabled {
        return Err(BotError::config(
            "storage.dedup_backend = \"redis\" requires [redis] enabled = true",
        ));
    }
    if c.database.enabled {
        if c.database.url_env.trim().is_empty() {
            return Err(BotError::config("database.url_env must not be empty"));
        }
        if !c.database.rls_enabled {
            return Err(BotError::config(
                "database.enabled requires database.rls_enabled=true",
            ));
        }
        if c.database.system_url_env.trim().is_empty()
            || c.database.migration_url_env.trim().is_empty()
            || c.database.app_login_role.trim().is_empty()
            || c.database.system_login_role.trim().is_empty()
            || c.database.app_login_role == c.database.system_login_role
        {
            return Err(BotError::config(
                "RLS requires distinct app/system login roles and system/migration URL env names",
            ));
        }
        if c.database.max_connections == 0 {
            return Err(BotError::config("database.max_connections must be >= 1"));
        }
        if c.database.min_connections > c.database.max_connections {
            return Err(BotError::config(
                "database.min_connections must be <= max_connections",
            ));
        }
        if c.database.acquire_timeout_ms == 0 || c.database.query_timeout_ms == 0 {
            return Err(BotError::config(
                "database timeouts must be > 0 (fail fast, never hang)",
            ));
        }
    }
    if c.redis.enabled && c.redis.url_env.trim().is_empty() {
        return Err(BotError::config("redis.url_env must not be empty"));
    }
    for key in &c.auth.keys {
        match key.role.as_str() {
            "owner" | "operator" | "readonly" => {}
            other => {
                return Err(BotError::config(format!(
                    "auth.keys: role {other:?} is invalid — expected \"owner\", \"operator\" or \"readonly\""
                )))
            }
        }
        if key.key_env.trim().is_empty() {
            return Err(BotError::config(format!(
                "auth.keys[{}]: key_env must not be empty",
                key.label
            )));
        }
    }
    Ok(())
}

/// Produce a commented `config.toml` template with all current values.
pub fn default_config_toml() -> String {
    let cfg = Config::default();
    let body = toml::to_string_pretty(&cfg).unwrap_or_else(|_| "# serialisation failed".into());
    format!(
        r#"# ---------------------------------------------------------------------------
# Sniper Suite configuration.
#
# Everything here can be overridden by environment variables (see README).
# SECRETS MUST NEVER GO IN THIS FILE — they are read from the environment only.
#
# SAFETY: execution.mode defaults to "paper". To trade for real you must set
#   execution.mode = "live"  AND  execution.allow_live_trading = true
# ---------------------------------------------------------------------------

{body}"#
    )
}

/// Default leader-trade poll interval for the copy-follow feed (seconds).
fn default_copy_poll_secs() -> u64 {
    15
}

/// Default multiplier applied to a leader's stake when mirroring.
fn default_copy_size_multiplier() -> f64 {
    1.0
}

/// Default floor for one mirrored copy trade (USDC).
fn default_copy_min_stake_usd() -> f64 {
    1.0
}

/// Default ceiling for one mirrored copy trade (USDC).
fn default_copy_max_stake_usd() -> f64 {
    25.0
}

/// Default chase cap for mirrored copy entries (probability units).
fn default_copy_max_price() -> f64 {
    0.95
}

/// Default slippage tolerance over the leader's fill for copy entries (bps).
fn default_copy_slippage_bps() -> u32 {
    300
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_proxy_config_defaults_env_and_validation() {
        assert!(ApiConfig::default().trusted_proxies.is_empty());
        let mut cfg: Config =
            toml::from_str("[api]\ntrusted_proxies = [\"10.0.0.0/8\", \"2001:db8::/32\"]").unwrap();
        validate(&cfg, &mut Vec::new()).unwrap();
        cfg.api.trusted_proxies = trusted_proxies_from_env(" 192.0.2.0/24, ::1/128 ");
        validate(&cfg, &mut Vec::new()).unwrap();
        assert_eq!(cfg.api.trusted_proxies, vec!["192.0.2.0/24", "::1/128"]);
        assert!(trusted_proxies_from_env(" ").is_empty());
        for bad in ["10.0.0.1", "0.0.0.0/33", "::/129", "bad/8", "10.0.0.0/8,"] {
            cfg.api.trusted_proxies = trusted_proxies_from_env(bad);
            assert!(validate(&cfg, &mut Vec::new()).is_err(), "{bad}");
        }
    }

    #[test]
    fn recovery_and_ctf_defaults_are_safe() {
        // Intent journal defaults ON (safety over sub-ms latency) and the
        // Polymarket CTF reader defaults to the public Polygon RPC; an
        // operator can disable either explicitly.
        let r = RecoveryConfig::default();
        assert!(r.intent_journal);
        assert!(r.block_modules_on_unresolved);
        assert_eq!(
            PolymarketConfig::default().ctf_rpc_url,
            "https://polygon-rpc.com"
        );
    }

    #[test]
    fn default_config_round_trips_and_carries_dedup_cap() {
        let text = default_config_toml();
        let cfg: Config = toml::from_str(&text).expect("generated default config must re-parse");
        assert_eq!(cfg.storage.max_dedup_entries, 100_000);
        assert_eq!(cfg.storage.max_trades_in_memory, 1_000);
        assert_eq!(cfg.observability.log_level, "info");
        assert_eq!(cfg.observability.log_format, "text");
        assert!(cfg.observability.metrics_enabled);
        assert_eq!(cfg.observability.sample_interval_ms, 5_000);
    }

    #[test]
    fn execution_reliability_defaults_are_coherent_and_validated() {
        let cfg = Config::default();
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("defaults must validate");
        assert!(!cfg.execution.fee_adaptive());
        assert!(cfg.execution.fee_min_micro_lamports <= cfg.execution.priority_fee_micro_lamports);
        assert!(cfg.execution.priority_fee_micro_lamports <= cfg.execution.fee_max_micro_lamports);
        assert!(
            cfg.execution.fee_max_micro_lamports <= cfg.execution.fee_emergency_max_micro_lamports
        );
        assert_eq!(
            cfg.network.rpc_endpoints().len(),
            3,
            "primary + 2 fallbacks"
        );
        assert!(cfg.network.retry_jitter);

        let mut bad = Config::default();
        bad.execution.fee_mode = "yolo".into();
        assert!(validate(&bad, &mut Vec::new()).is_err(), "unknown fee mode");

        let mut bad = Config::default();
        bad.execution.fee_max_micro_lamports = bad.execution.fee_emergency_max_micro_lamports + 1;
        assert!(
            validate(&bad, &mut Vec::new()).is_err(),
            "max above emergency"
        );

        let mut bad = Config::default();
        bad.execution.priority_fee_micro_lamports =
            bad.execution.fee_emergency_max_micro_lamports + 1;
        assert!(
            validate(&bad, &mut Vec::new()).is_err(),
            "base fee above emergency"
        );

        let mut bad = Config::default();
        bad.execution.fee_percentile = 0;
        assert!(validate(&bad, &mut Vec::new()).is_err(), "percentile 0");

        let mut bad = Config::default();
        bad.network.retry_max_backoff_ms = 1;
        assert!(
            validate(&bad, &mut Vec::new()).is_err(),
            "max backoff below base"
        );

        let mut bad = Config::default();
        bad.execution.max_blockhash_age_ms = 0;
        assert!(validate(&bad, &mut Vec::new()).is_err(), "blockhash age 0");

        // Duplicate / blank endpoints collapse; order is preserved.
        let net = NetworkConfig {
            rpc_url: "https://a".into(),
            rpc_url_fallbacks: vec!["".into(), "https://a".into(), " https://b ".into()],
            ..Default::default()
        };
        assert_eq!(net.rpc_endpoints(), vec!["https://a", "https://b"]);
    }

    #[test]
    fn legacy_config_without_reliability_keys_still_parses() {
        // Existing config files predate the fee/retry keys: serde(default)
        // must fill them in and validation must pass unchanged.
        let text = r#"
[network]
rpc_url = "https://api.mainnet-beta.solana.com"
[execution]
mode = "paper"
priority_fee_micro_lamports = 250000
"#;
        let cfg: Config = toml::from_str(text).expect("legacy config parses");
        assert_eq!(cfg.execution.fee_mode, "fixed");
        assert_eq!(cfg.network.provider_failure_threshold, 3);
        validate(&cfg, &mut Vec::new()).expect("legacy config validates");
    }

    #[test]
    fn observability_config_rejects_invalid_values() {
        let mut cfg = Config::default();
        cfg.observability.log_format = "yaml".into();
        let mut w = Vec::new();
        assert!(validate(&cfg, &mut w).is_err(), "bad log_format must fail");

        let mut cfg = Config::default();
        cfg.observability.sample_interval_ms = 10;
        let mut w = Vec::new();
        assert!(
            validate(&cfg, &mut w).is_err(),
            "interval below 100ms must fail"
        );

        let mut cfg = Config::default();
        cfg.observability.log_level = "".into();
        let mut w = Vec::new();
        assert!(validate(&cfg, &mut w).is_err(), "empty level must fail");
    }

    #[test]
    fn observability_config_warns_on_unknown_level_but_accepts_it() {
        let mut cfg = Config::default();
        cfg.observability.log_level = "chatty".into();
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("unknown level is a warning, not an error");
        assert!(
            w.iter().any(|m| m.contains("log_level")),
            "expected a warning about the unrecognised level, got {w:?}"
        );
    }

    #[test]
    fn bundled_example_config_parses() {
        // config.toml.example lives at the workspace root; this crate is at
        // <root>/crates/core, so walk up two levels. Guards against drift
        // between the schema and the documented example (deny_unknown_fields).
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.toml.example");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let cfg: Config = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("config.toml.example failed to parse: {e}"));
        assert!(cfg.storage.max_dedup_entries > 0);
        // API must default to loopback so an unkeyed control plane is not
        // reachable off-box (fail-closed hardening).
        assert_eq!(cfg.api.bind_host, "127.0.0.1");
        // Every TASK 4 key is documented in the example (serde defaults would
        // otherwise hide a missing line).
        for key in [
            "poly_max_position_quote",
            "poly_max_total_exposure_quote",
            "poly_max_market_exposure_quote",
            "poly_max_concurrent_positions",
            "poly_max_open_orders",
            "poly_daily_loss_limit_quote",
            "poly_emergency_disable",
            "max_spread",
            "min_liquidity_usd",
            "quote_max_age_secs",
            "min_time_to_resolution_secs",
            "min_order_size",
            "order_poll_interval_secs",
            "order_ttl_secs",
            "reprice_threshold",
            "use_user_websocket",
            "cancel_on_shutdown",
            "reconcile_interval_secs",
            "reconcile_cancel_orphans",
            // Copy-follow (`[polymarket]`): documented so an operator cannot
            // enable the engine without seeing every bound it applies.
            "copy_followed_wallets",
            "copy_poll_interval_secs",
            "copy_size_multiplier",
            "copy_min_stake_usd",
            "copy_max_stake_usd",
            "copy_max_price",
            "copy_slippage_tolerance_bps",
            // TASK 5 `[global_risk]` keys.
            "reference_asset",
            "capital_base_ref",
            "max_portfolio_exposure_ref",
            "max_wallet_exposure_ref",
            "max_venue_exposure_ref",
            "max_strategy_exposure_ref",
            "max_asset_exposure_ref",
            "max_order_notional_ref",
            "max_daily_loss_ref",
            "max_drawdown_ref",
            "max_drawdown_pct",
            "killed_venues",
            "killed_strategies",
            "accounting_reconcile_interval_secs",
            "entry_reservation_ttl_secs",
            // TASK 6 `[ha]` keys.
            "mode",
            "heartbeat_secs",
            "heartbeat_timeout_secs",
            "role_lease_secs",
            "required_roles",
        ] {
            assert!(
                text.lines()
                    .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                "config.toml.example is missing `{key}`"
            );
        }
        // TASK 6: the example's `[ha]` section is the compiled default —
        // single-worker mode, no required roles, so an unconfigured suite
        // behaves exactly as before TASK 6.
        let h = HaConfig::default();
        assert_eq!(cfg.ha.mode, h.mode);
        assert_eq!(cfg.ha.ha_mode(), crate::ha::HaMode::Single);
        assert_eq!(cfg.ha.heartbeat_secs, h.heartbeat_secs);
        assert_eq!(cfg.ha.heartbeat_timeout_secs, h.heartbeat_timeout_secs);
        assert_eq!(cfg.ha.role_lease_secs, h.role_lease_secs);
        assert!(cfg.ha.required_roles.is_empty());
        // TASK 5: the example's global section is the compiled default —
        // every limit off, USDC pinned at 1.0, no kill lists — so an
        // unconfigured suite behaves exactly as before TASK 5.
        let g = GlobalRiskConfig::default();
        assert_eq!(cfg.global_risk.reference_asset, g.reference_asset);
        assert_eq!(cfg.global_risk.reference_rates, g.reference_rates);
        assert_eq!(cfg.global_risk.max_open_positions, 0);
        assert!(!cfg.global_risk.needs_reference_rates());
        assert!(cfg.global_risk.killed_venues.is_empty());
        assert!(cfg.global_risk.killed_strategies.is_empty());
        // The example's values equal the compiled defaults for the lifecycle
        // knobs, so a fresh deployment behaves exactly as documented.
        let d = PolymarketConfig::default();
        assert_eq!(cfg.polymarket.min_order_size, d.min_order_size);
        assert_eq!(
            cfg.polymarket.order_poll_interval_secs,
            d.order_poll_interval_secs
        );
        assert_eq!(
            cfg.polymarket.reconcile_interval_secs,
            d.reconcile_interval_secs
        );
        assert_eq!(
            cfg.polymarket.reconcile_cancel_orphans,
            d.reconcile_cancel_orphans
        );
        assert_eq!(cfg.polymarket.use_user_websocket, d.use_user_websocket);
        assert_eq!(cfg.polymarket.cancel_on_shutdown, d.cancel_on_shutdown);
        assert_eq!(cfg.risk.poly_max_open_orders, 0);
        assert!(!cfg.risk.poly_emergency_disable);
    }

    // ------------------------------------------------------------------
    // Signing / key-custody configuration boundary
    // ------------------------------------------------------------------

    fn validate_err(cfg: &Config) -> String {
        let mut w = Vec::new();
        validate(cfg, &mut w)
            .expect_err("config must fail validation")
            .to_string()
    }

    // ------------------------------------------------------------------
    // TASK 5 `[global_risk]`
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // TASK 6 `[ha]`
    // ------------------------------------------------------------------

    #[test]
    fn ha_defaults_are_single_worker_and_validate() {
        let cfg = Config::default();
        assert_eq!(cfg.ha.ha_mode(), crate::ha::HaMode::Single);
        assert_eq!(cfg.ha.heartbeat().as_secs(), 10);
        assert_eq!(cfg.ha.heartbeat_timeout().as_secs(), 45);
        assert_eq!(cfg.ha.role_lease().as_secs(), 45);
        assert!(cfg.ha.required_role_list().is_empty());
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("defaults validate");
        assert!(w.iter().all(|x| !x.contains("ha.")), "{w:?}");
    }

    #[test]
    fn ha_rejects_unknown_modes_roles_and_clustered_without_a_database() {
        let mut cfg = Config::default();
        cfg.ha.mode = "clustered".into();
        assert!(validate_err(&cfg).contains("ha.mode"));

        let mut cfg = Config::default();
        cfg.ha.required_roles = vec!["nonsense".into()];
        assert!(validate_err(&cfg).contains("required_roles"));

        let mut cfg = Config::default();
        cfg.ha.heartbeat_secs = 0;
        assert!(validate_err(&cfg).contains("heartbeat_secs"));

        // A clustered mode needs durable shared state.
        let mut cfg = Config::default();
        cfg.ha.mode = "active_active".into();
        cfg.database.enabled = false;
        assert!(validate_err(&cfg).contains("database"));
        cfg.database.enabled = true;
        cfg.database.rls_enabled = true;
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("clustered + database validates");
    }

    #[test]
    fn ha_clamps_and_warns_on_tight_windows() {
        let mut cfg = Config::default();
        cfg.ha.heartbeat_secs = 20;
        cfg.ha.heartbeat_timeout_secs = 25; // < 2 x heartbeat
        cfg.ha.role_lease_secs = 2; // below the floor
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("valid but warned");
        assert!(
            w.iter().any(|x| x.contains("heartbeat_timeout_secs")),
            "{w:?}"
        );
        assert!(w.iter().any(|x| x.contains("role_lease_secs")), "{w:?}");
        // The effective values are the clamped ones.
        assert_eq!(cfg.ha.heartbeat_timeout().as_secs(), 40);
        assert_eq!(cfg.ha.role_lease().as_secs(), 5);
    }

    #[test]
    fn ha_role_names_parse_into_lease_roles() {
        let mut cfg = Config::default();
        cfg.ha.required_roles = vec![
            "reconciliation".into(),
            "accounting_maintenance".into(),
            "feed:polymarket_user".into(),
        ];
        cfg.database.enabled = true;
        cfg.database.rls_enabled = true;
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("known roles validate");
        let roles = cfg.ha.required_role_list();
        assert_eq!(roles.len(), 3);
        assert!(roles.contains(&crate::ha::LeaseRole::Reconciliation));
        assert!(roles.contains(&crate::ha::LeaseRole::Feed("polymarket_user".into())));
    }

    #[test]
    fn global_risk_defaults_are_off_and_validate() {
        let cfg = Config::default();
        let g = &cfg.global_risk;
        assert_eq!(g.reference_asset, "USD");
        assert_eq!(g.reference_rates.get("USDC"), Some(&1.0));
        assert!(!g.needs_reference_rates());
        assert_eq!(g.effective_drawdown_limit(), None);
        assert!(g.killed_venue_list().is_empty());
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("defaults validate");
        assert!(w.iter().all(|x| !x.contains("global_risk")));
    }

    #[test]
    fn global_risk_rejects_bad_limits_rates_and_venues() {
        let mut cfg = Config::default();
        cfg.global_risk.max_portfolio_exposure_ref = -1.0;
        assert!(validate_err(&cfg).contains("max_portfolio_exposure_ref"));
        let mut cfg = Config::default();
        cfg.global_risk.max_drawdown_pct = 1.5;
        assert!(validate_err(&cfg).contains("max_drawdown_pct"));
        let mut cfg = Config::default();
        cfg.global_risk.reference_rates.insert("SOL".into(), 0.0);
        assert!(validate_err(&cfg).contains("reference_rates.SOL"));
        let mut cfg = Config::default();
        cfg.global_risk.killed_venues = vec!["binance".into()];
        assert!(validate_err(&cfg).contains("killed_venues"));
        let mut cfg = Config::default();
        cfg.global_risk.killed_strategies = vec!["  ".into()];
        assert!(validate_err(&cfg).contains("killed_strategies"));
        let mut cfg = Config::default();
        cfg.global_risk.reference_asset = " ".into();
        assert!(validate_err(&cfg).contains("reference_asset"));
    }

    #[test]
    fn global_risk_drawdown_limit_takes_the_tighter_of_abs_and_pct() {
        let mut g = GlobalRiskConfig {
            max_drawdown_ref: 500.0,
            ..Default::default()
        };
        assert_eq!(g.effective_drawdown_limit(), Some(500.0));
        g.capital_base_ref = 10_000.0;
        g.max_drawdown_pct = 0.02; // 200
        assert_eq!(g.effective_drawdown_limit(), Some(200.0));
        g.max_drawdown_ref = 0.0;
        assert_eq!(g.effective_drawdown_limit(), Some(200.0));
        g.capital_base_ref = 0.0;
        assert_eq!(g.effective_drawdown_limit(), None);
        assert!(!g.needs_reference_rates());
        g.max_daily_loss_ref = 1.0;
        assert!(g.needs_reference_rates());
        // Turning a reference-denominated limit on without a SOL rate warns.
        let mut cfg = Config::default();
        cfg.global_risk.max_daily_loss_ref = 1.0;
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("valid");
        assert!(w.iter().any(|x| x.contains("no SOL entry")), "{w:?}");
        cfg.global_risk.killed_venues = vec!["polymarket".into(), "pump.fun".into()];
        assert_eq!(cfg.global_risk.killed_venue_list().len(), 2);
    }

    #[test]
    fn signing_defaults_to_local_with_no_extra_identities() {
        let cfg = Config::default();
        assert_eq!(cfg.signing.provider, SigningProvider::Local);
        assert!(cfg.signing.provider.is_supported());
        assert!(cfg.signing.identities.is_empty());
        let mut w = Vec::new();
        assert!(validate(&cfg, &mut w).is_ok());
    }

    #[test]
    fn signing_toml_parses_all_providers_and_identity_sources() {
        let text = r#"
[signing]
provider = "vault"

[[signing.identities]]
name = "treasury"
keypair_env = "TREASURY_KEYPAIR"

[[signing.identities]]
name = "sniper"
alias = "primary_trading"

[[signing.identities]]
name = "staking_admin"
keypair_path = "/run/secrets/staking_admin.json"

[[signing.identities]]
name = "copy_trading"
alias = "sniper"
"#;
        let cfg: Config = toml::from_str(text).expect("signing section must parse");
        assert_eq!(cfg.signing.provider, SigningProvider::Vault);
        assert!(!cfg.signing.provider.is_supported());
        assert_eq!(cfg.signing.identities.len(), 4);
        // Aliases may point at primary or any EARLIER identity (deterministic
        // registration order), so this config is structurally valid.
        let mut w = Vec::new();
        assert!(validate(&cfg, &mut w).is_ok());
    }

    #[test]
    fn signing_rejects_unknown_provider_at_parse_time() {
        let text = "[signing]\nprovider = \"yubikey\"\n";
        assert!(toml::from_str::<Config>(text).is_err());
    }

    fn cfg_with_identities(identities: Vec<SignerIdentityConfig>) -> Config {
        Config {
            signing: SigningConfig {
                provider: SigningProvider::Local,
                identities,
            },
            ..Config::default()
        }
    }

    #[test]
    fn signing_rejects_duplicate_and_reserved_identities() {
        let cfg = cfg_with_identities(vec![
            SignerIdentityConfig {
                name: "treasury".into(),
                keypair_env: Some("A".into()),
                ..Default::default()
            },
            SignerIdentityConfig {
                name: "treasury".into(),
                keypair_env: Some("B".into()),
                ..Default::default()
            },
        ]);
        assert!(validate_err(&cfg).contains("duplicate identity"));

        let cfg = cfg_with_identities(vec![SignerIdentityConfig {
            name: PRIMARY_SIGNER_IDENTITY.into(),
            alias: Some(PRIMARY_SIGNER_IDENTITY.into()),
            ..Default::default()
        }]);
        assert!(validate_err(&cfg).contains("reserved"));
    }

    #[test]
    fn signing_identity_needs_exactly_one_source() {
        let cfg = cfg_with_identities(vec![SignerIdentityConfig {
            name: "treasury".into(),
            ..Default::default()
        }]);
        assert!(validate_err(&cfg).contains("exactly one"));

        let cfg = cfg_with_identities(vec![SignerIdentityConfig {
            name: "treasury".into(),
            alias: Some(PRIMARY_SIGNER_IDENTITY.into()),
            keypair_env: Some("TREASURY_KEYPAIR".into()),
            ..Default::default()
        }]);
        assert!(validate_err(&cfg).contains("mutually exclusive"));
    }

    #[test]
    fn signing_alias_must_reference_a_known_earlier_identity() {
        let cfg = cfg_with_identities(vec![
            SignerIdentityConfig {
                name: "sniper".into(),
                alias: Some("treasury".into()),
                ..Default::default()
            },
            SignerIdentityConfig {
                name: "treasury".into(),
                keypair_env: Some("T".into()),
                ..Default::default()
            },
        ]);
        // Forward references are rejected: registration order must be
        // deterministic and an alias can only share an already-known signer.
        assert!(validate_err(&cfg).contains("must reference"));
    }

    #[test]
    fn secret_config_debug_never_emits_values() {
        let secrets = SecretConfig {
            solana_keypair: Some("[1,2,3,4,5,6,7,8,9,10,11,12]".into()),
            polygon_private_key: Some("0xdeadbeefdeadbeefdeadbeef".into()),
            telegram_bot_token: Some("123456:ABC-DEF".into()),
            ..SecretConfig::default()
        };
        let dbg = format!("{secrets:?}");
        assert!(!dbg.contains("1,2,3"), "debug leaked keypair bytes: {dbg}");
        assert!(!dbg.contains("deadbeef"), "debug leaked private key: {dbg}");
        assert!(!dbg.contains("ABC-DEF"), "debug leaked bot token: {dbg}");
        assert!(dbg.contains("<set>"));
        assert!(
            dbg.contains("<unset>"),
            "unset fields stay visible as unset"
        );
        // The whole Config (and AppConfig.raw) inherits this protection.
        let cfg = Config {
            secrets,
            ..Config::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("deadbeef"));
    }

    // ------------------------------------------------------------------
    // Sniper engine configuration (slippage engine, gates, exposure)
    // ------------------------------------------------------------------

    #[test]
    fn sniper_engine_defaults_preserve_legacy_behaviour() {
        // Every new knob defaults to "inherit the generic limit" or "off"
        // except the two that are safe for the pump.fun path by construction.
        let c = Config::default();
        assert_eq!(c.sniper.slippage_mode_normalized(), "fixed");
        assert!(c.sniper.slippage_overrides_bps.is_empty());
        assert_eq!(c.sniper.min_liquidity_sol, 0.0);
        assert!(!c.sniper.require_mint_authority_revoked);
        assert!(c.sniper.require_freeze_authority_revoked);
        assert_eq!(c.sniper.stale_position_exit_secs, 0);
        assert!(c.sniper.failed_entry_cleanup);
        assert_eq!(c.sniper.max_entry_fee_lamports, 0);
        assert_eq!(c.risk.sniper_position_cap(), c.risk.max_position_quote);
        assert_eq!(c.risk.sniper_position_limit(), c.risk.max_open_positions);
        assert_eq!(c.risk.sniper_max_total_exposure_quote, 0.0);
        assert!(!c.risk.sniper_emergency_disable);
        let mut w = Vec::new();
        assert!(validate(&c, &mut w).is_ok());
    }

    #[test]
    fn sniper_engine_rejects_unknown_slippage_mode_and_bad_bounds() {
        let mut c = Config::default();
        c.sniper.slippage_mode = "yolo".into();
        assert!(validate_err(&c).contains("slippage_mode"));

        let mut c = Config::default();
        c.sniper.slippage_mode = "Liquidity-Aware".into(); // normalised
        let mut w = Vec::new();
        assert!(validate(&c, &mut w).is_ok());
        assert_eq!(c.sniper.slippage_mode_normalized(), "liquidity_aware");

        let mut c = Config::default();
        c.sniper
            .slippage_overrides_bps
            .insert("So11111111111111111111111111111111111111112".into(), 10_001);
        assert!(validate_err(&c).contains("slippage_overrides_bps"));

        let mut c = Config::default();
        c.sniper.max_price_impact_bps = 20_000;
        assert!(validate_err(&c).contains("max_price_impact_bps"));

        let mut c = Config::default();
        c.sniper.min_pool_supply_fraction = 1.5;
        assert!(validate_err(&c).contains("min_pool_supply_fraction"));

        let mut c = Config::default();
        c.sniper.max_snapshot_age_ms = 0;
        assert!(validate_err(&c).contains("max_snapshot_age_ms"));

        // Fee budget: below one signature's base fee is an error; a budget
        // the configured first attempt cannot meet validates but warns.
        let mut c = Config::default();
        c.sniper.max_entry_fee_lamports = 4_999;
        assert!(validate_err(&c).contains("max_entry_fee_lamports"));

        let mut c = Config::default();
        c.sniper.max_entry_fee_lamports = 5_000;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(w.iter().any(|m| m.contains("FEE_LIMIT")), "{w:?}");

        let mut c = Config::default();
        // default execution: 250 000 µlamports/CU × 400 000 CU = 100 000 + 5 000 base
        c.sniper.max_entry_fee_lamports = 105_000;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(!w.iter().any(|m| m.contains("FEE_LIMIT")), "{w:?}");
        c.sniper.max_entry_fee_lamports = 104_999;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(w.iter().any(|m| m.contains("FEE_LIMIT")), "{w:?}");
        c.execution.use_jito = true;
        c.sniper.max_entry_fee_lamports = 105_000 + c.execution.jito_tip_lamports;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(!w.iter().any(|m| m.contains("FEE_LIMIT")), "{w:?}");

        let mut c = Config::default();
        c.risk.sniper_token_cooldown_secs = -1;
        assert!(validate_err(&c).contains("cooldown"));

        let mut c = Config::default();
        c.risk.sniper_daily_loss_limit_quote = -0.5;
        assert!(validate_err(&c).contains("sniper_daily_loss_limit_quote"));
    }

    #[test]
    fn sniper_engine_overrides_inherit_when_zero_and_warn_when_odd() {
        let mut c = Config::default();
        c.risk.sniper_max_position_quote = 0.2;
        c.risk.sniper_max_concurrent_positions = 3;
        assert_eq!(c.risk.sniper_position_cap(), 0.2);
        assert_eq!(c.risk.sniper_position_limit(), 3);

        // Emergency disable is legal but loud.
        let mut c = Config::default();
        c.risk.sniper_emergency_disable = true;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(w.iter().any(|m| m.contains("sniper_emergency_disable")));

        // An override above the hard max is clamped at runtime — warned here.
        let mut c = Config::default();
        c.risk.max_slippage_bps = 1_000;
        c.sniper
            .slippage_overrides_bps
            .insert("So11111111111111111111111111111111111111112".into(), 5_000);
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        assert!(w.iter().any(|m| m.contains("will be clamped")));
    }

    // ------------------------------------------------------------------
    // Copy-trading engine (TASK 3)
    // ------------------------------------------------------------------

    #[test]
    fn copy_engine_defaults_preserve_legacy_behaviour() {
        let c = Config::default();
        assert_eq!(c.copy.max_event_age_secs, 30);
        assert!(!c.copy.strict_ordering);
        assert_eq!(c.copy.max_sol_per_trade, 0.0);
        assert_eq!(c.copy.max_balance_fraction, 0.0);
        assert_eq!(c.copy.min_mirror_sol, 0.0);
        assert_eq!(c.copy.reconcile_interval_secs, 60);
        assert!(!c.copy.reconcile_auto_exit);
        assert_eq!(c.copy.recovery_lookback_hours, 24);
        let w = CopyWallet::default();
        assert!(!w.paused);
        assert_eq!(w.max_exposure_sol, 0.0);
        assert_eq!(w.max_open_positions, 0);
        assert_eq!(c.risk.copy_position_cap(), c.risk.max_position_quote);
        assert_eq!(c.risk.copy_position_limit(), c.risk.max_open_positions);
        assert_eq!(c.risk.copy_max_pending_executions, 0);
        assert_eq!(c.risk.copy_failed_entry_cooldown_secs, 0);
        assert_eq!(c.risk.copy_daily_loss_limit_quote, 0.0);
        assert_eq!(c.risk.copy_max_leader_exposure_quote, 0.0);
        assert!(!c.risk.copy_emergency_disable);
        let mut warnings = Vec::new();
        assert!(validate(&c, &mut warnings).is_ok());
    }

    #[test]
    fn copy_engine_rejects_bad_bounds_and_warns_loudly() {
        let mut c = Config::default();
        c.copy.max_event_age_secs = -1;
        assert!(validate_err(&c).contains("max_event_age_secs"));

        let mut c = Config::default();
        c.copy.max_balance_fraction = 1.5;
        assert!(validate_err(&c).contains("max_balance_fraction"));

        let mut c = Config::default();
        c.copy.max_sol_per_trade = f64::NAN;
        assert!(validate_err(&c).contains("max_sol_per_trade"));

        let mut c = Config::default();
        c.copy.min_mirror_sol = -0.1;
        assert!(validate_err(&c).contains("min_mirror_sol"));

        let mut c = Config::default();
        c.copy.recovery_lookback_hours = -2;
        assert!(validate_err(&c).contains("recovery_lookback_hours"));

        let mut c = Config::default();
        c.copy.wallets = vec![CopyWallet {
            address: "whale".into(),
            max_exposure_sol: -1.0,
            ..CopyWallet::default()
        }];
        assert!(validate_err(&c).contains("max_exposure_sol"));

        let mut c = Config::default();
        c.copy.wallets = vec![CopyWallet {
            address: "whale".into(),
            max_staleness_secs: -5,
            ..CopyWallet::default()
        }];
        assert!(validate_err(&c).contains("max_staleness_secs"));

        for (label, mutate) in [
            (
                "copy_max_position_quote",
                (|r: &mut RiskConfig| r.copy_max_position_quote = -1.0) as fn(&mut RiskConfig),
            ),
            ("copy_max_total_exposure_quote", |r| {
                r.copy_max_total_exposure_quote = f64::INFINITY
            }),
            ("copy_daily_loss_limit_quote", |r| {
                r.copy_daily_loss_limit_quote = -0.5
            }),
            ("copy_max_leader_exposure_quote", |r| {
                r.copy_max_leader_exposure_quote = -0.5
            }),
            ("copy_failed_entry_cooldown_secs", |r| {
                r.copy_failed_entry_cooldown_secs = -1
            }),
        ] {
            let mut c = Config::default();
            mutate(&mut c.risk);
            assert!(validate_err(&c).contains(label), "{label}");
        }

        // Legal but loud.
        let mut c = Config::default();
        c.copy.enabled = true;
        c.copy.reconcile_auto_exit = true;
        c.copy.reconcile_interval_secs = 0;
        c.copy.wallets = vec![CopyWallet {
            address: "whale".into(),
            paused: true,
            ..CopyWallet::default()
        }];
        c.risk.copy_emergency_disable = true;
        c.risk.copy_max_position_quote = 5.0;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        for needle in [
            "reconcile_auto_exit",
            "reconcile_interval_secs = 0",
            "every configured wallet is paused",
            "copy_emergency_disable",
            "copy_max_position_quote",
        ] {
            assert!(
                w.iter().any(|m| m.contains(needle)),
                "missing warning {needle}: {w:?}"
            );
        }
        assert_eq!(c.risk.copy_position_cap(), 5.0);
    }

    // ------------------------------------------------------------------
    // Polymarket engine (TASK 4)
    // ------------------------------------------------------------------

    #[test]
    fn polymarket_engine_defaults_preserve_legacy_behaviour() {
        let c = Config::default();
        let p = &c.polymarket;
        assert_eq!(p.max_spread, 0.10);
        assert_eq!(p.min_liquidity_usd, 0.0);
        assert_eq!(p.quote_max_age_secs, 120);
        assert_eq!(p.min_time_to_resolution_secs, 3600);
        assert_eq!(p.min_order_size, 5.0);
        assert_eq!(p.order_poll_interval_secs, 15);
        assert_eq!(p.order_ttl_secs, 0);
        assert_eq!(p.reprice_threshold, 0.0);
        assert_eq!(p.reconcile_interval_secs, 60);
        assert!(!p.reconcile_cancel_orphans);
        assert!(p.use_user_websocket);
        assert!(p.cancel_on_shutdown);
        assert_eq!(c.risk.poly_position_cap(), c.risk.max_position_quote);
        assert_eq!(c.risk.poly_position_limit(), c.risk.max_open_positions);
        assert_eq!(c.risk.poly_max_open_orders, 0);
        assert_eq!(c.risk.poly_max_market_exposure_quote, 0.0);
        assert_eq!(c.risk.poly_daily_loss_limit_quote, 0.0);
        assert!(!c.risk.poly_emergency_disable);
        let mut warnings = Vec::new();
        assert!(validate(&c, &mut warnings).is_ok());
    }

    #[test]
    fn polymarket_engine_rejects_bad_bounds_and_warns_loudly() {
        for (label, mutate) in [
            (
                "stake_usd",
                (|p: &mut PolymarketConfig| p.stake_usd = 0.0) as fn(&mut PolymarketConfig),
            ),
            ("min_order_size", |p| p.min_order_size = -1.0),
            ("min_edge", |p| p.min_edge = -0.01),
            ("min_liquidity_usd", |p| p.min_liquidity_usd = f64::NAN),
            ("max_spread", |p| p.max_spread = 1.5),
            ("reprice_threshold", |p| p.reprice_threshold = -0.1),
            ("quote_max_age_secs", |p| p.quote_max_age_secs = -1),
            ("min_time_to_resolution_secs", |p| {
                p.min_time_to_resolution_secs = -1
            }),
            ("order_ttl_secs", |p| p.order_ttl_secs = -5),
            ("expiration_secs", |p| p.expiration_secs = -5),
            ("order_poll_interval_secs", |p| {
                p.order_poll_interval_secs = 0
            }),
            ("order_type", |p| p.order_type = "IOC".into()),
            ("GTD requires expiration_secs", |p| {
                p.order_type = "gtd".into();
                p.expiration_secs = 0;
            }),
            ("max_open_markets", |p| p.max_open_markets = 0),
        ] {
            let mut c = Config::default();
            mutate(&mut c.polymarket);
            assert!(validate_err(&c).contains(label), "{label}");
        }
        for (label, mutate) in [
            (
                "poly_max_position_quote",
                (|r: &mut RiskConfig| r.poly_max_position_quote = -1.0) as fn(&mut RiskConfig),
            ),
            ("poly_max_total_exposure_quote", |r| {
                r.poly_max_total_exposure_quote = f64::INFINITY
            }),
            ("poly_max_market_exposure_quote", |r| {
                r.poly_max_market_exposure_quote = -0.5
            }),
            ("poly_daily_loss_limit_quote", |r| {
                r.poly_daily_loss_limit_quote = f64::NAN
            }),
        ] {
            let mut c = Config::default();
            mutate(&mut c.risk);
            assert!(validate_err(&c).contains(label), "{label}");
        }

        // Legal but loud.
        let mut c = Config::default();
        c.polymarket.enabled = true;
        c.polymarket.reconcile_interval_secs = 0;
        c.polymarket.reconcile_cancel_orphans = true;
        c.polymarket.cancel_on_shutdown = false;
        c.polymarket.heartbeat = false;
        c.risk.poly_emergency_disable = true;
        c.risk.poly_max_position_quote = 50.0;
        let mut w = Vec::new();
        validate(&c, &mut w).unwrap();
        for needle in [
            "reconcile_interval_secs = 0",
            "reconcile_cancel_orphans",
            "cancel_on_shutdown",
            "poly_emergency_disable",
            "poly_max_position_quote",
        ] {
            assert!(
                w.iter().any(|m| m.contains(needle)),
                "missing warning {needle}: {w:?}"
            );
        }
        assert_eq!(c.risk.poly_position_cap(), 50.0);
        c.risk.poly_max_concurrent_positions = 2;
        assert_eq!(c.risk.poly_position_limit(), 2);
    }

    #[test]
    fn polymarket_toml_accepts_the_new_keys() {
        let text = r#"
[polymarket]
enabled = false
max_spread = 0.05
min_liquidity_usd = 250.0
quote_max_age_secs = 30
min_time_to_resolution_secs = 7200
min_order_size = 5.0
order_poll_interval_secs = 10
order_ttl_secs = 900
reprice_threshold = 0.02
reconcile_interval_secs = 45
reconcile_cancel_orphans = true
use_user_websocket = false
cancel_on_shutdown = true

[risk]
poly_max_position_quote = 25.0
poly_max_total_exposure_quote = 100.0
poly_max_market_exposure_quote = 40.0
poly_max_concurrent_positions = 3
poly_max_open_orders = 4
poly_daily_loss_limit_quote = 20.0
poly_emergency_disable = false
"#;
        let c: Config = toml::from_str(text).expect("parses");
        assert_eq!(c.polymarket.max_spread, 0.05);
        assert_eq!(c.polymarket.min_liquidity_usd, 250.0);
        assert_eq!(c.polymarket.quote_max_age_secs, 30);
        assert_eq!(c.polymarket.min_time_to_resolution_secs, 7200);
        assert_eq!(c.polymarket.order_poll_interval_secs, 10);
        assert_eq!(c.polymarket.order_ttl_secs, 900);
        assert_eq!(c.polymarket.reprice_threshold, 0.02);
        assert_eq!(c.polymarket.reconcile_interval_secs, 45);
        assert!(c.polymarket.reconcile_cancel_orphans);
        assert!(!c.polymarket.use_user_websocket);
        assert_eq!(c.risk.poly_max_position_quote, 25.0);
        assert_eq!(c.risk.poly_max_total_exposure_quote, 100.0);
        assert_eq!(c.risk.poly_max_market_exposure_quote, 40.0);
        assert_eq!(c.risk.poly_max_concurrent_positions, 3);
        assert_eq!(c.risk.poly_max_open_orders, 4);
        assert_eq!(c.risk.poly_daily_loss_limit_quote, 20.0);
        let mut w = Vec::new();
        validate(&c, &mut w).expect("valid");
    }

    #[test]
    fn copy_wallet_toml_accepts_the_new_keys() {
        let text = r#"
[copy]
enabled = true
strict_ordering = true
max_sol_per_trade = 0.1
reconcile_auto_exit = false

[[copy.wallets]]
address = "WhalePubkey"
paused = true
max_exposure_sol = 0.5
max_open_positions = 2
"#;
        let cfg: Config = toml::from_str(text).expect("copy section parses");
        assert!(cfg.copy.strict_ordering);
        assert_eq!(cfg.copy.max_sol_per_trade, 0.1);
        assert!(cfg.copy.wallets[0].paused);
        assert_eq!(cfg.copy.wallets[0].max_exposure_sol, 0.5);
        assert_eq!(cfg.copy.wallets[0].max_open_positions, 2);
        assert_eq!(
            cfg.copy.wallets[0].max_staleness_secs, 20,
            "unset keys keep their defaults"
        );
    }

    #[test]
    fn sniper_engine_config_round_trips_through_toml() {
        let mut c = Config::default();
        c.sniper.slippage_mode = "price_impact".into();
        c.sniper
            .slippage_overrides_bps
            .insert("So11111111111111111111111111111111111111112".into(), 800);
        c.sniper.pumpswap_slippage_pct = Some(20.0);
        c.risk.sniper_max_pending_executions = 4;
        let text = toml::to_string(&c).expect("serialises");
        let back: Config =
            toml::from_str(&text).expect("deny_unknown_fields accepts its own output");
        assert_eq!(back.sniper.slippage_mode, "price_impact");
        assert_eq!(
            back.sniper
                .slippage_overrides_bps
                .get("So11111111111111111111111111111111111111112"),
            Some(&800)
        );
        assert_eq!(back.sniper.pumpswap_slippage_pct, Some(20.0));
        assert_eq!(back.risk.sniper_max_pending_executions, 4);
        // A config written BEFORE these fields existed still parses.
        let legacy = r#"
[sniper]
enabled = false
buy_sol = 0.02
[risk]
max_open_positions = 4
"#;
        let old: Config = toml::from_str(legacy).expect("legacy config parses");
        assert_eq!(old.sniper.buy_sol, 0.02);
        assert_eq!(old.sniper.slippage_mode, "fixed");
        assert_eq!(old.risk.sniper_position_limit(), 4);
    }

    #[test]
    fn non_finite_generic_risk_settings_are_rejected() {
        // TOML explicitly supports nan/inf. Merely comparing numeric bounds
        // does not reject NaN, because both comparisons evaluate to false.
        for field in [
            "max_position_fraction",
            "max_position_quote",
            "daily_loss_limit_quote",
            "default_stop_loss_pct",
            "default_take_profit_pct",
            "min_sol_reserve",
            "min_creator_buy_sol",
            "max_launch_market_cap_sol",
            "poly_min_liquidity_usd",
            "poly_min_edge",
            "poly_price_floor",
            "poly_price_ceiling",
        ] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config = toml::from_str(&format!("[risk]\n{field} = {value}\n")).unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "risk.{field}={value} was accepted"
                );
            }
        }
    }

    #[test]
    fn non_finite_sniper_order_settings_are_rejected() {
        for field in ["buy_sol", "slippage_pct"] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config = toml::from_str(&format!("[sniper]\n{field} = {value}\n")).unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "sniper.{field}={value} was accepted"
                );
            }
        }
    }

    #[test]
    fn non_finite_optional_trailing_stop_is_rejected() {
        for value in ["nan", "inf", "-inf"] {
            let c: Config =
                toml::from_str(&format!("[risk]\ntrailing_stop_pct = {value}\n")).unwrap();
            assert!(
                validate(&c, &mut Vec::new()).is_err(),
                "trailing_stop_pct={value} was accepted"
            );
        }
    }

    #[test]
    fn finite_risk_settings_keep_their_existing_boundaries() {
        let c: Config = toml::from_str("[risk]\nmax_position_fraction = 1.0\ndefault_stop_loss_pct = 0.0\ndaily_loss_limit_quote = 0.0\n").unwrap();
        validate(&c, &mut Vec::new()).expect("finite boundary values remain supported");
    }

    #[test]
    fn mask_handles_unicode_without_panicking_and_counts_characters() {
        assert_eq!(mask(Some("কখগঘঙচছজঝ")), "কখগঘ…চছজঝ (9 chars)");
        assert_eq!(mask(Some("ééééééééé")), "éééé…éééé (9 chars)");
    }

    #[test]
    fn mask_does_not_expose_short_unicode_values() {
        for value in ["ééééé", "🔑🔑🔑", "চাবি"] {
            assert_eq!(mask(Some(value)), "****", "value must stay fully masked");
        }
    }

    #[test]
    fn remaining_non_finite_sniper_exit_settings_are_rejected() {
        for field in ["take_profit_pct", "stop_loss_pct", "trailing_stop_pct"] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config = toml::from_str(&format!("[sniper]\n{field} = {value}\n")).unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "sniper.{field}={value}"
                );
            }
        }
    }

    #[test]
    fn remaining_non_finite_advanced_exit_settings_are_rejected() {
        for fragment in [
            "[sniper.advanced_exit]\nladder = [{trigger_multiple = VALUE, sell_fraction = 0.5}]\n",
            "[sniper.advanced_exit]\nladder = [{trigger_multiple = 2.0, sell_fraction = VALUE}]\n",
            "[sniper.advanced_exit.break_even]\nactivation_multiple = VALUE\nbuffer = 0.02\n",
            "[sniper.advanced_exit.break_even]\nactivation_multiple = 1.5\nbuffer = VALUE\n",
        ] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config = toml::from_str(&fragment.replace("VALUE", value)).unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "{fragment} with {value}"
                );
            }
        }
    }

    #[test]
    fn remaining_non_finite_copy_slippage_is_rejected() {
        for value in ["nan", "inf", "-inf"] {
            let c: Config = toml::from_str(&format!("[copy]\nslippage_pct = {value}\n")).unwrap();
            assert!(
                validate(&c, &mut Vec::new()).is_err(),
                "copy.slippage_pct={value}"
            );
        }
    }

    #[test]
    fn remaining_non_finite_copy_wallet_settings_are_rejected() {
        for field in [
            "fixed_sol",
            "fraction_of_their_size",
            "max_sol",
            "min_sol",
            "slippage_pct",
        ] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config = toml::from_str(&format!(
                    "[[copy.wallets]]\naddress = \"whale\"\n{field} = {value}\n"
                ))
                .unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "copy wallet {field}={value}"
                );
            }
        }
    }

    #[test]
    fn remaining_non_finite_polymarket_copy_settings_are_rejected() {
        for field in [
            "copy_size_multiplier",
            "copy_min_stake_usd",
            "copy_max_stake_usd",
            "copy_max_price",
        ] {
            for value in ["nan", "inf", "-inf"] {
                let c: Config =
                    toml::from_str(&format!("[polymarket]\n{field} = {value}\n")).unwrap();
                assert!(
                    validate(&c, &mut Vec::new()).is_err(),
                    "polymarket.{field}={value}"
                );
            }
        }
    }

    #[test]
    fn remaining_ha_validation_handles_large_heartbeat_without_overflow() {
        let mut c = Config::default();
        c.ha.heartbeat_secs = u64::MAX / 2 + 1;
        let mut warnings = Vec::new();
        validate(&c, &mut warnings)
            .expect("the validator must match the saturating timeout getter");
        assert_eq!(c.ha.heartbeat_timeout().as_secs(), u64::MAX);
        assert!(warnings
            .iter()
            .any(|w| w.contains("heartbeat_timeout_secs")));
    }

    #[test]
    fn polymarket_builder_env_overrides_the_configured_builder() {
        const MARKER: &str = "CONFIG_POLY_BUILDER_CHILD";
        if std::env::var_os(MARKER).is_some() {
            let mut config = Config::default();
            config.polymarket.builder_code = Some("config-code".into());
            apply_env_overrides(&mut config, &mut Vec::new());
            assert_eq!(config.polymarket.builder_code.as_deref(), Some("env-code"));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::polymarket_builder_env_overrides_the_configured_builder",
                "--test-threads=1",
            ])
            .env(MARKER, "1")
            .env("POLY_BUILDER_CODE", " env-code ")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn platform_fee_jupiter_account_env_is_separate_from_native_vault() {
        const MARKER: &str = "CONFIG_FEE_ACCOUNT_CHILD";
        if std::env::var_os(MARKER).is_some() {
            let mut config = Config::default();
            apply_env_overrides(&mut config, &mut Vec::new());
            assert_eq!(config.platform_fee.vault, "native-vault");
            assert_eq!(
                config.platform_fee.jupiter_fee_account,
                "jupiter-token-account"
            );
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::platform_fee_jupiter_account_env_is_separate_from_native_vault",
                "--test-threads=1",
            ])
            .env(MARKER, "1")
            .env("PLATFORM_FEE_VAULT", "native-vault")
            .env("PLATFORM_FEE_JUPITER_FEE_ACCOUNT", "jupiter-token-account")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn remaining_env_connection_capacity_is_bounded_without_wrapping() {
        const MARKER: &str = "CONFIG_AUDIT_CONNECTION_CHILD";
        if let Ok(expected) = std::env::var(MARKER) {
            let mut c = Config::default();
            apply_env_overrides(&mut c, &mut Vec::new());
            assert_eq!(c.database.max_connections, expected.parse::<u32>().unwrap());
            return;
        }
        for (value, expected) in [
            (0, 1),
            (1, 1),
            (u32::MAX as u64, u32::MAX),
            (u32::MAX as u64 + 1, u32::MAX),
            (u32::MAX as u64 + 2, u32::MAX),
            (u64::MAX, u32::MAX),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "config::tests::remaining_env_connection_capacity_is_bounded_without_wrapping",
                    "--test-threads=1",
                ])
                .env(MARKER, expected.to_string())
                .env("DATABASE_MAX_CONNECTIONS", value.to_string())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "DATABASE_MAX_CONNECTIONS={value}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }

    #[test]
    fn remaining_env_booleans_reject_malformed_values_without_clearing_safety_flags() {
        const MARKER: &str = "CONFIG_AUDIT_BOOLEAN_CHILD";
        const KEY: &str = "CONFIG_AUDIT_BOOLEAN_VALUE";
        if let Ok(expected) = std::env::var(MARKER) {
            let mut warnings = Vec::new();
            let parsed = env_bool(KEY, &mut warnings);
            match expected.as_str() {
                "true" => assert_eq!(parsed, Some(true)),
                "false" => assert_eq!(parsed, Some(false)),
                "invalid" => {
                    assert_eq!(parsed, None);
                    assert!(warnings.iter().any(|w| w.contains(KEY)));
                    let mut c = Config::default();
                    c.risk.kill_switch = true;
                    c.sniper.strict_gates = true;
                    c.recovery.block_modules_on_unresolved = true;
                    apply_env_overrides(&mut c, &mut warnings);
                    assert!(c.risk.kill_switch);
                    assert!(c.sniper.strict_gates);
                    assert!(c.recovery.block_modules_on_unresolved);
                }
                _ => panic!("unknown private subprocess expectation"),
            }
            return;
        }
        for (value, expected) in [
            ("1", "true"),
            ("TRUE", "true"),
            ("yes", "true"),
            ("On", "true"),
            ("0", "false"),
            ("FALSE", "false"),
            ("no", "false"),
            ("Off", "false"),
            ("typo", "invalid"),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "config::tests::remaining_env_booleans_reject_malformed_values_without_clearing_safety_flags", "--test-threads=1"])
                .env(MARKER, expected).env(KEY, value)
                .env("KILL_SWITCH", "typo").env("SNIPER_STRICT_GATES", "typo")
                .env("RECOVERY_BLOCK_MODULES_ON_UNRESOLVED", "typo")
                .output().unwrap();
            assert!(
                output.status.success(),
                "boolean {value}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }

    #[test]
    fn remaining_finite_legacy_values_are_preserved() {
        let c: Config = toml::from_str(
            r#"
[sniper]
take_profit_pct = 2.0
stop_loss_pct = 0.0
trailing_stop_pct = 0.0
[sniper.advanced_exit]
ladder = [{ trigger_multiple = 3.0, sell_fraction = 0.5 }]
break_even = { activation_multiple = 1.5, buffer = 0.02 }
[copy]
slippage_pct = 20.0
[[copy.wallets]]
address = "whale"
fraction_of_their_size = 2.0
fixed_sol = 0.01
max_sol = 0.25
min_sol = 0.0
slippage_pct = 10.0
[polymarket]
copy_size_multiplier = 2.0
copy_min_stake_usd = 0.0
copy_max_stake_usd = 25.0
copy_max_price = 0.95
"#,
        )
        .unwrap();
        validate(&c, &mut Vec::new()).expect("no new finite-value range policies");
    }

    // ------------------------------------------------------------------
    // Part A — revenue / landing / market data / discovery / intelligence /
    // Telegram UX / crypto billing configuration boundary
    // ------------------------------------------------------------------

    #[test]
    fn part_a_defaults_are_inert_and_validate() {
        let cfg = Config::default();
        assert!(!cfg.platform_revenue.enabled);
        assert!(cfg.platform_revenue.confirmed_only);
        assert!(!cfg.landing.enabled);
        assert!(cfg.landing.providers.is_empty());
        assert!(!cfg.market_data.candles_enabled);
        assert!(!cfg.copy.discovery.enabled);
        assert!(!cfg.copy.wallet_tracker.enabled);
        assert!(!cfg.sniper.migration.enabled);
        assert!(!cfg.sniper.social.enabled);
        assert!(cfg.sniper.risk_intel.providers.is_empty());
        assert!(!cfg.billing.crypto.enabled);
        assert!(!cfg.telegram.panel_enabled);
        // Part A flips the copy feed default to the Geyser push feed.
        assert_eq!(cfg.copy.feed, "transaction_subscribe");
        assert!(cfg.copy.durable_replay);
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("Part A defaults validate");
    }

    #[test]
    fn part_a_example_documents_every_new_section_at_compiled_defaults() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.toml.example");
        let text = std::fs::read_to_string(&path).expect("example readable");
        let cfg: Config = toml::from_str(&text).expect("example parses with deny_unknown_fields");
        let d = Config::default();
        assert_eq!(cfg.platform_revenue.enabled, d.platform_revenue.enabled);
        assert_eq!(
            cfg.platform_revenue.csv_max_rows,
            d.platform_revenue.csv_max_rows
        );
        assert_eq!(cfg.landing.tip.mode, d.landing.tip.mode);
        assert_eq!(
            cfg.landing.first_ack_timeout_ms,
            d.landing.first_ack_timeout_ms
        );
        assert_eq!(cfg.market_data.timeframes, d.market_data.timeframes);
        assert_eq!(cfg.copy.feed, d.copy.feed);
        assert_eq!(cfg.copy.discovery.min_samples, d.copy.discovery.min_samples);
        assert_eq!(
            cfg.copy.discovery.method_version,
            d.copy.discovery.method_version
        );
        assert_eq!(
            cfg.sniper.migration.final_stretch_pct,
            d.sniper.migration.final_stretch_pct
        );
        assert_eq!(cfg.telegram.default_language, d.telegram.default_language);
        assert_eq!(cfg.telegram.callback_ttl_secs, d.telegram.callback_ttl_secs);
        assert_eq!(cfg.billing.crypto.chain, d.billing.crypto.chain);
        // Every new section is actually present in the example text, so a
        // serde default can never hide a missing block.
        for section in [
            "[platform_revenue]",
            "[landing]",
            "[landing.tip]",
            "[landing.shredstream]",
            "[market_data]",
            "[copy.discovery]",
            "[copy.wallet_tracker]",
            "[sniper.migration]",
            "[sniper.social]",
            "[sniper.risk_intel]",
            "[billing.crypto]",
        ] {
            assert!(
                text.lines().any(|l| l.trim() == section),
                "config.toml.example is missing section {section}"
            );
        }
    }

    #[test]
    fn revenue_posting_cannot_be_unconfirmed() {
        let mut cfg = Config::default();
        cfg.platform_revenue.confirmed_only = false;
        assert!(validate_err(&cfg).contains("confirmed_only"));
        let mut cfg = Config::default();
        cfg.platform_revenue.enabled = true;
        cfg.platform_revenue.csv_max_rows = 0;
        assert!(validate_err(&cfg).contains("csv_max_rows"));
    }

    #[test]
    fn landing_refuses_unverified_or_endpointless_routes() {
        let mut cfg = Config::default();
        cfg.landing.enabled = true;
        assert!(validate_err(&cfg).contains("[[landing.providers]]"));

        // Enabled route, no URL: refuse (never guess an endpoint).
        let mut cfg = Config::default();
        cfg.landing.enabled = true;
        cfg.landing.providers = vec![LandingProviderConfig {
            name: "jito".into(),
            enabled: true,
            layout_verified: true,
            ..LandingProviderConfig::default()
        }];
        assert!(validate_err(&cfg).contains("url must be set"));

        // URL present but layout unverified: still refuse.
        let mut cfg = Config::default();
        cfg.landing.enabled = true;
        cfg.landing.providers = vec![LandingProviderConfig {
            name: "jito".into(),
            url: "https://example.invalid".into(),
            enabled: true,
            ..LandingProviderConfig::default()
        }];
        assert!(validate_err(&cfg).contains("layout_verified"));

        // Verified + endpoint: accepted.
        let mut cfg = Config::default();
        cfg.landing.enabled = true;
        cfg.landing.providers = vec![LandingProviderConfig {
            name: "jito".into(),
            url: "https://example.invalid".into(),
            enabled: true,
            layout_verified: true,
            ..LandingProviderConfig::default()
        }];
        validate(&cfg, &mut Vec::new()).expect("a verified route validates");

        // Unknown provider name and duplicate names are config errors.
        let mut cfg = Config::default();
        cfg.landing.providers = vec![LandingProviderConfig {
            name: "somevendor".into(),
            ..LandingProviderConfig::default()
        }];
        assert!(validate_err(&cfg).contains("unknown provider"));
        let mut cfg = Config::default();
        cfg.landing.providers = vec![
            LandingProviderConfig {
                name: "jito".into(),
                ..LandingProviderConfig::default()
            },
            LandingProviderConfig {
                name: "JITO".into(),
                ..LandingProviderConfig::default()
            },
        ];
        assert!(validate_err(&cfg).contains("duplicate"));
    }

    #[test]
    fn landing_tip_bounds_and_shredstream_endpoint_are_enforced() {
        let mut cfg = Config::default();
        cfg.landing.tip.mode = "yolo".into();
        assert!(validate_err(&cfg).contains("landing.tip.mode"));
        let mut cfg = Config::default();
        cfg.landing.tip.floor_lamports = 10;
        cfg.landing.tip.ceiling_lamports = 5;
        assert!(validate_err(&cfg).contains("floor_lamports"));
        let mut cfg = Config::default();
        cfg.landing.tip.percentile = 0;
        assert!(validate_err(&cfg).contains("percentile"));
        let mut cfg = Config::default();
        cfg.landing.shredstream.enabled = true;
        assert!(validate_err(&cfg).contains("shredstream.endpoint"));
    }

    #[test]
    fn market_data_vocabulary_and_persistence_dependency_are_enforced() {
        let mut cfg = Config::default();
        cfg.market_data.timeframes = vec!["2m".into()];
        assert!(validate_err(&cfg).contains("unknown timeframe"));
        let mut cfg = Config::default();
        cfg.market_data.timeframes = vec!["1m".into(), "1m".into()];
        assert!(validate_err(&cfg).contains("duplicate"));
        let mut cfg = Config::default();
        cfg.market_data.persist = true;
        assert!(validate_err(&cfg).contains("candles_enabled"));
        let mut cfg = Config::default();
        cfg.market_data.timeframes.clear();
        assert!(validate_err(&cfg).contains("must not be empty"));
    }

    #[test]
    fn market_data_flush_interval_defaults_and_is_required_when_aggregating() {
        // Batch 12: the persistence pump needs a real drain interval.
        assert_eq!(Config::default().market_data.flush_interval_secs, 5);
        let mut cfg = Config::default();
        cfg.market_data.candles_enabled = true;
        cfg.market_data.flush_interval_secs = 0;
        assert!(validate_err(&cfg).contains("flush_interval_secs"));
        // Off = the interval is irrelevant, so it must not block startup.
        let mut off = Config::default();
        off.market_data.flush_interval_secs = 0;
        let mut w = Vec::new();
        let msg = match validate(&off, &mut w) {
            Ok(()) => String::new(),
            Err(e) => e.to_string(),
        };
        assert!(
            !msg.contains("flush_interval_secs"),
            "the drain interval must not gate startup while aggregation is off: {msg}"
        );
    }

    #[test]
    fn discovery_requires_a_sample_gate_and_known_windows() {
        let mut cfg = Config::default();
        cfg.copy.discovery.min_samples = 0;
        assert!(validate_err(&cfg).contains("min_samples"));
        let mut cfg = Config::default();
        cfg.copy.discovery.windows = vec!["14d".into()];
        assert!(validate_err(&cfg).contains("unknown window"));
        let mut cfg = Config::default();
        cfg.copy.discovery.enabled = true;
        cfg.copy.discovery.refresh_interval_secs = 0;
        assert!(validate_err(&cfg).contains("refresh_interval_secs"));
        let mut cfg = Config::default();
        cfg.copy.discovery.method_version = "  ".into();
        assert!(validate_err(&cfg).contains("method_version"));
    }

    #[test]
    fn social_and_risk_intel_fail_closed_on_unverified_sources() {
        let mut cfg = Config::default();
        cfg.sniper.social.require_all_gates = false;
        assert!(validate_err(&cfg).contains("require_all_gates"));

        let mut cfg = Config::default();
        cfg.sniper.social.enabled = true;
        assert!(validate_err(&cfg).contains("[[sniper.social.sources]]"));

        let mut cfg = Config::default();
        cfg.sniper.social.sources = vec![SocialSourceConfig {
            kind: "rss".into(),
            ..SocialSourceConfig::default()
        }];
        assert!(validate_err(&cfg).contains("unknown kind"));

        let mut cfg = Config::default();
        cfg.sniper.social.sources = vec![SocialSourceConfig {
            kind: "x_feed".into(),
            enabled: true,
            target: "@account".into(),
            ..SocialSourceConfig::default()
        }];
        assert!(validate_err(&cfg).contains("layout_verified"));

        let mut cfg = Config::default();
        cfg.sniper.risk_intel.providers = vec![RiskIntelProviderConfig {
            name: "rugcheck".into(),
            enabled: true,
            ..RiskIntelProviderConfig::default()
        }];
        assert!(validate_err(&cfg).contains("base_url must be set"));

        let mut cfg = Config::default();
        cfg.sniper.risk_intel.providers = vec![RiskIntelProviderConfig {
            name: "notavendor".into(),
            ..RiskIntelProviderConfig::default()
        }];
        assert!(validate_err(&cfg).contains("unknown provider"));

        // fail_closed = false with an enabled provider is a loud warning,
        // not a silent pass.
        let mut cfg = Config::default();
        cfg.sniper.risk_intel.fail_closed = false;
        cfg.sniper.risk_intel.providers = vec![RiskIntelProviderConfig {
            name: "goplus".into(),
            enabled: true,
            base_url: "https://example.invalid".into(),
            layout_verified: true,
            ..RiskIntelProviderConfig::default()
        }];
        let mut w = Vec::new();
        validate(&cfg, &mut w).expect("warns instead of refusing");
        assert!(w.iter().any(|m| m.contains("fail_closed")), "{w:?}");
    }

    #[test]
    fn telegram_language_and_panel_dependency_are_enforced() {
        let mut cfg = Config::default();
        cfg.telegram.default_language = "fr".into();
        assert!(validate_err(&cfg).contains("default_language"));
        let mut cfg = Config::default();
        cfg.telegram.callback_ttl_secs = 0;
        assert!(validate_err(&cfg).contains("callback_ttl_secs"));
        let mut cfg = Config::default();
        cfg.telegram.panel_enabled = true;
        assert!(validate_err(&cfg).contains("telegram.enabled"));
        let mut cfg = Config::default();
        cfg.telegram.default_language = "bn".into();
        validate(&cfg, &mut Vec::new()).expect("bn is a supported locale");
    }

    #[test]
    fn crypto_billing_refuses_an_unpriced_or_addressless_invoice() {
        let mut cfg = Config::default();
        cfg.billing.crypto.enabled = true;
        // pay_to is the first missing requirement.
        assert!(validate_err(&cfg).contains("pay_to"));
        cfg.billing.crypto.pay_to = "SomePubkey".into();
        assert!(validate_err(&cfg).contains("asset_mint"));
        cfg.billing.crypto.asset_mint = "SomeMint".into();
        assert!(validate_err(&cfg).contains("rate_source"));
        cfg.billing.crypto.rate_source = "verified-price-feed".into();
        validate(&cfg, &mut Vec::new()).expect("a fully specified crypto config validates");
        cfg.billing.crypto.required_confirmations = 0;
        assert!(validate_err(&cfg).contains("required_confirmations"));
        let mut cfg = Config::default();
        cfg.billing.crypto.enabled = true;
        cfg.billing.crypto.chain = "ethereum".into();
        assert!(validate_err(&cfg).contains("chain"));
    }

    #[test]
    fn part_a_unknown_keys_are_rejected_by_strict_serde() {
        // A typo must fail loudly instead of being silently ignored.
        let err = toml::from_str::<Config>(
            r#"
[landing]
enable = true
"#,
        )
        .expect_err("deny_unknown_fields must reject 'enable'");
        assert!(err.to_string().contains("enable"), "{err}");
        let err = toml::from_str::<Config>(
            r#"
[market_data]
timeframe = ["1m"]
"#,
        )
        .expect_err("deny_unknown_fields must reject 'timeframe'");
        assert!(err.to_string().contains("timeframe"), "{err}");
    }

    /// The entry-reservation window is a safety bound: 0 releases capacity
    /// instantly (two entries could both pass a cap) and an unbounded value
    /// lets one crashed attempt hold the deployment's capacity hostage.
    #[test]
    fn entry_reservation_ttl_is_bounded_and_defaults_to_the_old_window() {
        assert_eq!(GlobalRiskConfig::default().entry_reservation_ttl_secs, 300);
        for bad in [0u64, 3601, u64::MAX] {
            let mut c = Config::default();
            c.global_risk.entry_reservation_ttl_secs = bad;
            let mut w = Vec::new();
            let err = validate_global_risk(&c, &mut w)
                .expect_err("an out-of-range reservation window must be refused");
            assert!(
                err.to_string().contains("entry_reservation_ttl_secs"),
                "{err}"
            );
        }
        for good in [1u64, 300, 3600] {
            let mut c = Config::default();
            c.global_risk.entry_reservation_ttl_secs = good;
            let mut w = Vec::new();
            validate_global_risk(&c, &mut w).expect("in-range window is accepted");
        }
    }
}

//! `solana-kit` — the Solana half of the suite.
//!
//! Contains everything that touches the chain:
//!   * [`consts`]   — program ids, PDA seeds and instruction discriminators
//!   * [`provider`] — RPC provider pool: health, breaker, failover, retry policy
//!   * [`rpc`]      — typed async RPC wrapper over the pool (classified retries)
//!   * [`fees`]     — priority-fee policy: bounds, escalation, adaptive oracle
//!   * [`ws`]       — reconnecting websocket client (`logsSubscribe`, …)
//!   * [`tokens`]   — keypair loading, balances, ATA management
//!   * [`pump`]     — Pump.fun bonding curve accounts + buy/sell instructions
//!   * [`pumpswap`] — PumpSwap (graduated) AMM buy/sell
//!   * [`raydium`]  — Raydium AMM v4 pool parsing + `swapBaseIn`
//!   * [`jupiter`]  — aggregator fallback
//!   * [`tx`]       — v0 transaction assembly, priority fees, Jito tips
//!   * [`execute`]  — simulate / broadcast / confirm
//!   * [`decode`]   — parse confirmed transactions back into `WalletTrade`s
//!   * [`pumpportal`] — PumpPortal websocket feed (fastest launch detection)
//!   * [`layout`]   — self-healing account-layout template store
//!
//! IMPORTANT: Pump.fun has changed its required account list several times
//! without a migration window (volume accumulators, fee config, and most
//! recently `bonding-curve-v2`). [`layout`] exists so a failing build can be
//! repaired from a *known-good* transaction instead of by editing code.

pub mod ata_prewarm;
pub mod cache;
pub mod confirmed_balances;
pub mod confirmed_fee;
pub mod consts;
pub mod decode;
pub mod events;
pub mod execute;
pub mod fee_transfer;
pub mod fees;
pub mod geyser;
pub mod holders;
pub mod jupiter;
pub mod landing;
pub mod layout;
pub mod nonce;
pub mod provider;
pub mod pump;
pub mod pumpportal;
pub mod pumpswap;
pub mod raydium;
pub mod rpc;
pub mod shredstream;
pub mod signer;
pub mod tenant_broadcast_guard;
pub mod tenant_signing_context;
pub mod tenant_transaction;
pub mod token_safety;
pub mod tokens;
pub mod tx;
pub mod venues;
pub mod ws;

pub use cache::AccountCache;
pub use consts::*;
pub use decode::{DecodedSwap, Side, SwapVenue};
pub use events::{find_graduation, find_launch, parse_logs, PumpEvent};
pub use execute::{ExecutionResult, Executor};
pub use fees::{FeeDecision, FeeOracle, FeePolicy};
pub use layout::{AccountLayout, LayoutStore};
pub use provider::{ProviderPool, ProviderStatus, RetryPolicy, RpcErrorClass};
pub use pump::{BondingCurveState, GlobalState, PumpContext};
pub use rpc::Rpc;
pub use signer::{
    build_signer_registry, LocalKeypairSigner, SignerRegistry, TransactionSigner,
    COPY_TRADING_IDENTITY, PRIMARY_SIGNER_IDENTITY, SNIPER_IDENTITY, STAKING_ADMIN_IDENTITY,
    TREASURY_IDENTITY,
};
pub use tenant_broadcast_guard::{guard_for, TenantBroadcastDeny, TenantBroadcastGuard};
pub use tenant_signing_context::{TenantSigningContext, TenantSigningDeny};
pub use tenant_transaction::{TenantTransaction, TenantTransactionMeta};
pub use tokens::Wallet;
pub use tx::{BuiltTx, TxBuilder, TxRequest};
pub use ws::{SolanaWs, WsMessage};

//! Shared market-data domain types and provider abstractions (SECOND.md §96).
//!
//! Part A adds the two public-data building blocks:
//! * [`ohlc`] — integer candles built from the observed trade tape
//!   (mirrors `migrations/0083_market_candles.sql`).
//! * [`token_meta`] — a bounded TTL cache where every record names its
//!   source and a miss never invents metadata.
//!
//! Both are PUBLIC market data: no tenant column, no tenant scoping. A
//! candle or a token symbol is the same fact for every organization.

pub mod ohlc;
pub mod token_meta;

pub use ohlc::{Candle, FrameOutcome, OhlcAggregator, OhlcError, TickReport, Timeframe, TradeTick};
pub use token_meta::{InsertOutcome, MetaLookup, TokenMeta, TokenMetaCache, TokenMetaError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::models::{BotModule, Venue};

/// Canonical market summary for discovery and screener tables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketTicker {
    pub id: String,
    pub symbol: String,
    pub name: String,
    pub venue: Venue,
    pub base_asset: String,
    pub quote_asset: String,
    pub price_usd_cents: u64,
    pub change_24h_bps: i32,
    pub volume_24h_usd_cents: u64,
    pub liquidity_usd_cents: u64,
    pub is_active: bool,
    pub compatible_modules: Vec<BotModule>,
    pub updated_at: DateTime<Utc>,
}

impl MarketTicker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        symbol: String,
        name: String,
        venue: Venue,
        base_asset: String,
        quote_asset: String,
        price_usd_cents: u64,
        change_24h_bps: i32,
        volume_24h_usd_cents: u64,
        liquidity_usd_cents: u64,
        compatible_modules: Vec<BotModule>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            symbol,
            name,
            venue,
            base_asset,
            quote_asset,
            price_usd_cents,
            change_24h_bps,
            volume_24h_usd_cents,
            liquidity_usd_cents,
            is_active: true,
            compatible_modules,
            updated_at: now,
        }
    }
}

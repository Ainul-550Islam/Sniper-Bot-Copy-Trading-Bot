//! Token metadata with a TTL cache and a mandatory source tag.
//!
//! Rules this module exists to enforce:
//!
//! * **Every served row names its source.** A metadata record without a
//!   non-empty `source` is refused at insert, so a chart or a risk gate can
//!   always say where the symbol/decimals came from.
//! * **A miss is a miss.** Nothing is synthesized from a mint address — no
//!   guessed symbol, no assumed decimals. The caller must fetch from a
//!   verified provider or refuse the operation.
//! * **Fresh and stale are different answers.** [`TokenMetaCache::get`]
//!   returns only entries inside the TTL. [`TokenMetaCache::lookup`] can
//!   return an expired entry, but it is explicitly tagged `fresh: false` with
//!   its age, so a caller cannot mistake it for current data.
//! * **The cache is bounded** by count and by TTL; `ttl_secs = 0` disables
//!   caching entirely rather than caching forever.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::MarketDataConfig;

/// Largest decimal count accepted, matching the OHLC math bound.
pub use super::ohlc::MAX_DECIMALS;

/// Why a metadata record or a cache configuration was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenMetaError {
    EmptyMint,
    EmptySymbol,
    /// A record must name the provider/tape that supplied it.
    EmptySource,
    DecimalsOutOfRange,
    NegativeTimestamp,
    InvalidCapacity,
}

impl TokenMetaError {
    pub fn as_str(&self) -> &'static str {
        match self {
            TokenMetaError::EmptyMint => "empty_mint",
            TokenMetaError::EmptySymbol => "empty_symbol",
            TokenMetaError::EmptySource => "empty_source",
            TokenMetaError::DecimalsOutOfRange => "decimals_out_of_range",
            TokenMetaError::NegativeTimestamp => "negative_timestamp",
            TokenMetaError::InvalidCapacity => "invalid_capacity",
        }
    }
}

impl std::fmt::Display for TokenMetaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for TokenMetaError {}

/// One token's metadata, as a provider reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMeta {
    pub mint: String,
    pub symbol: String,
    pub name: String,
    pub decimals: u8,
    /// Provider identity (`rugcheck`, `geyser`, `jupiter`, …). Never defaulted.
    pub source: String,
    /// When the provider answer was read (Unix ms).
    pub fetched_at_ms: i64,
}

impl TokenMeta {
    pub fn validate(&self) -> Result<(), TokenMetaError> {
        if self.mint.trim().is_empty() {
            return Err(TokenMetaError::EmptyMint);
        }
        if self.symbol.trim().is_empty() {
            return Err(TokenMetaError::EmptySymbol);
        }
        if self.source.trim().is_empty() {
            return Err(TokenMetaError::EmptySource);
        }
        if self.decimals > MAX_DECIMALS {
            return Err(TokenMetaError::DecimalsOutOfRange);
        }
        if self.fetched_at_ms < 0 {
            return Err(TokenMetaError::NegativeTimestamp);
        }
        Ok(())
    }
}

/// A cache answer with its freshness explicitly attached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaLookup {
    pub meta: TokenMeta,
    pub age_ms: i64,
    /// False when the TTL has elapsed. An expired entry is never returned by
    /// [`TokenMetaCache::get`].
    pub fresh: bool,
}

/// Whether an insert was actually cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Stored,
    /// `ttl_secs = 0`: caching is disabled, nothing was retained.
    NotCached,
}

#[derive(Debug, Clone)]
struct Entry {
    meta: TokenMeta,
    /// Insertion order, so the count bound evicts the oldest insert rather
    /// than an arbitrary HashMap victim.
    seq: u64,
}

/// Bounded TTL cache of token metadata.
#[derive(Debug)]
pub struct TokenMetaCache {
    ttl_ms: i64,
    capacity: usize,
    entries: HashMap<String, Entry>,
    seq: u64,
    hits: u64,
    misses: u64,
    expired: u64,
}

impl TokenMetaCache {
    pub fn new(cfg: &MarketDataConfig) -> Result<Self, TokenMetaError> {
        if cfg.token_meta_max_entries == 0 {
            return Err(TokenMetaError::InvalidCapacity);
        }
        Ok(TokenMetaCache {
            ttl_ms: i64::try_from(cfg.token_meta_ttl_secs)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000),
            capacity: cfg.token_meta_max_entries,
            entries: HashMap::new(),
            seq: 0,
            hits: 0,
            misses: 0,
            expired: 0,
        })
    }

    /// TTL in milliseconds (`0` = caching disabled).
    pub fn ttl_ms(&self) -> i64 {
        self.ttl_ms
    }

    /// Cache a provider answer. A malformed record is refused, so a bad
    /// upstream payload cannot become the cached truth.
    pub fn insert(&mut self, meta: TokenMeta) -> Result<InsertOutcome, TokenMetaError> {
        meta.validate()?;
        if self.ttl_ms == 0 {
            return Ok(InsertOutcome::NotCached);
        }
        self.seq = self.seq.saturating_add(1);
        self.entries.insert(
            meta.mint.clone(),
            Entry {
                meta,
                seq: self.seq,
            },
        );
        while self.entries.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
        Ok(InsertOutcome::Stored)
    }

    /// A FRESH answer only. `None` means "not known right now" — the caller
    /// must fetch or refuse, never invent a symbol.
    pub fn get(&mut self, mint: &str, now_ms: i64) -> Option<TokenMeta> {
        self.lookup(mint, now_ms)
            .filter(|l| l.fresh)
            .map(|l| l.meta)
    }

    /// An answer with its age and freshness, so a caller that deliberately
    /// wants a stale fallback has to say so.
    pub fn lookup(&mut self, mint: &str, now_ms: i64) -> Option<MetaLookup> {
        let Some(entry) = self.entries.get(mint) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        let age_ms = now_ms.saturating_sub(entry.meta.fetched_at_ms).max(0);
        let fresh = self.ttl_ms > 0 && age_ms < self.ttl_ms;
        if fresh {
            self.hits = self.hits.saturating_add(1);
        } else {
            self.expired = self.expired.saturating_add(1);
        }
        Some(MetaLookup {
            meta: entry.meta.clone(),
            age_ms,
            fresh,
        })
    }

    /// Read-only peek that does not move the counters (dashboards, tests).
    pub fn peek(&self, mint: &str, now_ms: i64) -> Option<MetaLookup> {
        let entry = self.entries.get(mint)?;
        let age_ms = now_ms.saturating_sub(entry.meta.fetched_at_ms).max(0);
        Some(MetaLookup {
            meta: entry.meta.clone(),
            age_ms,
            fresh: self.ttl_ms > 0 && age_ms < self.ttl_ms,
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `(hits, misses, expired)` — the counters a cache dashboard needs.
    pub fn counters(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.expired)
    }

    /// Drop expired entries. Returns how many were removed.
    pub fn prune(&mut self, now_ms: i64) -> usize {
        if self.ttl_ms == 0 {
            let n = self.entries.len();
            self.entries.clear();
            return n;
        }
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| now_ms.saturating_sub(e.meta.fetched_at_ms) >= self.ttl_ms)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &stale {
            self.entries.remove(k);
        }
        stale.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(ttl_secs: u64, capacity: usize) -> MarketDataConfig {
        MarketDataConfig {
            token_meta_ttl_secs: ttl_secs,
            token_meta_max_entries: capacity,
            ..Default::default()
        }
    }

    fn meta(mint: &str, fetched_at_ms: i64) -> TokenMeta {
        TokenMeta {
            mint: mint.into(),
            symbol: "TKN".into(),
            name: "Token".into(),
            decimals: 6,
            source: "rugcheck".into(),
            fetched_at_ms,
        }
    }

    #[test]
    fn a_fresh_entry_is_served_with_its_source() {
        let mut cache = TokenMetaCache::new(&cfg(3_600, 8)).unwrap();
        assert_eq!(
            cache.insert(meta("MINT", 1_000)).unwrap(),
            InsertOutcome::Stored
        );
        let got = cache.get("MINT", 2_000).expect("fresh");
        assert_eq!(got.source, "rugcheck");
        assert_eq!(got.decimals, 6);
        let lookup = cache.lookup("MINT", 2_000).unwrap();
        assert!(lookup.fresh);
        assert_eq!(lookup.age_ms, 1_000);
    }

    #[test]
    fn an_expired_entry_is_never_returned_as_fresh() {
        let mut cache = TokenMetaCache::new(&cfg(60, 8)).unwrap();
        cache.insert(meta("MINT", 0)).unwrap();
        assert!(cache.get("MINT", 59_999).is_some());
        assert!(
            cache.get("MINT", 60_000).is_none(),
            "the TTL boundary is exclusive"
        );
        let stale = cache
            .lookup("MINT", 120_000)
            .expect("stale answer is explicit");
        assert!(!stale.fresh);
        assert_eq!(stale.age_ms, 120_000);
        assert_eq!(stale.meta.source, "rugcheck");
    }

    #[test]
    fn a_miss_invents_nothing() {
        let mut cache = TokenMetaCache::new(&cfg(3_600, 8)).unwrap();
        assert!(cache.get("UNKNOWN", 1_000).is_none());
        assert!(cache.lookup("UNKNOWN", 1_000).is_none());
        assert_eq!(cache.counters(), (0, 2, 0));
    }

    #[test]
    fn zero_ttl_disables_caching_instead_of_caching_forever() {
        let mut cache = TokenMetaCache::new(&cfg(0, 8)).unwrap();
        assert_eq!(
            cache.insert(meta("MINT", 1_000)).unwrap(),
            InsertOutcome::NotCached
        );
        assert!(cache.is_empty());
        assert!(cache.get("MINT", 1_000).is_none());
    }

    #[test]
    fn a_record_without_a_source_or_symbol_is_refused() {
        let mut cache = TokenMetaCache::new(&cfg(3_600, 8)).unwrap();
        let mut m = meta("MINT", 0);
        m.source = "  ".into();
        assert_eq!(cache.insert(m).err(), Some(TokenMetaError::EmptySource));
        let mut m = meta("MINT", 0);
        m.symbol = String::new();
        assert_eq!(cache.insert(m).err(), Some(TokenMetaError::EmptySymbol));
        let mut m = meta("MINT", 0);
        m.decimals = MAX_DECIMALS + 1;
        assert_eq!(
            cache.insert(m).err(),
            Some(TokenMetaError::DecimalsOutOfRange)
        );
        let m = meta("MINT", -1);
        assert_eq!(
            cache.insert(m).err(),
            Some(TokenMetaError::NegativeTimestamp)
        );
        assert!(cache.is_empty(), "nothing bad was retained");
    }

    #[test]
    fn the_count_bound_evicts_the_oldest_insert() {
        let mut cache = TokenMetaCache::new(&cfg(3_600, 2)).unwrap();
        cache.insert(meta("A", 0)).unwrap();
        cache.insert(meta("B", 0)).unwrap();
        cache.insert(meta("C", 0)).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(cache.get("A", 1).is_none(), "the oldest insert is gone");
        assert!(cache.get("B", 1).is_some());
        assert!(cache.get("C", 1).is_some());
    }

    #[test]
    fn re_inserting_a_mint_refreshes_it_without_growing_the_cache() {
        let mut cache = TokenMetaCache::new(&cfg(60, 2)).unwrap();
        cache.insert(meta("A", 0)).unwrap();
        let mut refreshed = meta("A", 70_000);
        refreshed.symbol = "NEW".into();
        refreshed.source = "jupiter".into();
        cache.insert(refreshed).unwrap();
        assert_eq!(cache.len(), 1);
        let got = cache.get("A", 70_001).unwrap();
        assert_eq!(got.symbol, "NEW");
        assert_eq!(got.source, "jupiter");
    }

    #[test]
    fn prune_drops_only_expired_entries() {
        let mut cache = TokenMetaCache::new(&cfg(60, 8)).unwrap();
        cache.insert(meta("OLD", 0)).unwrap();
        cache.insert(meta("NEW", 50_000)).unwrap();
        assert_eq!(cache.prune(60_000), 1);
        assert_eq!(cache.len(), 1);
        assert!(cache.get("NEW", 60_000).is_some());
    }

    #[test]
    fn counters_separate_hits_misses_and_expiry() {
        let mut cache = TokenMetaCache::new(&cfg(60, 8)).unwrap();
        cache.insert(meta("A", 0)).unwrap();
        let _ = cache.get("A", 1_000); // hit
        let _ = cache.get("B", 1_000); // miss
        let _ = cache.get("A", 60_000); // expired
        assert_eq!(cache.counters(), (1, 1, 1));
    }

    #[test]
    fn peek_does_not_move_the_counters() {
        let mut cache = TokenMetaCache::new(&cfg(60, 8)).unwrap();
        cache.insert(meta("A", 0)).unwrap();
        assert!(cache.peek("A", 1_000).unwrap().fresh);
        assert!(cache.peek("MISSING", 1_000).is_none());
        assert_eq!(cache.counters(), (0, 0, 0));
    }

    #[test]
    fn a_zero_capacity_cache_is_refused() {
        assert_eq!(
            TokenMetaCache::new(&cfg(60, 0)).err(),
            Some(TokenMetaError::InvalidCapacity)
        );
    }
}

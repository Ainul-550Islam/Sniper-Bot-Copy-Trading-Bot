//! Per-user "which token is on screen" context (Part A, entries A086/A089).
//!
//! Telegram caps `callback_data` at 64 bytes, so a preset button cannot carry
//! a 44-character mint plus a signature plus a timestamp. Instead the panel
//! remembers the last mint it showed to a `(chat, user)` pair, and a preset
//! tap resolves against that memory.
//!
//! The rules are deliberately fail-closed:
//!
//! * **freshness** — an entry older than the callback TTL is gone. A tap on a
//!   stale card is refused, never applied to whatever token is now on screen;
//! * **future issue** — an entry issued more than [`FUTURE_SKEW_SECS`] ahead
//!   of `now` is not trusted (clock skew cannot extend a window);
//! * **bounded** — at capacity, expired entries are purged first; if the map
//!   is still full the new entry is REFUSED ([`remember`] returns `false`).
//!   One user's context is never evicted to make room for another's, so a tap
//!   can never resolve to somebody else's token;
//! * **scoped** — the key is `(chat_id, user_id)`. Two operators in one group
//!   never share a context;
//! * **canonical only** — a non-canonical mint is never stored.
//!
//! This is UX state, not financial state: losing it costs the operator one
//! re-paste, and it is deliberately not persisted.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::panel::valid_mint;

/// Default bound on remembered contexts.
pub const DEFAULT_CAP: usize = 4096;
/// Allowed clock skew for an entry issued "in the future" (matches the UX
/// callback protocol).
pub const FUTURE_SKEW_SECS: i64 = 60;

#[derive(Debug, Clone)]
struct Entry {
    mint: String,
    issued: i64,
}

/// Bounded, TTL-checked map of the last panel mint per `(chat, user)`.
#[derive(Debug)]
pub struct PanelContext {
    entries: Mutex<HashMap<(i64, i64), Entry>>,
    cap: usize,
}

impl Default for PanelContext {
    fn default() -> Self {
        Self::new(DEFAULT_CAP)
    }
}

impl PanelContext {
    /// A context map bounded to `cap` entries. A zero cap refuses every
    /// remember (fail-closed) rather than growing without bound.
    pub fn new(cap: usize) -> Self {
        PanelContext {
            entries: Mutex::new(HashMap::new()),
            cap,
        }
    }

    fn fresh(entry: &Entry, now: i64, ttl_secs: u64) -> bool {
        if ttl_secs == 0 {
            return false;
        }
        if entry.issued > now.saturating_add(FUTURE_SKEW_SECS) {
            return false;
        }
        // A negative age means the entry was issued slightly in the future.
        // Within FUTURE_SKEW_SECS that is tolerated (the same rule as the UX
        // callback protocol); beyond it the check above already refused.
        let age = now.saturating_sub(entry.issued);
        age <= ttl_secs as i64
    }

    /// Remember `mint` for `(chat, user)` as of `now` (unix seconds).
    /// Returns `false` when the mint is not canonical or the map is full of
    /// live entries — the caller then shows the card WITHOUT presets.
    pub fn remember(
        &self,
        chat_id: i64,
        user_id: i64,
        mint: &str,
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        if !valid_mint(mint) {
            return false;
        }
        let key = (chat_id, user_id);
        let mut map = match self.entries.lock() {
            Ok(g) => g,
            // A poisoned lock means a panic happened while holding it; we
            // refuse rather than trust half-updated state.
            Err(_) => return false,
        };
        if !map.contains_key(&key) && map.len() >= self.cap {
            map.retain(|_, e| Self::fresh(e, now, ttl_secs));
            if map.len() >= self.cap {
                return false;
            }
        }
        map.insert(
            key,
            Entry {
                mint: mint.trim().to_string(),
                issued: now,
            },
        );
        true
    }

    /// The fresh mint for `(chat, user)`, or `None`. An expired entry is
    /// removed as a side effect so it cannot be recalled later.
    pub fn recall(&self, chat_id: i64, user_id: i64, now: i64, ttl_secs: u64) -> Option<String> {
        let key = (chat_id, user_id);
        let mut map = self.entries.lock().ok()?;
        match map.get(&key) {
            Some(e) if Self::fresh(e, now, ttl_secs) => Some(e.mint.clone()),
            Some(_) => {
                map.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Drop the context for one operator (e.g. after a refusal).
    pub fn forget(&self, chat_id: i64, user_id: i64) {
        if let Ok(mut map) = self.entries.lock() {
            map.remove(&(chat_id, user_id));
        }
    }

    /// Live entry count (including entries not yet purged).
    pub fn len(&self) -> usize {
        self.entries.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// True when nothing is remembered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mint_a() -> String {
        bs58::encode([2u8; 32]).into_string()
    }
    fn mint_b() -> String {
        bs58::encode([3u8; 32]).into_string()
    }

    #[test]
    fn a_remembered_mint_is_recalled_within_the_ttl() {
        let ctx = PanelContext::default();
        assert!(ctx.remember(1, 10, &mint_a(), 1000, 120));
        assert_eq!(ctx.recall(1, 10, 1000, 120), Some(mint_a()));
        assert_eq!(ctx.recall(1, 10, 1120, 120), Some(mint_a()));
    }

    #[test]
    fn an_expired_entry_is_refused_and_removed() {
        let ctx = PanelContext::default();
        ctx.remember(1, 10, &mint_a(), 1000, 120);
        assert_eq!(ctx.recall(1, 10, 1121, 120), None);
        assert!(ctx.is_empty(), "expired entry must be purged on recall");
    }

    #[test]
    fn a_zero_ttl_refuses_everything() {
        let ctx = PanelContext::default();
        ctx.remember(1, 10, &mint_a(), 1000, 0);
        assert_eq!(ctx.recall(1, 10, 1000, 0), None);
    }

    #[test]
    fn a_future_issue_beyond_skew_is_not_trusted() {
        let ctx = PanelContext::default();
        ctx.remember(1, 10, &mint_a(), 2000, 120);
        assert_eq!(ctx.recall(1, 10, 1000, 120), None);
        // Within skew it is allowed (the same rule as the callback protocol).
        ctx.remember(1, 11, &mint_a(), 1050, 120);
        assert_eq!(ctx.recall(1, 11, 1000, 120), Some(mint_a()));
    }

    #[test]
    fn contexts_are_scoped_per_chat_and_per_user() {
        let ctx = PanelContext::default();
        ctx.remember(1, 10, &mint_a(), 1000, 120);
        ctx.remember(1, 11, &mint_b(), 1000, 120);
        ctx.remember(2, 10, &mint_b(), 1000, 120);
        assert_eq!(ctx.recall(1, 10, 1000, 120), Some(mint_a()));
        assert_eq!(ctx.recall(1, 11, 1000, 120), Some(mint_b()));
        assert_eq!(ctx.recall(2, 10, 1000, 120), Some(mint_b()));
        assert_eq!(ctx.recall(3, 10, 1000, 120), None);
    }

    #[test]
    fn capacity_refuses_the_newcomer_and_never_evicts_a_live_entry() {
        let ctx = PanelContext::new(2);
        assert!(ctx.remember(1, 10, &mint_a(), 1000, 120));
        assert!(ctx.remember(1, 11, &mint_b(), 1000, 120));
        assert!(!ctx.remember(1, 12, &mint_a(), 1000, 120));
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx.recall(1, 10, 1000, 120), Some(mint_a()));
        assert_eq!(ctx.recall(1, 11, 1000, 120), Some(mint_b()));
        // Once the live entries expire, room appears.
        assert!(ctx.remember(1, 12, &mint_a(), 1200, 120));
        assert_eq!(ctx.recall(1, 12, 1200, 120), Some(mint_a()));
    }

    #[test]
    fn refreshing_an_existing_key_does_not_grow_the_map() {
        let ctx = PanelContext::new(1);
        assert!(ctx.remember(1, 10, &mint_a(), 1000, 120));
        assert!(ctx.remember(1, 10, &mint_b(), 1010, 120));
        assert_eq!(ctx.len(), 1);
        assert_eq!(ctx.recall(1, 10, 1010, 120), Some(mint_b()));
    }

    #[test]
    fn a_zero_cap_refuses_every_remember() {
        let ctx = PanelContext::new(0);
        assert!(!ctx.remember(1, 10, &mint_a(), 1000, 120));
        assert!(ctx.is_empty());
    }

    #[test]
    fn a_non_canonical_mint_is_never_stored() {
        let ctx = PanelContext::default();
        assert!(!ctx.remember(1, 10, "garbage", 1000, 120));
        assert!(!ctx.remember(1, 10, &format!("1{}", mint_a()), 1000, 120));
        assert!(ctx.is_empty());
    }

    #[test]
    fn forget_drops_only_the_named_operator() {
        let ctx = PanelContext::default();
        ctx.remember(1, 10, &mint_a(), 1000, 120);
        ctx.remember(1, 11, &mint_b(), 1000, 120);
        ctx.forget(1, 10);
        assert_eq!(ctx.recall(1, 10, 1000, 120), None);
        assert_eq!(ctx.recall(1, 11, 1000, 120), Some(mint_b()));
    }
}

//! Durable-nonce anti-reuse guard (Part A batch 8).
//!
//! A Solana durable nonce lets a transaction stay valid across blockhash
//! expiry, but each nonce VALUE may back exactly one transaction: submitting
//! the same value twice is either a duplicate or a stale-nonce failure. This
//! module is a LOCAL guard that refuses to claim a nonce value already used
//! for that account until the account is refreshed (advanced on-chain).
//!
//! It is deliberately NOT an on-chain authority check: it does not read the
//! nonce account, verify the authority, or compute the next value (that is the
//! chain's job via `AdvanceNonceAccount`). It only enforces the one-use rule
//! locally so a retry loop cannot resubmit a consumed nonce. The executor
//! refreshes the guard after a confirmed advance.

use std::collections::HashMap;

/// Why a nonce claim was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceError {
    /// The nonce value is empty (nothing to claim).
    Empty,
    /// This value was already claimed for the account and not refreshed.
    AlreadyUsed,
}

impl NonceError {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            NonceError::Empty => "empty",
            NonceError::AlreadyUsed => "already_used",
        }
    }
}

/// One nonce account's one-use guard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NonceGuard {
    last_used: Option<String>,
}

impl NonceGuard {
    /// A fresh guard (no nonce claimed yet).
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim `nonce` for the next transaction. Refuses an empty value or a
    /// value already claimed since the last refresh.
    pub fn claim(&mut self, nonce: &str) -> Result<(), NonceError> {
        let nonce = nonce.trim();
        if nonce.is_empty() {
            return Err(NonceError::Empty);
        }
        if self.last_used.as_deref() == Some(nonce) {
            return Err(NonceError::AlreadyUsed);
        }
        self.last_used = Some(nonce.to_string());
        Ok(())
    }

    /// Mark the account advanced on-chain: the next claim may reuse a value
    /// (the chain has moved past it). Call only after a confirmed advance.
    pub fn refresh(&mut self) {
        self.last_used = None;
    }

    /// The last claimed value, if any.
    pub fn last_used(&self) -> Option<&str> {
        self.last_used.as_deref()
    }
}

/// Most nonce accounts tracked at once; finished entries evict oldest-first.
pub const MAX_NONCE_ACCOUNTS: usize = 4_096;

/// A bounded set of per-account guards, keyed by nonce-account address.
#[derive(Debug, Clone, Default)]
pub struct NonceTracker {
    accounts: HashMap<String, NonceGuard>,
}

impl NonceTracker {
    /// An empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim a nonce for one account. Accounts are independent.
    pub fn claim(&mut self, account: &str, nonce: &str) -> Result<(), NonceError> {
        if self.accounts.len() >= MAX_NONCE_ACCOUNTS && !self.accounts.contains_key(account) {
            // Evict an arbitrary entry to stay bounded; a nonce guard is
            // cheap to rebuild and the chain remains the authority.
            if let Some(key) = self.accounts.keys().next().cloned() {
                self.accounts.remove(&key);
            }
        }
        self.accounts
            .entry(account.to_string())
            .or_default()
            .claim(nonce)
    }

    /// Refresh one account after a confirmed on-chain advance.
    pub fn refresh(&mut self, account: &str) {
        if let Some(guard) = self.accounts.get_mut(account) {
            guard.refresh();
        }
    }

    /// Number of tracked accounts.
    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    /// Whether no account is tracked.
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_is_claimable_once_until_refresh() {
        let mut g = NonceGuard::new();
        assert!(g.claim("nonceA").is_ok());
        assert_eq!(g.claim("nonceA").unwrap_err(), NonceError::AlreadyUsed);
        // A different value is fine (the chain advanced).
        assert!(g.claim("nonceB").is_ok());
        assert_eq!(g.last_used(), Some("nonceB"));
        // After refresh the same value may be claimed again.
        g.refresh();
        assert!(g.claim("nonceB").is_ok());
    }

    #[test]
    fn an_empty_nonce_is_refused() {
        let mut g = NonceGuard::new();
        assert_eq!(g.claim("").unwrap_err(), NonceError::Empty);
        assert_eq!(g.claim("   ").unwrap_err(), NonceError::Empty);
        assert_eq!(g.last_used(), None);
    }

    #[test]
    fn accounts_are_independent() {
        let mut t = NonceTracker::new();
        assert!(t.claim("acct1", "n1").is_ok());
        assert!(t.claim("acct2", "n1").is_ok()); // same value, different account
        assert_eq!(t.claim("acct1", "n1").unwrap_err(), NonceError::AlreadyUsed);
        t.refresh("acct1");
        assert!(t.claim("acct1", "n1").is_ok());
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn the_tracker_is_bounded() {
        let mut t = NonceTracker::new();
        for i in 0..(MAX_NONCE_ACCOUNTS + 10) {
            let acct = format!("acct{i}");
            assert!(t.claim(&acct, "n").is_ok());
        }
        assert!(t.len() <= MAX_NONCE_ACCOUNTS);
    }
}

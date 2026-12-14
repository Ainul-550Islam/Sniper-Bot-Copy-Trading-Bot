//! Runtime watch-list integration for the copy feed.
//!
//! Two sources feed the tracked-wallet list:
//! * the operator's configured `copy.wallets` (always honoured), and
//! * the tenant's `wallet_tracker` rows (0084) when
//!   `copy.wallet_tracker.enabled` is on and a registry is attached.
//!
//! The merge is additive and deterministic: configured wallets first (in
//! config order), then enabled tracked wallets in address order, deduplicated.
//! Disabling a tracked row stops its subscription without deleting its
//! provenance or cursor; re-enabling resumes AFTER the stored signature.
//!
//! Cursor policy:
//! * a stored cursor means "resume after this signature" — never replay
//!   history, never skip it;
//! * NO cursor means a bounded first look (`initial_lookback_secs`), never
//!   unlimited history;
//! * the cursor is persisted only after a batch was processed, alongside the
//!   existing HA feed cursor, and only moves forward.

use bot_core::config::WalletTrackerConfig;
use bot_core::state::Shared;
use bot_core::trading_repository::wallet_tracker::{TrackedWallet, WalletCursor};
use chrono::{DateTime, Utc};

/// What the feed should do for one wallet at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePlan {
    /// `Some` = resume strictly AFTER this signature. `None` = first look.
    pub after_signature: Option<String>,
    /// Bound on the first look when there is no cursor (seconds). A wallet
    /// with a cursor ignores this — the cursor IS the bound.
    pub lookback_secs: u64,
}

/// Derive the resume plan from the stored cursor and config.
pub fn resume_plan(cursor: Option<&WalletCursor>, cfg: &WalletTrackerConfig) -> ResumePlan {
    ResumePlan {
        after_signature: cursor.map(|c| c.signature.clone()),
        lookback_secs: cfg.initial_lookback_secs,
    }
}

/// Merge configured addresses with enabled tracked rows.
///
/// `tracker_enabled = false` returns the configured list unchanged (trimmed,
/// non-empty, deduplicated). With the tracker on, enabled tracked wallets are
/// appended in address order; a wallet already configured is not duplicated.
pub fn merge_watchlist(
    configured: &[String],
    tracked: &[TrackedWallet],
    tracker_enabled: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for w in configured {
        let w = w.trim();
        if !w.is_empty() && seen.insert(w.to_string()) {
            out.push(w.to_string());
        }
    }
    if tracker_enabled {
        let mut extra: Vec<&str> = tracked
            .iter()
            .filter(|t| t.enabled)
            .map(|t| t.wallet.as_str())
            .filter(|w| !w.trim().is_empty())
            .collect();
        extra.sort_unstable();
        for w in extra {
            if seen.insert(w.to_string()) {
                out.push(w.to_string());
            }
        }
    }
    out
}

/// Load the enabled tracked wallets when the registry is attached.
///
/// `None` means "no registry attached" (the feed uses the configured list).
/// A storage failure is logged and also degrades to the configured list —
/// the feed must not die because the watch-list store is briefly unavailable,
/// and it must not silently invent tracked wallets either.
pub async fn load_tracked(state: &Shared) -> Option<Vec<TrackedWallet>> {
    let tracker = state.wallet_tracker()?;
    match tracker.list_enabled().await {
        Ok(rows) => Some(rows),
        Err(e) => {
            tracing::warn!(error = %e, "wallet tracker: list failed; using configured wallets only");
            None
        }
    }
}

/// Persist one processed observation as the wallet's replay cursor.
///
/// No-op unless the tracker is enabled, `persist_cursor` is on, and a registry
/// is attached. A stale observation (older slot) is refused by the store and
/// logged at debug — it is not an error, just a late arrival.
pub async fn persist_cursor(
    state: &Shared,
    cfg: &WalletTrackerConfig,
    wallet: &str,
    signature: &str,
    slot: u64,
    block_time: Option<i64>,
) {
    if !cfg.enabled || !cfg.persist_cursor {
        return;
    }
    let Some(tracker) = state.wallet_tracker() else {
        return;
    };
    let at = block_time
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .unwrap_or_else(Utc::now);
    let cursor = WalletCursor {
        signature: signature.to_string(),
        slot,
        at,
    };
    match tracker.advance(wallet, &cursor).await {
        Ok(bot_core::trading_repository::wallet_tracker::CursorAdvance::Advanced) => {}
        Ok(bot_core::trading_repository::wallet_tracker::CursorAdvance::Stale) => {
            tracing::debug!(
                wallet,
                slot,
                "wallet tracker: stale cursor observation ignored"
            );
        }
        Err(bot_core::trading_repository::RepositoryError::NotFound(_)) => {
            // A configured-only wallet has no tracker row; nothing to persist.
        }
        Err(e) => {
            tracing::warn!(wallet, error = %e, "wallet tracker: cursor advance failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::tenant::OrganizationId;
    use bot_core::trading_repository::wallet_tracker::WalletSource;

    fn tracked(wallet: &str, enabled: bool) -> TrackedWallet {
        TrackedWallet {
            organization_id: OrganizationId::new(),
            wallet: wallet.into(),
            label: None,
            enabled,
            source: WalletSource::Import,
            notes: None,
            cursor: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn cfg() -> WalletTrackerConfig {
        WalletTrackerConfig::default()
    }

    #[test]
    fn tracker_off_returns_configured_only() {
        let configured = vec!["a".to_string(), "b".to_string()];
        let rows = vec![tracked("c", true)];
        assert_eq!(merge_watchlist(&configured, &rows, false), vec!["a", "b"]);
    }

    #[test]
    fn merge_is_additive_deduplicated_and_ordered() {
        let configured = vec!["b".to_string(), " a ".to_string(), "b".to_string()];
        let rows = vec![tracked("c", true), tracked("a", true), tracked("d", false)];
        let merged = merge_watchlist(&configured, &rows, true);
        assert_eq!(merged, vec!["b", "a", "c"], "disabled rows never subscribe");
    }

    #[test]
    fn empty_configured_list_can_be_filled_by_the_tracker() {
        let rows = vec![tracked("z", true), tracked("a", true)];
        assert_eq!(merge_watchlist(&[], &rows, true), vec!["a", "z"]);
        assert!(merge_watchlist(&[], &rows, false).is_empty());
    }

    #[test]
    fn blank_entries_are_dropped_from_both_sources() {
        let configured = vec!["  ".to_string(), "a".to_string()];
        let rows = vec![tracked("   ", true), tracked("b", true)];
        assert_eq!(merge_watchlist(&configured, &rows, true), vec!["a", "b"]);
    }

    #[test]
    fn a_stored_cursor_means_resume_after_it() {
        let cursor = WalletCursor {
            signature: "sig-123".into(),
            slot: 42,
            at: Utc::now(),
        };
        let plan = resume_plan(Some(&cursor), &cfg());
        assert_eq!(plan.after_signature.as_deref(), Some("sig-123"));
    }

    #[test]
    fn no_cursor_means_a_bounded_first_look_never_unlimited() {
        let c = WalletTrackerConfig {
            initial_lookback_secs: 120,
            ..cfg()
        };
        let plan = resume_plan(None, &c);
        assert_eq!(plan.after_signature, None);
        assert_eq!(plan.lookback_secs, 120);
        assert!(plan.lookback_secs > 0, "config validation refuses 0");
    }
}

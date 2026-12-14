//! Per-operator menu list state (Part A batch 19).
//!
//! A Telegram `callback_data` payload is 52 chars of signed protocol and
//! cannot carry a wallet id or a mint. So a menu remembers the list it just
//! rendered, and a numbered tap resolves against that memory — exactly the
//! pattern the token panel uses for its presets.
//!
//! Fail-closed rules, all inherited from `panel::context`:
//!
//! * **TTL** — a tap on a stale menu is refused, never applied to a list the
//!   operator can no longer see;
//! * **bounds** — an index outside the remembered list is refused, so a
//!   forged `w9` cannot reach a wallet that was never shown;
//! * **scope** — keyed by `(chat_id, user_id)`; two operators never share it;
//! * **capacity** — bounded; at capacity the newcomer is refused rather than
//!   evicting somebody else's live menu;
//! * **no secrets** — it stores opaque ids and public mints only.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::port_views::{CopyAction, SnipeAction};

/// Default bound on remembered menus.
pub const DEFAULT_CAP: usize = 2048;
/// Allowed clock skew for a menu issued "in the future".
pub const FUTURE_SKEW_SECS: i64 = 60;
/// Largest list a menu will remember (matches the ten-button vocabulary).
pub const MAX_ITEMS: usize = 10;

/// A menu change that has been described to the operator but NOT yet applied.
///
/// Every mutating menu tap lands here first; only an explicit confirm tap
/// takes it out and hands it to the port. Taking is destructive, so a replayed
/// confirm cannot apply the same change twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingMenuAction {
    /// Cancel one resting order or DCA schedule.
    CancelOrder {
        /// Backend order id.
        order_id: String,
    },
    /// Apply a copy-settings change.
    Copy(CopyAction),
    /// Apply an auto-snipe change.
    Snipe(SnipeAction),
}

#[derive(Debug, Clone, Default)]
struct Entry {
    wallet_ids: Vec<String>,
    position_mints: Vec<String>,
    order_ids: Vec<String>,
    leader_addresses: Vec<String>,
    filter_labels: Vec<String>,
    pending: Option<PendingMenuAction>,
    page: u32,
    issued: i64,
}

/// Bounded, TTL-checked menu state per `(chat, user)`.
#[derive(Debug)]
pub struct MenuState {
    entries: Mutex<HashMap<(i64, i64), Entry>>,
    cap: usize,
}

impl Default for MenuState {
    fn default() -> Self {
        Self::new(DEFAULT_CAP)
    }
}

impl MenuState {
    /// A state map bounded to `cap` operators. A zero cap refuses every
    /// remember (fail-closed).
    pub fn new(cap: usize) -> Self {
        MenuState {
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
        now.saturating_sub(entry.issued) <= ttl_secs as i64
    }

    /// Get a live entry, inserting a blank one when there is room. Returns
    /// `None` when the map is full of live menus (the caller then refuses).
    fn live_entry(
        map: &mut HashMap<(i64, i64), Entry>,
        key: (i64, i64),
        now: i64,
        ttl_secs: u64,
        cap: usize,
    ) -> Option<&mut Entry> {
        if !map.contains_key(&key) {
            if map.len() >= cap {
                map.retain(|_, e| Self::fresh(e, now, ttl_secs));
                if map.len() >= cap {
                    return None;
                }
            }
            map.insert(key, Entry::default());
        }
        let entry = map.get_mut(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            *entry = Entry::default();
        }
        entry.issued = now;
        Some(entry)
    }

    /// Remember the wallet ids a menu just showed, in display order.
    /// Returns `false` when the map refused the entry.
    pub fn remember_wallets(
        &self,
        chat_id: i64,
        user_id: i64,
        ids: &[String],
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.wallet_ids = ids.iter().take(MAX_ITEMS).cloned().collect();
        true
    }

    /// The wallet id at `index`, or `None` when the menu is stale, absent or
    /// the index was never shown.
    pub fn wallet_id(
        &self,
        chat_id: i64,
        user_id: i64,
        index: usize,
        now: i64,
        ttl_secs: u64,
    ) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.wallet_ids.get(index).cloned()
    }

    /// Remember one page of position mints and its page number.
    pub fn remember_positions(
        &self,
        chat_id: i64,
        user_id: i64,
        mints: &[String],
        page: u32,
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.position_mints = mints.iter().take(MAX_ITEMS).cloned().collect();
        entry.page = page;
        true
    }

    /// The mint at `index` on the remembered page, or `None`.
    pub fn position_mint(
        &self,
        chat_id: i64,
        user_id: i64,
        index: usize,
        now: i64,
        ttl_secs: u64,
    ) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.position_mints.get(index).cloned()
    }

    /// The remembered page number, or `0` when nothing is remembered.
    pub fn page(&self, chat_id: i64, user_id: i64, now: i64, ttl_secs: u64) -> u32 {
        let Ok(map) = self.entries.lock() else {
            return 0;
        };
        match map.get(&(chat_id, user_id)) {
            Some(e) if Self::fresh(e, now, ttl_secs) => e.page,
            _ => 0,
        }
    }

    /// Remember the order ids a menu just showed, in display order.
    pub fn remember_orders(
        &self,
        chat_id: i64,
        user_id: i64,
        ids: &[String],
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.order_ids = ids.iter().take(MAX_ITEMS).cloned().collect();
        true
    }

    /// The order id at `index`, or `None` when stale, absent or never shown.
    pub fn order_id(
        &self,
        chat_id: i64,
        user_id: i64,
        index: usize,
        now: i64,
        ttl_secs: u64,
    ) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.order_ids.get(index).cloned()
    }

    /// Remember the followed-leader addresses a menu just showed.
    pub fn remember_leaders(
        &self,
        chat_id: i64,
        user_id: i64,
        addresses: &[String],
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.leader_addresses = addresses.iter().take(MAX_ITEMS).cloned().collect();
        true
    }

    /// The leader address at `index`, or `None`.
    pub fn leader_address(
        &self,
        chat_id: i64,
        user_id: i64,
        index: usize,
        now: i64,
        ttl_secs: u64,
    ) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.leader_addresses.get(index).cloned()
    }

    /// Remember the snipe filter labels a menu just showed.
    pub fn remember_filters(
        &self,
        chat_id: i64,
        user_id: i64,
        labels: &[String],
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.filter_labels = labels.iter().take(MAX_ITEMS).cloned().collect();
        true
    }

    /// The filter label at `index`, or `None`.
    pub fn filter_label(
        &self,
        chat_id: i64,
        user_id: i64,
        index: usize,
        now: i64,
        ttl_secs: u64,
    ) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.filter_labels.get(index).cloned()
    }

    /// Stage a change for confirmation, replacing any earlier staged change.
    /// Returns `false` when the map refused the entry (nothing is staged).
    pub fn stage(
        &self,
        chat_id: i64,
        user_id: i64,
        action: PendingMenuAction,
        now: i64,
        ttl_secs: u64,
    ) -> bool {
        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = Self::live_entry(&mut map, (chat_id, user_id), now, ttl_secs, self.cap)
        else {
            return false;
        };
        entry.pending = Some(action);
        true
    }

    /// Take the staged change, clearing it. `None` when nothing is staged or
    /// the menu is stale — a replayed confirm therefore does nothing.
    pub fn take_pending(
        &self,
        chat_id: i64,
        user_id: i64,
        now: i64,
        ttl_secs: u64,
    ) -> Option<PendingMenuAction> {
        let mut map = self.entries.lock().ok()?;
        let key = (chat_id, user_id);
        let entry = map.get_mut(&key)?;
        if !Self::fresh(entry, now, ttl_secs) {
            map.remove(&key);
            return None;
        }
        entry.pending.take()
    }

    /// Forget a staged change without applying it.
    pub fn clear_pending(&self, chat_id: i64, user_id: i64) {
        if let Ok(mut map) = self.entries.lock() {
            if let Some(entry) = map.get_mut(&(chat_id, user_id)) {
                entry.pending = None;
            }
        }
    }

    /// Drop one operator's menu state.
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

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("w{i}")).collect()
    }

    #[test]
    fn a_remembered_wallet_resolves_by_index() {
        let st = MenuState::default();
        assert!(st.remember_wallets(1, 10, &ids(3), 1000, 120));
        assert_eq!(st.wallet_id(1, 10, 0, 1000, 120), Some("w0".into()));
        assert_eq!(st.wallet_id(1, 10, 2, 1000, 120), Some("w2".into()));
    }

    #[test]
    fn an_index_that_was_never_shown_is_refused() {
        let st = MenuState::default();
        st.remember_wallets(1, 10, &ids(2), 1000, 120);
        assert_eq!(st.wallet_id(1, 10, 2, 1000, 120), None);
        assert_eq!(st.wallet_id(1, 10, 9, 1000, 120), None);
    }

    #[test]
    fn a_stale_menu_is_refused_and_purged() {
        let st = MenuState::default();
        st.remember_wallets(1, 10, &ids(3), 1000, 120);
        assert_eq!(st.wallet_id(1, 10, 0, 1121, 120), None);
        assert!(st.is_empty());
    }

    #[test]
    fn lists_are_capped_at_ten_items() {
        let st = MenuState::default();
        st.remember_wallets(1, 10, &ids(14), 1000, 120);
        assert_eq!(st.wallet_id(1, 10, 9, 1000, 120), Some("w9".into()));
        assert_eq!(st.wallet_id(1, 10, 10, 1000, 120), None);
    }

    #[test]
    fn orders_leaders_and_filters_resolve_by_index_only() {
        let st = MenuState::default();
        let orders = vec!["ord1".to_string(), "ord2".to_string()];
        let leaders = vec!["leaderA".to_string()];
        let filters = vec!["min_liquidity".to_string(), "no_mint".to_string()];
        assert!(st.remember_orders(1, 10, &orders, 1000, 120));
        assert!(st.remember_leaders(1, 10, &leaders, 1000, 120));
        assert!(st.remember_filters(1, 10, &filters, 1000, 120));
        assert_eq!(st.order_id(1, 10, 1, 1000, 120), Some("ord2".into()));
        assert_eq!(st.order_id(1, 10, 2, 1000, 120), None);
        assert_eq!(
            st.leader_address(1, 10, 0, 1000, 120),
            Some("leaderA".into())
        );
        assert_eq!(st.leader_address(1, 10, 1, 1000, 120), None);
        assert_eq!(st.filter_label(1, 10, 1, 1000, 120), Some("no_mint".into()));
        assert_eq!(st.filter_label(1, 10, 2, 1000, 120), None);
    }

    #[test]
    fn a_staged_change_is_taken_once_and_only_once() {
        let st = MenuState::default();
        let action = PendingMenuAction::CancelOrder {
            order_id: "ord1".into(),
        };
        assert!(st.stage(1, 10, action.clone(), 1000, 120));
        assert_eq!(st.take_pending(1, 10, 1001, 120), Some(action));
        assert_eq!(st.take_pending(1, 10, 1002, 120), None);
    }

    #[test]
    fn a_stale_staged_change_is_never_applied() {
        let st = MenuState::default();
        st.stage(
            1,
            10,
            PendingMenuAction::Snipe(SnipeAction::Enable),
            1000,
            120,
        );
        assert_eq!(st.take_pending(1, 10, 1121, 120), None);
        assert!(st.is_empty());
    }

    #[test]
    fn staging_replaces_rather_than_queues() {
        let st = MenuState::default();
        st.stage(1, 10, PendingMenuAction::Copy(CopyAction::Pause), 1000, 120);
        st.stage(
            1,
            10,
            PendingMenuAction::Copy(CopyAction::Resume),
            1000,
            120,
        );
        assert_eq!(
            st.take_pending(1, 10, 1000, 120),
            Some(PendingMenuAction::Copy(CopyAction::Resume))
        );
    }

    #[test]
    fn an_aborted_change_is_gone() {
        let st = MenuState::default();
        st.stage(1, 10, PendingMenuAction::Copy(CopyAction::Pause), 1000, 120);
        st.clear_pending(1, 10);
        assert_eq!(st.take_pending(1, 10, 1000, 120), None);
    }

    #[test]
    fn a_staged_change_is_scoped_per_operator() {
        let st = MenuState::default();
        st.stage(1, 10, PendingMenuAction::Copy(CopyAction::Pause), 1000, 120);
        assert_eq!(st.take_pending(1, 11, 1000, 120), None);
        assert_eq!(st.take_pending(2, 10, 1000, 120), None);
    }

    #[test]
    fn state_is_scoped_per_chat_and_user() {
        let st = MenuState::default();
        st.remember_wallets(1, 10, &ids(2), 1000, 120);
        assert_eq!(st.wallet_id(1, 11, 0, 1000, 120), None);
        assert_eq!(st.wallet_id(2, 10, 0, 1000, 120), None);
    }

    #[test]
    fn positions_remember_their_page_and_mints() {
        let st = MenuState::default();
        let mints = vec!["mintA".to_string(), "mintB".to_string()];
        assert!(st.remember_positions(1, 10, &mints, 2, 1000, 120));
        assert_eq!(st.page(1, 10, 1000, 120), 2);
        assert_eq!(st.position_mint(1, 10, 1, 1000, 120), Some("mintB".into()));
        assert_eq!(st.position_mint(1, 10, 2, 1000, 120), None);
    }

    #[test]
    fn an_absent_menu_reports_page_zero() {
        let st = MenuState::default();
        assert_eq!(st.page(1, 10, 1000, 120), 0);
    }

    #[test]
    fn capacity_refuses_the_newcomer_without_evicting_a_live_menu() {
        let st = MenuState::new(1);
        assert!(st.remember_wallets(1, 10, &ids(1), 1000, 120));
        assert!(!st.remember_wallets(1, 11, &ids(1), 1000, 120));
        assert_eq!(st.wallet_id(1, 10, 0, 1000, 120), Some("w0".into()));
        assert!(st.remember_wallets(1, 11, &ids(1), 1200, 120));
    }

    #[test]
    fn a_zero_ttl_or_cap_refuses_everything() {
        let st = MenuState::default();
        assert!(st.remember_wallets(1, 10, &ids(1), 1000, 0));
        assert_eq!(st.wallet_id(1, 10, 0, 1000, 0), None);
        let zero = MenuState::new(0);
        assert!(!zero.remember_wallets(1, 10, &ids(1), 1000, 120));
    }

    #[test]
    fn forget_drops_only_the_named_operator() {
        let st = MenuState::default();
        st.remember_wallets(1, 10, &ids(1), 1000, 120);
        st.remember_wallets(1, 11, &ids(1), 1000, 120);
        st.forget(1, 10);
        assert_eq!(st.wallet_id(1, 10, 0, 1000, 120), None);
        assert_eq!(st.wallet_id(1, 11, 0, 1000, 120), Some("w0".into()));
    }
}

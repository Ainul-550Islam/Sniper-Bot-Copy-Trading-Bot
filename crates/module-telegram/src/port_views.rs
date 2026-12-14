//! Read-only view types and mutation intents for the Telegram menus
//! (Part A batch 19, entries A075/A080–A085).
//!
//! These are the shapes [`crate::trade_port::TradeCommandPort`] exchanges with
//! the menu surfaces. Three rules are enforced by construction:
//!
//! 1. **No key material, ever.** A wallet is identified by an opaque custody
//!    id, a label and a PUBLIC address. There is no field that could carry a
//!    private key, a seed phrase or a signer handle, so a menu cannot print
//!    one even by accident.
//! 2. **Integer money or pre-formatted display strings.** Balances and caps
//!    are `u64` lamports / `i64` cents; quantities, prices and PnL arrive as
//!    display strings prepared by the backend that owns the decimals. No
//!    `f64` appears in this module.
//! 3. **Unknown is not zero.** An absent balance is `None`, never `0`, so a
//!    menu cannot show a wallet as empty when the backend simply did not
//!    answer.

use crate::trade_port::TradeAction;

/// A wallet the operator may trade from. PUBLIC data only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletSummary {
    /// Opaque custody identifier used to select this wallet.
    pub id: String,
    /// Operator-facing label.
    pub label: String,
    /// Public address (base58). Never a key.
    pub address: String,
    /// Whether this is the wallet currently selected for trading.
    pub active: bool,
    /// Balance in lamports, when the backend knows it. `None` = unknown.
    pub balance_lamports: Option<u64>,
}

/// One open position, as the backend reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionSummary {
    /// Token mint (canonical base58).
    pub mint: String,
    /// Held quantity in base units, pre-formatted by the backend.
    pub quantity_display: String,
    /// Entry price, pre-formatted with its unit.
    pub entry_display: String,
    /// Unrealized PnL, pre-formatted WITH sign and unit.
    pub unrealized_display: String,
    /// When the position was opened (Unix ms), when known.
    pub opened_at_ms: Option<i64>,
}

/// One page of positions. Pagination is explicit so a menu never claims to
/// show "all" positions when it only holds a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionPage {
    /// The rows on this page, in the backend's order.
    pub items: Vec<PositionSummary>,
    /// Zero-based page index.
    pub page: u32,
    /// Requested page size (the backend may return fewer rows).
    pub page_size: u32,
    /// Total row count the backend reports.
    pub total: u64,
    /// Whether another page exists.
    pub has_more: bool,
}

/// What kind of resting order a row represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKind {
    /// A limit order.
    Limit,
    /// A DCA schedule.
    Dca,
}

impl OrderKind {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderKind::Limit => "limit",
            OrderKind::Dca => "dca",
        }
    }

    /// The i18n key for this kind.
    pub fn label_key(&self) -> &'static str {
        match self {
            OrderKind::Limit => "orders.kind_limit",
            OrderKind::Dca => "orders.kind_dca",
        }
    }
}

/// One resting limit order or DCA schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderSummary {
    /// Backend order id (opaque).
    pub id: String,
    /// Limit or DCA.
    pub kind: OrderKind,
    /// Token mint.
    pub mint: String,
    /// Buy or sell.
    pub side: TradeAction,
    /// Amount/price description, pre-formatted by the backend.
    pub amount_display: String,
    /// Backend status label (e.g. `open`, `partially_filled`).
    pub status: String,
    /// Creation time (Unix ms), when known.
    pub created_at_ms: Option<i64>,
}

/// A leader the copy module follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedLeader {
    /// Leader wallet address (public).
    pub address: String,
    /// Optional operator label.
    pub label: Option<String>,
    /// Mirror sizing as basis points of the leader's size.
    pub size_bps: u16,
}

/// Copy-trading settings as the backend reports them.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct CopySettings {
    /// Whether mirroring is paused.
    pub paused: bool,
    /// Followed leaders, in the backend's order.
    pub followed: Vec<FollowedLeader>,
    /// Per-order ceiling in lamports.
    pub max_order_lamports: u64,
    /// Rolling 24h ceiling in lamports.
    pub daily_cap_lamports: u64,
}

/// Auto-snipe settings as the backend reports them.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct SnipeSettings {
    /// Whether auto-sniping is enabled.
    pub enabled: bool,
    /// Per-order ceiling in lamports.
    pub max_order_lamports: u64,
    /// Rolling 24h ceiling in lamports.
    pub daily_cap_lamports: u64,
    /// Minimum liquidity requirement, pre-formatted (or `None` = unset).
    pub min_liquidity_display: Option<String>,
    /// Active filter labels, in the backend's order.
    pub filters: Vec<String>,
}

/// Referral programme state for one organization. Money is integer cents.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ReferralSummary {
    /// The operator's referral code.
    pub code: String,
    /// Shareable link built by the backend (never guessed here).
    pub link: String,
    /// How many referred accounts exist.
    pub referred_count: u64,
    /// Lifetime earnings in cents.
    pub earnings_cents: i64,
    /// Amount awaiting payout, in cents.
    pub pending_payout_cents: i64,
    /// Backend payout status label.
    pub payout_status: String,
}

/// A copy-settings change requested from a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyAction {
    /// Follow a leader at the given mirror sizing.
    Follow {
        /// Leader wallet address.
        leader: String,
        /// Mirror sizing in basis points.
        size_bps: u16,
    },
    /// Stop following a leader.
    Unfollow {
        /// Leader wallet address.
        leader: String,
    },
    /// Pause mirroring without unfollowing anyone.
    Pause,
    /// Resume mirroring.
    Resume,
    /// Replace the per-order and 24h ceilings.
    SetCaps {
        /// Per-order ceiling in lamports.
        max_order_lamports: u64,
        /// Rolling 24h ceiling in lamports.
        daily_cap_lamports: u64,
    },
}

/// An auto-snipe change requested from a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnipeAction {
    /// Turn auto-sniping on.
    Enable,
    /// Turn auto-sniping off.
    Disable,
    /// Replace the per-order and 24h ceilings.
    SetCaps {
        /// Per-order ceiling in lamports.
        max_order_lamports: u64,
        /// Rolling 24h ceiling in lamports.
        daily_cap_lamports: u64,
    },
    /// Replace the active filter set.
    SetFilters {
        /// Filter labels, exactly as the backend names them.
        filters: Vec<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_kind_labels_are_stable_and_distinct() {
        assert_eq!(OrderKind::Limit.as_str(), "limit");
        assert_eq!(OrderKind::Dca.as_str(), "dca");
        assert_ne!(OrderKind::Limit.label_key(), OrderKind::Dca.label_key());
    }

    #[test]
    fn an_unknown_balance_is_none_not_zero() {
        let w = WalletSummary {
            id: "w1".into(),
            label: "main".into(),
            address: "pubaddr".into(),
            active: true,
            balance_lamports: None,
        };
        assert_eq!(w.balance_lamports, None);
        // The type has no field that could hold key material.
        let fields = format!("{w:?}");
        assert!(!fields.contains("secret"));
        assert!(!fields.contains("private"));
    }

    #[test]
    fn a_position_page_carries_its_own_bounds() {
        let page = PositionPage {
            items: vec![],
            page: 2,
            page_size: 5,
            total: 12,
            has_more: false,
        };
        assert_eq!(page.page, 2);
        assert_eq!(page.page_size, 5);
        assert_eq!(page.total, 12);
        assert!(!page.has_more);
        assert!(page.items.is_empty());
    }

    #[test]
    fn mutation_intents_are_value_types_with_integer_money() {
        let a = CopyAction::SetCaps {
            max_order_lamports: 100_000_000,
            daily_cap_lamports: 500_000_000,
        };
        assert_eq!(a, a.clone());
        let b = SnipeAction::SetCaps {
            max_order_lamports: 1,
            daily_cap_lamports: 2,
        };
        assert_eq!(b, b.clone());
        assert_ne!(
            CopyAction::Pause,
            CopyAction::Resume,
            "pause and resume must be distinct intents"
        );
    }
}

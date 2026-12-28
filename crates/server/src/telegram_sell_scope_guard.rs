//! Live Telegram sell-scope contract (`docs/KNOWN-LIMITATIONS.md` #47).
//!
//! A live Telegram sell must NOT size off the wallet-wide token balance: that
//! balance can include other positions, untracked exposure or stale dust, so
//! selling it against one tracked position would misattribute proceeds and
//! inventory. Production `telegram_trade_port::sell_raw_amount` reads the real
//! on-chain token balance in live mode and passes it through
//! `live_sellable_raw`, which allows at most one raw unit of decimal-rounding
//! difference and never exceeds the tracked position quantity.
//!
//! This std-only guard pins that source contract at startup and carries the
//! tested pure policy (`percent_of`, `live_sellable_raw`, `sell_amount_raw`)
//! so a future regression cannot silently restore a wallet-wide sell.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SellScopeDecision {
    /// Wallet and tracked quantity agree within one raw unit; `min` is safe.
    TrackedOnly,
    /// Either balance is zero: nothing sellable.
    HoldNoSellableBalance,
    /// Wallet differs from tracked by more than one raw unit: refuse the
    /// wallet-wide sell instead of attributing another position's proceeds.
    HoldWalletMismatch,
}

impl SellScopeDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TrackedOnly => "tracked_only",
            Self::HoldNoSellableBalance => "hold_no_sellable_balance",
            Self::HoldWalletMismatch => "hold_wallet_mismatch",
        }
    }
}

/// `percent_bps` of `total` in `u128` so no balance can overflow the math.
/// Mirrors the production helper; exact same integer expression.
pub fn percent_of(total: u64, percent_bps: u16) -> u64 {
    ((total as u128 * percent_bps as u128) / 10_000) as u64
}

/// Classify the wallet-vs-tracked raw quantity before sizing a live sell.
pub fn classify_sell_scope(wallet_raw: u64, tracked_raw: u64) -> SellScopeDecision {
    if tracked_raw == 0 || wallet_raw == 0 {
        return SellScopeDecision::HoldNoSellableBalance;
    }
    if wallet_raw.abs_diff(tracked_raw) > 1 {
        return SellScopeDecision::HoldWalletMismatch;
    }
    SellScopeDecision::TrackedOnly
}

/// The quantity a live sell may reduce, or a typed hold reason.
pub fn live_sellable_raw(wallet_raw: u64, tracked_raw: u64) -> Result<u64, SellScopeDecision> {
    match classify_sell_scope(wallet_raw, tracked_raw) {
        SellScopeDecision::TrackedOnly => Ok(wallet_raw.min(tracked_raw)),
        other => Err(other),
    }
}

/// Size a sell in raw base units. Zero total or a percentage rounding to zero
/// is refused rather than producing a zero-amount order.
pub fn sell_amount_raw(total_raw: u64, percent_bps: u16) -> Result<u64, &'static str> {
    if total_raw == 0 {
        return Err("no_sellable_balance");
    }
    let raw = percent_of(total_raw, percent_bps);
    if raw == 0 {
        return Err("percent_rounds_to_zero");
    }
    Ok(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SellScopeViolation {
    MissingContract(&'static str),
    MissingStartupAssert,
}

impl fmt::Display for SellScopeViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "Telegram live sell-scope contract missing: {needle}")
            }
            Self::MissingStartupAssert => {
                f.write_str("Telegram live sell-scope guard is not asserted at startup")
            }
        }
    }
}

impl std::error::Error for SellScopeViolation {}

const REQUIRED_NEEDLES: [&str; 13] = [
    "async fn sell_raw_amount(",
    "if mode.is_live()",
    ".token_balance(&self.rpc, mint, &token_program)",
    "let scoped = live_sellable_raw(wallet_raw, tracked_raw, mint)?;",
    "\"telegram.sell.wallet_scope\"",
    "if total_raw == 0",
    "let raw = percent_of(total_raw, percent_bps);",
    "if raw == 0",
    "fn percent_of(total: u64, percent_bps: u16) -> u64",
    "((total as u128 * percent_bps as u128) / 10_000) as u64",
    "fn live_sellable_raw(wallet_raw: u64, tracked_raw: u64, mint: &Pubkey)",
    "wallet_raw.abs_diff(tracked_raw) > 1",
    "Ok(wallet_raw.min(tracked_raw))",
];

pub fn verify_telegram_live_sell_source(
    telegram_src: &str,
    main_src: &str,
) -> Result<(), SellScopeViolation> {
    for needle in REQUIRED_NEEDLES {
        if !telegram_src.contains(needle) {
            return Err(SellScopeViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_telegram_live_sell_source(") {
        return Err(SellScopeViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    #[test]
    fn production_live_sell_contract_passes() {
        assert_eq!(
            verify_telegram_live_sell_source(&root("telegram_trade_port.rs"), &root("main.rs")),
            Ok(())
        );
    }

    #[test]
    fn percent_math_uses_u128_and_refuses_zero() {
        assert_eq!(percent_of(1_000_000, 10_000), 1_000_000);
        assert_eq!(percent_of(1_000_000, 2_500), 250_000);
        assert_eq!(percent_of(3, 3_333), 0);
        assert_eq!(percent_of(u64::MAX, 10_000), u64::MAX);
        assert_eq!(sell_amount_raw(1_000_000, 2_500), Ok(250_000));
        assert_eq!(sell_amount_raw(0, 10_000), Err("no_sellable_balance"));
        assert_eq!(sell_amount_raw(3, 3_333), Err("percent_rounds_to_zero"));
    }

    #[test]
    fn live_sell_caps_at_tracked_and_tolerates_one_raw_unit() {
        assert_eq!(live_sellable_raw(1_000_000, 1_000_000), Ok(1_000_000));
        assert_eq!(live_sellable_raw(1_000_001, 1_000_000), Ok(1_000_000));
        assert_eq!(live_sellable_raw(999_999, 1_000_000), Ok(999_999));
        assert_eq!(
            classify_sell_scope(2_000_000, 1_000_000),
            SellScopeDecision::HoldWalletMismatch
        );
        assert_eq!(
            live_sellable_raw(2_000_000, 1_000_000),
            Err(SellScopeDecision::HoldWalletMismatch)
        );
        assert_eq!(
            live_sellable_raw(1_000_000, 2_000_000),
            Err(SellScopeDecision::HoldWalletMismatch)
        );
        assert_eq!(
            live_sellable_raw(0, 1_000_000),
            Err(SellScopeDecision::HoldNoSellableBalance)
        );
        assert_eq!(
            live_sellable_raw(1_000_000, 0),
            Err(SellScopeDecision::HoldNoSellableBalance)
        );
    }

    #[test]
    fn removing_the_on_chain_balance_read_fails_closed() {
        let bad = root("telegram_trade_port.rs").replace(
            ".token_balance(&self.rpc, mint, &token_program)",
            "tracked_raw",
        );
        assert_eq!(
            verify_telegram_live_sell_source(&bad, &root("main.rs")),
            Err(SellScopeViolation::MissingContract(
                ".token_balance(&self.rpc, mint, &token_program)"
            ))
        );
    }

    #[test]
    fn widening_the_mismatch_tolerance_fails_closed() {
        let bad = root("telegram_trade_port.rs").replace(
            "wallet_raw.abs_diff(tracked_raw) > 1",
            "wallet_raw.abs_diff(tracked_raw) >= tracked_raw",
        );
        assert_eq!(
            verify_telegram_live_sell_source(&bad, &root("main.rs")),
            Err(SellScopeViolation::MissingContract(
                "wallet_raw.abs_diff(tracked_raw) > 1"
            ))
        );
    }

    #[test]
    fn removing_zero_refusal_or_startup_assert_fails_closed() {
        let bad_src = root("telegram_trade_port.rs").replace("if raw == 0", "if false");
        assert_eq!(
            verify_telegram_live_sell_source(&bad_src, &root("main.rs")),
            Err(SellScopeViolation::MissingContract("if raw == 0"))
        );
        let bad_main = root("main.rs").replace("verify_telegram_live_sell_source(", "");
        assert_eq!(
            verify_telegram_live_sell_source(&root("telegram_trade_port.rs"), &bad_main),
            Err(SellScopeViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violation_messages_are_actionable() {
        assert!(SellScopeViolation::MissingContract("x")
            .to_string()
            .contains("sell-scope"));
        assert!(SellScopeViolation::MissingStartupAssert
            .to_string()
            .contains("startup"));
        for d in [
            SellScopeDecision::TrackedOnly,
            SellScopeDecision::HoldNoSellableBalance,
            SellScopeDecision::HoldWalletMismatch,
        ] {
            assert!(!d.as_str().is_empty());
        }
    }
}

//! Pure, honest projection of an open position into a Telegram panel card.
//!
//! Closes the position half of `docs/KNOWN-LIMITATIONS.md` #50 without
//! inventing any figure. The panel previously printed `Position: unknown`
//! because `PanelDataSource::position` used its default `Ok(None)`; this
//! projection turns a real, fresh `AppState` position into the display strings
//! that `module_telegram::panel::token_card` expects.
//!
//! Honesty rules (every one is covered by a unit test):
//!
//! * Only an open/closing position with `qty > 0` and a matching `symbol`
//!   produces a card section. A closed, stopped-out, failed, or other-mint
//!   position returns `None` ("unknown"), never "flat".
//! * `avg_entry` and `last_mark` must be finite and strictly positive; no
//!   zero, NaN, or infinity is ever formatted into money.
//! * Unrealized PnL is `(last_mark - avg_entry) * qty` in quote units and
//!   ALWAYS carries an explicit `+` or `-` sign plus the quote symbol. If any
//!   input is unusable, the field is `None` rather than a guessed number.
//! * A position whose last update is older than `max_age_ms` returns `None`
//!   ("unknown"): a stale mark is not current evidence. `max_age_ms <= 0`
//!   disables the position block entirely (mint-only cards).
//! * The panel displays a past observation; it does not authorize a trade.
//!
//! This module deliberately uses only `std` so its arithmetic, formatting, and
//! freshness logic can be compiled and tested standalone without the full
//! workspace dependency graph. Wiring to `bot_core::models::Position` and
//! `AppState` lives in `crate::telegram_panel_source::StatePanelSource`.

/// Minimal primitive snapshot of a core `Position`, free of chrono / bot-core
/// types so the projection stays deterministic and I/O-free.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionSnapshot {
    /// Position status: `"open"` or `"closing"` are live; everything else is
    /// not an open position.
    pub status: &'static str,
    /// Core `Position.symbol` (Solana mint or Polymarket token id).
    pub symbol: String,
    /// Held quantity in base units.
    pub qty: f64,
    /// Volume-weighted average entry price in quote units.
    pub avg_entry: f64,
    /// Last observed mark price in quote units.
    pub last_mark: f64,
    /// Quote symbol for display (e.g. `"SOL"`, `"USDC"`).
    pub quote_symbol: String,
    /// Opening time in Unix milliseconds.
    pub opened_at_ms: i64,
    /// Last update time in Unix milliseconds (mark freshness anchor).
    pub updated_at_ms: i64,
}

/// Display strings produced for `module_telegram::panel::token_card::PanelPosition`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelPositionFigures {
    /// Held quantity in base units, pre-formatted.
    pub quantity: Option<String>,
    /// Entry price with quote unit.
    pub entry: Option<String>,
    /// Unrealized PnL with explicit sign and quote unit.
    pub unrealized: Option<String>,
    /// Opening time in Unix milliseconds.
    pub opened_at_ms: Option<i64>,
}

/// Project one position snapshot for `mint` at `now_ms` under a hard freshness
/// bound. Returns `None` whenever the truth is unknown or stale.
pub fn position_to_panel(
    p: &PositionSnapshot,
    mint: &str,
    now_ms: i64,
    max_age_ms: i64,
) -> Option<PanelPositionFigures> {
    if max_age_ms <= 0 || mint.trim().is_empty() || p.symbol != mint {
        return None;
    }
    if !matches!(p.status, "open" | "closing") {
        return None;
    }
    if !is_positive_finite(p.qty) || !is_positive_finite(p.avg_entry) {
        return None;
    }
    if p.updated_at_ms <= 0 || now_ms.saturating_sub(p.updated_at_ms) > max_age_ms {
        return None;
    }

    let quantity = Some(format_decimal(p.qty, 6));
    let entry = Some(format!(
        "{} {}",
        format_decimal(p.avg_entry, 6),
        p.quote_symbol
    ));
    let unrealized = if is_positive_finite(p.last_mark) {
        let delta = (p.last_mark - p.avg_entry) * p.qty;
        if delta.is_finite() {
            let sign = if delta < 0.0 { "-" } else { "+" };
            Some(format!(
                "{}{} {}",
                sign,
                format_decimal(delta.abs(), 6),
                p.quote_symbol
            ))
        } else {
            None
        }
    } else {
        None
    };

    let opened_at_ms = if p.opened_at_ms > 0 {
        Some(p.opened_at_ms)
    } else {
        None
    };

    Some(PanelPositionFigures {
        quantity,
        entry,
        unrealized,
        opened_at_ms,
    })
}

fn is_positive_finite(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

/// Fixed-point display with trailing zeros trimmed, no scientific notation.
fn format_decimal(v: f64, max_decimals: usize) -> String {
    let scale_u64 = 10u64.pow(max_decimals as u32);
    let scaled = (v * scale_u64 as f64).round() as i64;
    let sign = if scaled < 0 { "-" } else { "" };
    let abs = scaled.unsigned_abs();
    let int_part = abs / scale_u64;
    let frac = abs % scale_u64;
    if frac == 0 {
        return format!("{sign}{int_part}");
    }
    let mut frac_s = frac.to_string();
    while frac_s.len() < max_decimals {
        frac_s.insert(0, '0');
    }
    while frac_s.ends_with('0') {
        frac_s.pop();
    }
    format!("{sign}{int_part}.{frac_s}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> PositionSnapshot {
        PositionSnapshot {
            status: "open",
            symbol: "So11111111111111111111111111111111111111112".into(),
            qty: 2.5,
            avg_entry: 10.0,
            last_mark: 12.0,
            quote_symbol: "USDC".into(),
            opened_at_ms: 1_000,
            updated_at_ms: 4_000,
        }
    }

    #[test]
    fn fresh_open_position_projects_exact_figures_with_signed_pnl() {
        let p = snapshot();
        let m = position_to_panel(&p, &p.symbol, 5_000, 60_000).expect("fresh open position");
        assert_eq!(m.quantity.as_deref(), Some("2.5"));
        assert_eq!(m.entry.as_deref(), Some("10 USDC"));
        assert_eq!(m.unrealized.as_deref(), Some("+5 USDC"));
        assert_eq!(m.opened_at_ms, Some(1_000));
    }

    #[test]
    fn negative_pnl_carries_explicit_minus_sign() {
        let mut p = snapshot();
        p.last_mark = 8.0;
        let m = position_to_panel(&p, &p.symbol, 5_000, 60_000).expect("fresh");
        assert_eq!(m.unrealized.as_deref(), Some("-5 USDC"));
    }

    #[test]
    fn zero_age_bound_disables_position_block() {
        let p = snapshot();
        assert!(position_to_panel(&p, &p.symbol, 5_000, 0).is_none());
    }

    #[test]
    fn stale_mark_is_unknown_not_flat() {
        let p = snapshot();
        assert!(position_to_panel(&p, &p.symbol, p.updated_at_ms + 60_001, 60_000).is_none());
        assert!(position_to_panel(&p, &p.symbol, p.updated_at_ms + 60_000, 60_000).is_some());
    }

    #[test]
    fn terminal_or_foreign_mint_position_is_refused() {
        let p = snapshot();
        assert!(position_to_panel(&p, "other-mint", 5_000, 60_000).is_none());
        for status in ["closed", "stopped_out", "failed", "unknown"] {
            let mut q = p.clone();
            q.status = status;
            assert!(position_to_panel(&q, &p.symbol, 5_000, 60_000).is_none());
        }
    }

    #[test]
    fn non_finite_or_zero_inputs_are_refused() {
        let p = snapshot();
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut q = p.clone();
            q.qty = bad;
            assert!(position_to_panel(&q, &p.symbol, 5_000, 60_000).is_none());
            let mut q = p.clone();
            q.avg_entry = bad;
            assert!(position_to_panel(&q, &p.symbol, 5_000, 60_000).is_none());
        }
    }

    #[test]
    fn unusable_mark_hides_pnl_but_keeps_quantity_and_entry() {
        let p = snapshot();
        let mut q = p.clone();
        q.last_mark = f64::NAN;
        let m = position_to_panel(&q, &p.symbol, 5_000, 60_000).expect("position still known");
        assert!(m.unrealized.is_none());
        assert_eq!(m.quantity.as_deref(), Some("2.5"));
        assert_eq!(m.entry.as_deref(), Some("10 USDC"));
    }

    #[test]
    fn decimal_formatting_trims_zeros_and_never_uses_scientific_notation() {
        assert_eq!(format_decimal(1.0, 6), "1");
        assert_eq!(format_decimal(0.000001, 6), "0.000001");
        assert_eq!(format_decimal(1234.500000, 6), "1234.5");
        assert_eq!(format_decimal(0.0000000001, 6), "0");
    }

    #[test]
    fn closing_position_still_reports_while_update_fresh() {
        let mut p = snapshot();
        p.status = "closing";
        assert!(position_to_panel(&p, &p.symbol, 5_000, 60_000).is_some());
    }
}

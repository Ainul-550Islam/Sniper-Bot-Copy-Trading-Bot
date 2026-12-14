//! Token card (Part A batch 7, extended by entry A088) — a read-only card for
//! a pasted mint, with optional position and gate summaries.
//!
//! The panel is a RENDERER, not a data source and not a money path:
//!
//! * it validates the mint (32-byte base58, canonical re-encode — the same
//!   rule as `commands::parse`);
//! * market figures are supplied by the caller as already-formatted display
//!   strings ([`PanelMarket`]). The panel NEVER fetches, NEVER computes and
//!   NEVER invents a number. When no data is supplied it says so plainly;
//! * trading stays on the consent-gated console (`/buy`, `/sell`, `/confirm`).
//!   The panel only reminds the operator of that path — it adds no new one.
//!
//! `panel_compact` (a user setting) shortens the card; it never hides the
//! "market data unavailable" honesty notice.

use async_trait::async_trait;

use crate::i18n::{I18n, Locale};

/// Optional, caller-supplied market figures for the card. Every field is a
/// pre-formatted display string (or a count); the panel renders what it is
/// given and nothing else. `None` fields are omitted, never zero-filled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelMarket {
    /// Display price (e.g. "0.0000012 SOL"), prepared by the caller.
    pub price: Option<String>,
    /// Exact integer close price in quote MICROS per whole base token, when
    /// the source is an integer OHLC candle. Rendered with an explicit unit
    /// so no quote asset is assumed.
    pub price_micros: Option<i64>,
    /// Display liquidity (e.g. "12.5 SOL"), prepared by the caller.
    pub liquidity: Option<String>,
    /// Holder count, when known.
    pub holders: Option<u64>,
    /// Provenance label of the market figures (the tape/provider). Never
    /// defaulted; shown so the operator knows where a number came from.
    pub source: Option<String>,
    /// When the underlying observation was made (Unix ms). Rendered as an
    /// explicit timestamp so a stale card cannot pass as current.
    pub as_of_ms: Option<i64>,
}

impl PanelMarket {
    /// True when no figure at all is present.
    pub fn is_empty(&self) -> bool {
        self.price.is_none()
            && self.price_micros.is_none()
            && self.liquidity.is_none()
            && self.holders.is_none()
    }
}

/// Why a panel data source could not answer. The UX shows the same honest
/// "market data unavailable" notice; it never invents a figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelDataError {
    /// The backend is unreachable or refused the read.
    Unavailable,
}

/// A read-only market-data source for the token panel. Implementations must
/// return only observations they actually hold, with provenance and age; a
/// miss is `Ok(None)`, a backend failure is `Err`. The panel never fetches,
/// computes, or guesses on its own.
#[async_trait]
pub trait PanelDataSource: Send + Sync {
    /// Look up one mint. `now_ms` lets the source enforce its own freshness
    /// bound and return `Ok(None)` for stale data rather than a old price.
    async fn market(&self, mint: &str, now_ms: i64) -> Result<Option<PanelMarket>, PanelDataError>;

    /// The caller's open-position summary for this mint, when it holds one.
    /// The default returns `Ok(None)` — "unknown", never "flat" — so an
    /// implementor that has no position view does not have to fake one.
    async fn position(
        &self,
        _mint: &str,
        _now_ms: i64,
    ) -> Result<Option<PanelPosition>, PanelDataError> {
        Ok(None)
    }

    /// The caller's pre-trade gate observations for this mint, when it holds
    /// them. The default returns `Ok(None)` — "unknown", never "clear".
    async fn gates(&self, _mint: &str, _now_ms: i64) -> Result<Option<PanelGates>, PanelDataError> {
        Ok(None)
    }
}

/// Validate a Solana mint: base58-decodes to exactly 32 bytes AND re-encodes
/// to the same string (canonical — rejects non-canonical leading-zero forms).
pub fn valid_mint(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    match bs58::decode(s).into_vec() {
        Ok(bytes) if bytes.len() == 32 => bs58::encode(bytes).into_string() == s,
        _ => false,
    }
}

/// One read-only gate observation supplied by the caller. The panel shows
/// what it was told; it never evaluates a gate itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateCheck {
    /// Human-readable gate name, prepared by the caller.
    pub label: String,
    /// Whether the gate passed at observation time.
    pub passed: bool,
}

/// A caller-supplied summary of the pre-trade gates (Part A, entry A088).
///
/// This is a DISPLAY of a past observation, not an authorization. The
/// consent-gated console re-runs risk at confirmation time; a "clear" summary
/// here never grants permission to trade.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelGates {
    /// The observations, in the caller's order.
    pub checks: Vec<GateCheck>,
    /// Where the observations came from (engine/policy label).
    pub source: Option<String>,
    /// When they were made (Unix ms).
    pub as_of_ms: Option<i64>,
}

/// The displayed verdict of a gate summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateVerdict {
    /// No observation was supplied — we do not know.
    Unknown,
    /// Every supplied check passed.
    Clear,
    /// At least one supplied check failed.
    Blocked,
}

impl PanelGates {
    /// True when nothing was observed.
    pub fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    /// How many supplied checks failed.
    pub fn blocked_count(&self) -> usize {
        self.checks.iter().filter(|c| !c.passed).count()
    }

    /// The verdict. An empty summary is `Unknown`, never `Clear`.
    pub fn verdict(&self) -> GateVerdict {
        if self.checks.is_empty() {
            GateVerdict::Unknown
        } else if self.blocked_count() > 0 {
            GateVerdict::Blocked
        } else {
            GateVerdict::Clear
        }
    }
}

/// A caller-supplied open-position summary (Part A, entry A088). Every figure
/// is a pre-formatted display string; the panel does no arithmetic and holds
/// no floating-point money.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelPosition {
    /// Held quantity in base units, pre-formatted by the caller.
    pub quantity: Option<String>,
    /// Entry price, pre-formatted with its unit.
    pub entry: Option<String>,
    /// Unrealized PnL, pre-formatted WITH its sign and unit.
    pub unrealized: Option<String>,
    /// When the position was opened (Unix ms).
    pub opened_at_ms: Option<i64>,
}

impl PanelPosition {
    /// True when no position figure is present.
    pub fn is_empty(&self) -> bool {
        self.quantity.is_none()
            && self.entry.is_none()
            && self.unrealized.is_none()
            && self.opened_at_ms.is_none()
    }
}

/// The optional extra card blocks, grouped so the renderer keeps a small
/// signature (position and gate summaries are supplied together or not at all).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardSections {
    /// Open-position summary, when the caller holds one.
    pub position: Option<PanelPosition>,
    /// Pre-trade gate observations, when the caller holds them.
    pub gates: Option<PanelGates>,
}

fn push_market(lines: &mut Vec<String>, i18n: &I18n, locale: Locale, market: Option<&PanelMarket>) {
    match market.filter(|m| !m.is_empty()) {
        Some(m) => {
            if let Some(price) = &m.price {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.price"), price));
            }
            if let Some(micros) = m.price_micros {
                lines.push(format!(
                    "{}: {} {}",
                    i18n.t(locale, "panel.price"),
                    micros,
                    i18n.t(locale, "panel.price_unit")
                ));
            }
            if let Some(liq) = &m.liquidity {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.liquidity"), liq));
            }
            if let Some(holders) = m.holders {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.holders"), holders));
            }
            if let Some(source) = &m.source {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.source"), source));
            }
            if let Some(as_of_ms) = m.as_of_ms {
                if let Some(ts) = chrono::DateTime::from_timestamp_millis(as_of_ms) {
                    lines.push(format!(
                        "{}: {}",
                        i18n.t(locale, "panel.as_of"),
                        ts.to_rfc3339()
                    ));
                }
            }
        }
        None => lines.push(i18n.t(locale, "panel.market_unavailable").to_string()),
    }
}

fn push_position(
    lines: &mut Vec<String>,
    i18n: &I18n,
    locale: Locale,
    position: Option<&PanelPosition>,
) {
    match position.filter(|p| !p.is_empty()) {
        Some(p) => {
            lines.push(i18n.t(locale, "panel.position").to_string());
            if let Some(q) = &p.quantity {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.position_qty"), q));
            }
            if let Some(e) = &p.entry {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.position_entry"), e));
            }
            if let Some(u) = &p.unrealized {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.position_pnl"), u));
            }
            if let Some(ms) = p.opened_at_ms {
                if let Some(ts) = chrono::DateTime::from_timestamp_millis(ms) {
                    lines.push(format!(
                        "{}: {}",
                        i18n.t(locale, "panel.position_opened"),
                        ts.to_rfc3339()
                    ));
                }
            }
        }
        // Silence would read as "flat". We do not know, so we say so.
        None => lines.push(i18n.t(locale, "panel.position_unknown").to_string()),
    }
}

fn push_gates(lines: &mut Vec<String>, i18n: &I18n, locale: Locale, gates: Option<&PanelGates>) {
    let gates = gates.filter(|g| !g.is_empty());
    match gates {
        Some(g) => {
            lines.push(i18n.t(locale, "panel.gates").to_string());
            for check in &g.checks {
                let mark = if check.passed { "\u{2714}" } else { "\u{2716}" };
                lines.push(format!("{mark} {}", check.label));
            }
            let verdict_key = match g.verdict() {
                GateVerdict::Clear => "panel.gates_clear",
                GateVerdict::Blocked => "panel.gates_blocked",
                GateVerdict::Unknown => "panel.gates_unknown",
            };
            lines.push(format!(
                "{}: {}",
                i18n.t(locale, "panel.gates_verdict"),
                i18n.t(locale, verdict_key)
            ));
            if let Some(source) = &g.source {
                lines.push(format!("{}: {}", i18n.t(locale, "panel.source"), source));
            }
            if let Some(ms) = g.as_of_ms {
                if let Some(ts) = chrono::DateTime::from_timestamp_millis(ms) {
                    lines.push(format!(
                        "{}: {}",
                        i18n.t(locale, "panel.as_of"),
                        ts.to_rfc3339()
                    ));
                }
            }
            // A displayed summary is never an authorization.
            lines.push(i18n.t(locale, "panel.gates_note").to_string());
        }
        None => lines.push(i18n.t(locale, "panel.gates_unknown").to_string()),
    }
}

/// Render the token card without position or gate sections. Kept as the
/// batch-7 entry point so existing callers behave exactly as before.
pub fn render_panel(
    i18n: &I18n,
    locale: Locale,
    mint: &str,
    market: Option<&PanelMarket>,
    compact: bool,
) -> String {
    render_token_card(i18n, locale, mint, market, None, compact)
}

/// Render the full token card (Part A, entry A088).
///
/// `market = None` (or all-`None` fields) shows the honesty notice instead of
/// invented figures. Supplying `sections` adds the position and gate blocks;
/// when a block is absent the card says "unknown" rather than implying flat or
/// clear. `compact` shortens the card but never hides an honesty notice.
pub fn render_token_card(
    i18n: &I18n,
    locale: Locale,
    mint: &str,
    market: Option<&PanelMarket>,
    sections: Option<&CardSections>,
    compact: bool,
) -> String {
    if !valid_mint(mint) {
        return i18n.t(locale, "panel.invalid_mint").to_string();
    }
    let mut lines: Vec<String> = Vec::new();
    lines.push(i18n.t(locale, "panel.title").to_string());
    lines.push(format!("{}: {}", i18n.t(locale, "panel.mint"), mint.trim()));
    push_market(&mut lines, i18n, locale, market);
    if let Some(sections) = sections {
        push_position(&mut lines, i18n, locale, sections.position.as_ref());
        push_gates(&mut lines, i18n, locale, sections.gates.as_ref());
    }
    if !compact {
        lines.push(i18n.t(locale, "panel.trade_hint").to_string());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mint() -> String {
        // A canonical 32-byte base58 address (all 0x02 bytes).
        bs58::encode([2u8; 32]).into_string()
    }

    #[test]
    fn mint_validation_is_canonical_32_bytes() {
        assert!(valid_mint(&mint()));
        assert!(!valid_mint(""));
        assert!(!valid_mint("not-a-mint"));
        assert!(!valid_mint(&bs58::encode([2u8; 31]).into_string())); // 31 bytes
        assert!(!valid_mint(&bs58::encode([2u8; 33]).into_string())); // 33 bytes
                                                                      // Non-canonical: a leading '1' (zero) prefix changes the byte length.
        assert!(!valid_mint(&format!("1{}", mint())));
    }

    #[test]
    fn no_market_data_shows_the_honesty_notice_not_zeros() {
        let i18n = I18n::load();
        let card = render_panel(&i18n, Locale::En, &mint(), None, false);
        assert!(card.contains(&mint()));
        assert!(card.contains("Market data unavailable"));
        assert!(!card.contains("Price:"));
        // An all-None market is the same as no market.
        let empty = render_panel(
            &i18n,
            Locale::En,
            &mint(),
            Some(&PanelMarket::default()),
            false,
        );
        assert!(empty.contains("Market data unavailable"));
    }

    #[test]
    fn supplied_figures_render_and_missing_ones_are_omitted() {
        let i18n = I18n::load();
        let market = PanelMarket {
            price: Some("0.0000012 SOL".into()),
            liquidity: None,
            holders: Some(42),
            ..PanelMarket::default()
        };
        let card = render_panel(&i18n, Locale::En, &mint(), Some(&market), false);
        assert!(card.contains("Price: 0.0000012 SOL"));
        assert!(card.contains("Holders: 42"));
        assert!(!card.contains("Liquidity:"));
        assert!(!card.contains("Market data unavailable"));
    }

    #[test]
    fn compact_omits_the_trade_hint_but_keeps_the_honesty_notice() {
        let i18n = I18n::load();
        let full = render_panel(&i18n, Locale::En, &mint(), None, false);
        let compact = render_panel(&i18n, Locale::En, &mint(), None, true);
        assert!(full.contains("/buy"));
        assert!(!compact.contains("/buy"));
        assert!(compact.contains("Market data unavailable"));
        assert!(compact.len() < full.len());
    }

    #[test]
    fn an_invalid_mint_renders_the_refusal() {
        let i18n = I18n::load();
        let card = render_panel(&i18n, Locale::Bn, "garbage", None, false);
        assert_eq!(card, i18n.t(Locale::Bn, "panel.invalid_mint"));
    }

    #[test]
    fn the_panel_localizes_to_bengali() {
        let i18n = I18n::load();
        let card = render_panel(&i18n, Locale::Bn, &mint(), None, false);
        assert!(card.contains(i18n.t(Locale::Bn, "panel.title")));
        assert!(card.contains(i18n.t(Locale::Bn, "panel.market_unavailable")));
    }
}

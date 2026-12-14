//! Token panel (Part A, entries A086–A089) — paste intake, card, presets.
//!
//! The panel is a READ-ONLY surface assembled from four pure pieces:
//!
//! * [`paste_ca`] turns a pasted mint or URL into a canonical mint or a typed
//!   refusal (DexScreener pair URLs are detected and refused, never treated as
//!   a mint);
//! * [`token_card`] renders market figures, an optional position summary and
//!   an optional gate summary — all caller-supplied, never fetched, computed
//!   or invented here;
//! * [`keyboards`] builds the buy/sell preset buttons. A tap resolves to
//!   console command TEXT, so money still moves only through the consent gate
//!   and the signed `sc`/`sx` confirmation protocol;
//! * [`context`] remembers which mint is on screen per `(chat, user)` with a
//!   TTL, because Telegram's 64-byte `callback_data` cap cannot carry a mint.
//!
//! [`PanelView`] is the orchestration: it composes those pieces into one reply
//! (text + optional keyboard) and is the single place that decides when
//! presets are offered. It performs no I/O — the caller supplies the market,
//! position and gate observations it actually holds.

pub mod context;
pub mod keyboards;
pub mod paste_ca;
pub mod token_card;

pub use context::PanelContext;
pub use keyboards::{
    buy_command, panel_keyboard, percent_label, sell_command, sol_label, BuyPreset, SellPreset,
    BPS_ALL, BUY_PRESETS, LAMPORTS_PER_SOL, SELL_PRESETS,
};
pub use paste_ca::{looks_like_token_paste, parse_paste, PasteRefusal, PasteSource, PastedCa};
pub use token_card::{
    render_panel, render_token_card, valid_mint, CardSections, GateCheck, GateVerdict, PanelGates,
    PanelPosition,
};
// The batch-7 names stay at `crate::panel::*` so existing callers are unchanged.
pub use token_card::{PanelDataError, PanelDataSource, PanelMarket};

use crate::i18n::{I18n, Locale};
use crate::ux_callback::UxSigner;

/// One rendered panel: the card text and, when allowed, the preset keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelView {
    /// The card text to send.
    pub text: String,
    /// `reply_markup` JSON, or `None` when presets are not offered.
    pub keyboard: Option<String>,
    /// The mint the card is about, when the paste was accepted.
    pub mint: Option<String>,
    /// Whether the mint was remembered for later preset taps. `false` means
    /// the card is shown WITHOUT presets (context full or not canonical).
    pub remembered: bool,
}

/// What the caller knows about a token, gathered before rendering. Every
/// field is an observation the caller already holds; nothing is fetched here.
#[derive(Debug, Clone, Default)]
pub struct PanelObservations {
    /// Market figures, with provenance and age.
    pub market: Option<PanelMarket>,
    /// Open-position summary.
    pub position: Option<PanelPosition>,
    /// Pre-trade gate observations.
    pub gates: Option<PanelGates>,
}

/// Everything one panel render needs, grouped so the composer keeps a small
/// signature. Lifetimes are borrowed: the composer owns nothing and does no
/// I/O.
pub struct PanelRequest<'a> {
    /// Localization catalogs.
    pub i18n: &'a I18n,
    /// The operator's locale.
    pub locale: Locale,
    /// The UX callback signer (shared secret across replicas).
    pub signer: &'a UxSigner,
    /// Per-user panel context.
    pub context: &'a PanelContext,
    /// Chat the card is sent to.
    pub chat_id: i64,
    /// Operator the card belongs to.
    pub user_id: i64,
    /// The canonical mint to render.
    pub mint: &'a str,
    /// Observations the caller actually holds.
    pub observations: &'a PanelObservations,
    /// The operator's compact-card preference.
    pub compact: bool,
    /// Whether preset buttons may be offered at all.
    pub presets_enabled: bool,
    /// Now, in unix seconds.
    pub now: i64,
    /// Callback TTL in seconds (also the context TTL).
    pub ttl_secs: u64,
}

/// Compose a panel reply.
///
/// `presets_enabled` is the caller's policy decision (config + role); when it
/// is `false` no keyboard is produced and no context is remembered. When it is
/// `true` but the context map refuses the entry, the card is still shown — the
/// operator simply has to type the console command instead of tapping.
pub fn compose_panel(req: &PanelRequest<'_>) -> PanelView {
    let sections = CardSections {
        position: req.observations.position.clone(),
        gates: req.observations.gates.clone(),
    };
    let text = render_token_card(
        req.i18n,
        req.locale,
        req.mint,
        req.observations.market.as_ref(),
        Some(&sections),
        req.compact,
    );
    let mint_ok = valid_mint(req.mint);
    if !req.presets_enabled || !mint_ok {
        return PanelView {
            text,
            keyboard: None,
            mint: if mint_ok {
                Some(req.mint.trim().to_string())
            } else {
                None
            },
            remembered: false,
        };
    }
    let remembered =
        req.context
            .remember(req.chat_id, req.user_id, req.mint, req.now, req.ttl_secs);
    let keyboard = if remembered {
        Some(panel_keyboard(req.signer, req.i18n, req.locale, req.now))
    } else {
        None
    };
    PanelView {
        text,
        keyboard,
        mint: Some(req.mint.trim().to_string()),
        remembered,
    }
}

/// Resolve a preset tap into the console command the operator must send.
///
/// Returns the command text, or a refusal key when there is no fresh context.
/// This function CANNOT execute anything: it returns a string.
pub fn resolve_preset(
    context: &PanelContext,
    chat_id: i64,
    user_id: i64,
    action: crate::ux_callback::UxAction,
    now: i64,
    ttl_secs: u64,
) -> Result<String, &'static str> {
    use crate::ux_callback::UxAction;
    let mint = context
        .recall(chat_id, user_id, now, ttl_secs)
        .ok_or("panel.context_missing")?;
    let buy = BUY_PRESETS.iter().find(|p| p.action == action);
    if let Some(p) = buy {
        return Ok(buy_command(&mint, p.lamports));
    }
    let sell = SELL_PRESETS.iter().find(|p| p.action == action);
    if let Some(p) = sell {
        return Ok(sell_command(&mint, p.percent_bps));
    }
    match action {
        UxAction::BuyCustom => Ok(format!("/buy {mint} <SOL>")),
        UxAction::SellCustom => Ok(format!("/sell {mint} <PERCENT>")),
        _ => Err("panel.not_a_preset"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ux_callback::UxAction;

    fn mint() -> String {
        bs58::encode([2u8; 32]).into_string()
    }
    fn signer() -> UxSigner {
        UxSigner::from_bytes([9u8; 32])
    }

    fn compose(ctx: &PanelContext, presets: bool, now: i64) -> PanelView {
        compose_panel(&PanelRequest {
            i18n: &I18n::load(),
            locale: Locale::En,
            signer: &signer(),
            context: ctx,
            chat_id: 1,
            user_id: 10,
            mint: &mint(),
            observations: &PanelObservations::default(),
            compact: false,
            presets_enabled: presets,
            now,
            ttl_secs: 120,
        })
    }

    #[test]
    fn presets_are_offered_only_when_enabled_and_remembered() {
        let ctx = PanelContext::default();
        let off = compose(&ctx, false, 1000);
        assert!(off.keyboard.is_none());
        assert!(!off.remembered);
        assert!(ctx.is_empty(), "disabled presets must not store context");
        let on = compose(&ctx, true, 1000);
        assert!(on.keyboard.is_some());
        assert!(on.remembered);
        assert_eq!(on.mint, Some(mint()));
    }

    #[test]
    fn a_full_context_still_shows_the_card_but_without_buttons() {
        let ctx = PanelContext::new(1);
        assert!(ctx.remember(99, 99, &mint(), 1000, 120));
        let view = compose(&ctx, true, 1000);
        assert!(view.text.contains(&mint()));
        assert!(view.keyboard.is_none());
        assert!(!view.remembered);
    }

    #[test]
    fn a_card_without_observations_says_unknown_not_flat_or_clear() {
        let ctx = PanelContext::default();
        let view = compose(&ctx, false, 1000);
        assert!(view.text.contains("Market data unavailable"));
        assert!(view.text.contains("Position: unknown"));
        assert!(view.text.contains("Gates: unknown"));
        assert!(!view.text.contains("clear"));
    }

    #[test]
    fn a_preset_tap_resolves_to_console_text_not_an_order() {
        let ctx = PanelContext::default();
        compose(&ctx, true, 1000);
        let cmd = resolve_preset(&ctx, 1, 10, UxAction::BuyTenth, 1000, 120).unwrap();
        assert_eq!(cmd, format!("/buy {} 0.1", mint()));
        let sell = resolve_preset(&ctx, 1, 10, UxAction::SellAll, 1000, 120).unwrap();
        assert_eq!(sell, format!("/sell {} 100", mint()));
        let custom = resolve_preset(&ctx, 1, 10, UxAction::BuyCustom, 1000, 120).unwrap();
        assert!(custom.starts_with("/buy "));
        assert!(custom.contains("<SOL>"));
    }

    #[test]
    fn a_tap_without_fresh_context_is_refused() {
        let ctx = PanelContext::default();
        assert_eq!(
            resolve_preset(&ctx, 1, 10, UxAction::BuyOne, 1000, 120).unwrap_err(),
            "panel.context_missing"
        );
        compose(&ctx, true, 1000);
        assert_eq!(
            resolve_preset(&ctx, 1, 10, UxAction::BuyOne, 1200, 120).unwrap_err(),
            "panel.context_missing"
        );
    }

    #[test]
    fn a_non_preset_action_is_refused_by_the_resolver() {
        let ctx = PanelContext::default();
        compose(&ctx, true, 1000);
        assert_eq!(
            resolve_preset(&ctx, 1, 10, UxAction::MainMenu, 1000, 120).unwrap_err(),
            "panel.not_a_preset"
        );
    }

    #[test]
    fn another_operator_cannot_use_someone_elses_context() {
        let ctx = PanelContext::default();
        compose(&ctx, true, 1000);
        assert_eq!(
            resolve_preset(&ctx, 1, 11, UxAction::BuyOne, 1000, 120).unwrap_err(),
            "panel.context_missing"
        );
        assert_eq!(
            resolve_preset(&ctx, 2, 10, UxAction::BuyOne, 1000, 120).unwrap_err(),
            "panel.context_missing"
        );
    }

    #[test]
    fn an_invalid_mint_never_produces_a_keyboard() {
        let ctx = PanelContext::default();
        let view = compose_panel(&PanelRequest {
            i18n: &I18n::load(),
            locale: Locale::En,
            signer: &signer(),
            context: &ctx,
            chat_id: 1,
            user_id: 10,
            mint: "garbage",
            observations: &PanelObservations::default(),
            compact: false,
            presets_enabled: true,
            now: 1000,
            ttl_secs: 120,
        });
        assert!(view.keyboard.is_none());
        assert!(view.mint.is_none());
        assert!(ctx.is_empty());
    }

    #[test]
    fn supplied_sections_render_with_the_honesty_note() {
        let ctx = PanelContext::default();
        let obs = PanelObservations {
            market: Some(PanelMarket {
                price: Some("0.0000012 SOL".into()),
                source: Some("test-tape".into()),
                ..PanelMarket::default()
            }),
            position: Some(PanelPosition {
                quantity: Some("1000 TOKEN".into()),
                unrealized: Some("-0.02 SOL".into()),
                ..PanelPosition::default()
            }),
            gates: Some(PanelGates {
                checks: vec![
                    GateCheck {
                        label: "honeypot".into(),
                        passed: true,
                    },
                    GateCheck {
                        label: "liquidity".into(),
                        passed: false,
                    },
                ],
                source: Some("risk-engine".into()),
                as_of_ms: None,
            }),
        };
        let view = compose_panel(&PanelRequest {
            i18n: &I18n::load(),
            locale: Locale::En,
            signer: &signer(),
            context: &ctx,
            chat_id: 1,
            user_id: 10,
            mint: &mint(),
            observations: &obs,
            compact: false,
            presets_enabled: true,
            now: 1000,
            ttl_secs: 120,
        });
        assert!(view.text.contains("Price: 0.0000012 SOL"));
        assert!(view.text.contains("1000 TOKEN"));
        assert!(view.text.contains("-0.02 SOL"));
        assert!(view.text.contains("honeypot"));
        assert!(view.text.contains("Blocked") || view.text.contains("blocked"));
        assert!(
            view.text.contains("re-checks"),
            "authorization note missing"
        );
    }
}

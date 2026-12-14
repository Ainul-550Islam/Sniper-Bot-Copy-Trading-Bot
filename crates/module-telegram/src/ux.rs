//! UX orchestrator (Part A batch 7) — wires i18n, settings, menus, the panel
//! and signed callbacks into the two surfaces the bot calls:
//!
//! * [`Ux::handle_command`] for `/menu`, `/language`, `/settings`, `/panel`;
//! * [`Ux::handle_callback`] for inline-keyboard taps in the `ux` namespace.
//!
//! Everything here is additive: with the UX features unconfigured the bot's
//! pre-existing commands and trade confirmations behave exactly as before.
//! The UX surface NEVER moves money — it only navigates and edits per-user
//! preferences. Trading stays on the consent-gated console.

use std::sync::Arc;

use bot_core::config::TelegramConfig;

use crate::copy_menu;
use crate::i18n::{I18n, Locale};
use crate::menu::{main_menu_with_menus, settings_menu};
use crate::menu_state::{MenuState, PendingMenuAction};
use crate::orders_menu::{self, OrderFilter};
use crate::panel::{
    compose_panel, parse_paste, resolve_preset, PanelContext, PanelDataSource, PanelObservations,
};
use crate::port_views::{CopyAction, SnipeAction, WalletSummary};
use crate::positions_view::{self, PAGE_SIZE};
use crate::referral_menu;
use crate::settings::{
    parse_settings_update, SettingsError, SettingsStore, SettingsUpdate, UserSettings,
};
use crate::snipe_menu;
use crate::trade_port::TradeCommandPort;
use crate::ux_callback::{CallbackRateLimiter, UxAction, UxDeny, UxSigner};
use crate::wallets;

/// A UX command parsed from message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UxCommand {
    /// `/menu` — open the main menu.
    Menu,
    /// `/language [en|bn]` — show or set the UI language.
    Language(Option<String>),
    /// `/settings [field value]` — show or edit settings.
    Settings(Option<String>),
    /// `/panel [mint]` — render a token card.
    Panel(Option<String>),
}

/// Parse a UX command from raw text, honoring the configured bot prefix.
/// Returns `None` for anything that is not one of the four UX commands, so
/// the caller falls through to the pre-existing dispatcher unchanged.
pub fn parse_ux_command(text: &str, prefix: &str) -> Option<UxCommand> {
    let mut t = text.trim();
    if !prefix.trim().is_empty() {
        t = t.strip_prefix(prefix.trim())?.trim();
    }
    let first = t.split_whitespace().next().unwrap_or("");
    let rest = t.split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
    let cmd = first.split('@').next().unwrap_or("").trim();
    let cmd = cmd.strip_prefix('/').unwrap_or(cmd).to_ascii_lowercase();
    let arg = if rest.trim().is_empty() {
        None
    } else {
        Some(rest.trim().to_string())
    };
    match cmd.as_str() {
        "menu" => Some(UxCommand::Menu),
        "language" | "lang" => Some(UxCommand::Language(arg)),
        "settings" => Some(UxCommand::Settings(arg)),
        "panel" => Some(UxCommand::Panel(arg)),
        _ => None,
    }
}

/// A reply to a UX command or callback: text plus an optional keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UxReply {
    /// Message text (plain; the caller applies the configured parse mode).
    pub text: String,
    /// Optional `reply_markup` keyboard JSON.
    pub keyboard: Option<String>,
}

/// The outcome of feeding one callback tap to the UX surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UxCallbackOutcome {
    /// A UX action ran: answer the tap with `toast` and send `reply`.
    Handled {
        /// Short toast for `answerCallbackQuery`.
        toast: String,
        /// Follow-up message (menu re-render, confirmation, …).
        reply: UxReply,
    },
    /// A UX payload was refused: answer the tap with `toast`, send nothing.
    Denied {
        /// Short refusal toast.
        toast: String,
    },
    /// Not a UX payload — the caller should try the trade desk next.
    NotOurs,
}

/// The per-tap facts every menu handler needs (Part A batch 19).
///
/// Grouping them keeps the helpers under the argument-count lint without an
/// `#[allow]`, and makes it impossible to pass one operator's chat id with
/// another's locale by accident.
#[derive(Debug, Clone, Copy)]
struct TapContext {
    /// Chat the tap arrived in.
    chat_id: i64,
    /// Operator who tapped.
    user_id: i64,
    /// Locale resolved for that operator.
    locale: Locale,
    /// Unix seconds the tap was handled at.
    now: i64,
    /// Callback/menu TTL from config.
    ttl_secs: u64,
}

/// A tap context plus the resolved port and organization to render from.
struct MenuRender<'a> {
    /// The tap being served.
    tap: TapContext,
    /// The port the menu reads from.
    port: &'a Arc<dyn TradeCommandPort>,
    /// The organization the chat is linked to.
    org: &'a str,
}

/// The seam that lets the account menus read tenant-scoped data (Part A
/// batch 19).
///
/// An implementation resolves the organization a chat belongs to — normally
/// through the trade console's chat link — and hands back the port. Returning
/// `None` makes every menu refuse with "not linked", so an unlinked chat can
/// never read another tenant's wallets or positions.
#[async_trait::async_trait]
pub trait MenuContext: Send + Sync {
    /// The organization this `(chat, user)` is linked to, or `None`.
    async fn organization(&self, chat_id: i64, user_id: i64) -> Option<String>;

    /// The port the menus read from and send intents to.
    fn port(&self) -> Arc<dyn TradeCommandPort>;
}

/// A [`MenuContext`] bound to one organization, for single-tenant deployments
/// and tests. Multi-tenant deployments must resolve the org per chat instead.
pub struct StaticMenuContext {
    port: Arc<dyn TradeCommandPort>,
    organization_id: String,
}

impl StaticMenuContext {
    /// Bind `port` to `organization_id`.
    pub fn new(port: Arc<dyn TradeCommandPort>, organization_id: impl Into<String>) -> Self {
        StaticMenuContext {
            port,
            organization_id: organization_id.into(),
        }
    }
}

#[async_trait::async_trait]
impl MenuContext for StaticMenuContext {
    async fn organization(&self, _chat_id: i64, _user_id: i64) -> Option<String> {
        Some(self.organization_id.clone())
    }

    fn port(&self) -> Arc<dyn TradeCommandPort> {
        Arc::clone(&self.port)
    }
}

/// The UX surface. One instance per bot; holds the catalogs, the callback
/// signer, the per-user rate limiter and the settings store.
pub struct Ux {
    i18n: I18n,
    signer: UxSigner,
    limiter: CallbackRateLimiter,
    store: Arc<dyn SettingsStore>,
    panel_source: Option<Arc<dyn PanelDataSource>>,
    panel_context: PanelContext,
    menu_ctx: Option<Arc<dyn MenuContext>>,
    menu_state: MenuState,
}

impl Ux {
    /// Build the UX surface. `callback_rate_limit_per_min` comes from config
    /// (`0` refuses all taps). The signer shares the trade secret env var.
    pub fn new(
        store: Arc<dyn SettingsStore>,
        callback_rate_limit_per_min: u32,
    ) -> Result<Self, String> {
        Ok(Ux {
            i18n: I18n::load(),
            signer: UxSigner::from_env_or_random()?,
            limiter: CallbackRateLimiter::new(callback_rate_limit_per_min),
            store,
            panel_source: None,
            panel_context: PanelContext::default(),
            menu_ctx: None,
            menu_state: MenuState::default(),
        })
    }

    /// Attach a read-only market-data source for `/panel`. Without one the
    /// card shows the mint and the honesty notice, never invented figures.
    #[must_use]
    pub fn with_panel_source(mut self, source: Arc<dyn PanelDataSource>) -> Self {
        self.panel_source = Some(source);
        self
    }

    /// Attach the account-menu context (Part A batch 19). Without one the
    /// main menu shows no account buttons and every account tap is refused.
    #[must_use]
    pub fn with_menu_context(mut self, ctx: Arc<dyn MenuContext>) -> Self {
        self.menu_ctx = Some(ctx);
        self
    }

    /// Whether account menus are wired (used to decide the main-menu row).
    pub fn has_menu_context(&self) -> bool {
        self.menu_ctx.is_some()
    }

    /// The default locale for a user with no stored preference, from config.
    /// An invalid configured code falls back to English (never guesses).
    fn default_locale(tg: &TelegramConfig) -> Locale {
        Locale::parse(&tg.default_language).unwrap_or(Locale::En)
    }

    async fn settings_for(
        &self,
        chat_id: i64,
        user_id: i64,
        tg: &TelegramConfig,
    ) -> Result<UserSettings, SettingsError> {
        let mut s = self.store.get(chat_id, user_id).await?;
        // A fresh store returns compiled defaults; honor the configured
        // default language for a user who has never chosen one. The memory
        // store cannot distinguish "never set" from "set to en", so the
        // configured default applies whenever the stored language is the
        // compiled default AND differs from config — a deliberate, documented
        // simplification for the in-memory store.
        if s == UserSettings::default() {
            s.language = Self::default_locale(tg);
        }
        Ok(s)
    }

    /// The honest refusal when settings storage cannot be read or written.
    /// Uses the configured default locale because the stored preference is
    /// exactly what we could not read.
    fn storage_unavailable(&self, tg: &TelegramConfig) -> UxReply {
        UxReply {
            text: self
                .i18n
                .t(Self::default_locale(tg), "settings.unavailable")
                .to_string(),
            keyboard: None,
        }
    }

    /// Handle a UX command. `now` is unix seconds.
    pub async fn handle_command(
        &self,
        cmd: UxCommand,
        chat_id: i64,
        user_id: i64,
        tg: &TelegramConfig,
        now: i64,
    ) -> UxReply {
        let settings = match self.settings_for(chat_id, user_id, tg).await {
            Ok(s) => s,
            Err(_) => return self.storage_unavailable(tg),
        };
        let locale = settings.language;
        match cmd {
            UxCommand::Menu => UxReply {
                text: format!(
                    "{}\n{}",
                    self.i18n.t(locale, "menu.title"),
                    self.i18n.t(locale, "menu.choose")
                ),
                keyboard: Some(main_menu_with_menus(
                    &self.signer,
                    &self.i18n,
                    locale,
                    now,
                    self.has_menu_context(),
                )),
            },
            UxCommand::Language(None) => UxReply {
                text: format!(
                    "{}: {}\n{}",
                    self.i18n.t(locale, "settings.language"),
                    self.i18n.t(
                        locale,
                        match locale {
                            Locale::En => "lang.en",
                            Locale::Bn => "lang.bn",
                        }
                    ),
                    self.i18n.t(locale, "lang.usage")
                ),
                keyboard: None,
            },
            UxCommand::Language(Some(code)) => match Locale::parse(&code) {
                Some(new_locale) => {
                    let mut updated = settings.clone();
                    updated.apply(SettingsUpdate::Language(new_locale));
                    if self.store.put(chat_id, user_id, &updated).await.is_err() {
                        return self.storage_unavailable(tg);
                    }
                    UxReply {
                        text: self.i18n.t(new_locale, "lang.changed").to_string(),
                        keyboard: None,
                    }
                }
                None => UxReply {
                    text: self.i18n.t(locale, "lang.usage").to_string(),
                    keyboard: None,
                },
            },
            UxCommand::Settings(None) => UxReply {
                text: self.settings_summary(locale, &settings),
                keyboard: Some(settings_menu(
                    &self.signer,
                    &self.i18n,
                    locale,
                    &settings,
                    now,
                )),
            },
            UxCommand::Settings(Some(args)) => match parse_settings_update(&args) {
                Ok(update) => {
                    let mut updated = settings.clone();
                    updated.apply(update);
                    if self.store.put(chat_id, user_id, &updated).await.is_err() {
                        return self.storage_unavailable(tg);
                    }
                    UxReply {
                        text: format!(
                            "{}\n{}",
                            self.i18n.t(updated.language, "settings.saved"),
                            self.settings_summary(updated.language, &updated)
                        ),
                        keyboard: Some(settings_menu(
                            &self.signer,
                            &self.i18n,
                            updated.language,
                            &updated,
                            now,
                        )),
                    }
                }
                Err(_) => UxReply {
                    text: self.i18n.t(locale, "settings.invalid").to_string(),
                    keyboard: None,
                },
            },
            UxCommand::Panel(None) => UxReply {
                text: self.i18n.t(locale, "panel.usage").to_string(),
                keyboard: None,
            },
            UxCommand::Panel(Some(paste)) => {
                if !tg.panel_enabled {
                    return UxReply {
                        text: self.i18n.t(locale, "panel.disabled").to_string(),
                        keyboard: None,
                    };
                }
                // Accept a bare mint OR a token-page URL. A DexScreener chart
                // (pair address) and a Solscan account page are refused with
                // an explanation, never silently treated as a mint.
                let pasted = match parse_paste(&paste) {
                    Ok(p) => p,
                    Err(refusal) => {
                        return UxReply {
                            text: self.i18n.t(locale, refusal.message_key()).to_string(),
                            keyboard: None,
                        };
                    }
                };
                let mint = pasted.mint;
                // Read-only observations come only from an attached source.
                // A miss, stale observation, or backend failure all render the
                // honesty notice — the panel never invents a number.
                let observations = self.observations_for(&mint, now.saturating_mul(1000)).await;
                // Presets are offered whenever the panel is enabled: a tap
                // only produces console command TEXT, so it adds no money
                // path and needs no separate permission.
                let view = compose_panel(&crate::panel::PanelRequest {
                    i18n: &self.i18n,
                    locale,
                    signer: &self.signer,
                    context: &self.panel_context,
                    chat_id,
                    user_id,
                    mint: &mint,
                    observations: &observations,
                    compact: settings.panel_compact,
                    presets_enabled: true,
                    now,
                    ttl_secs: tg.callback_ttl_secs,
                });
                let text = if view.keyboard.is_none() {
                    format!(
                        "{}\n{}",
                        view.text,
                        self.i18n.t(locale, "panel.presets_unavailable")
                    )
                } else {
                    view.text
                };
                UxReply {
                    text,
                    keyboard: view.keyboard,
                }
            }
        }
    }

    /// Handle one callback tap. See [`UxCallbackOutcome`] for the contract.
    pub async fn handle_callback(
        &self,
        data: &str,
        chat_id: i64,
        user_id: i64,
        tg: &TelegramConfig,
        now: i64,
    ) -> UxCallbackOutcome {
        // Determine ownership FIRST: a foreign payload must fall through to
        // the trade desk without consuming rate budget.
        let verified = self.signer.verify(data, now, tg.callback_ttl_secs);
        if matches!(verified, Err(UxDeny::NotOurs)) {
            return UxCallbackOutcome::NotOurs;
        }
        let settings = match self.settings_for(chat_id, user_id, tg).await {
            Ok(s) => s,
            Err(_) => {
                return UxCallbackOutcome::Denied {
                    toast: self
                        .i18n
                        .t(Self::default_locale(tg), "settings.unavailable")
                        .to_string(),
                };
            }
        };
        let locale = settings.language;
        // Rate-limit our own taps (a storm of expired buttons included).
        if !self.limiter.allow(user_id, now) {
            return UxCallbackOutcome::Denied {
                toast: self.i18n.t(locale, "callback.rate_limited").to_string(),
            };
        }
        let tap = match verified {
            Ok(tap) => tap,
            Err(deny) => {
                let key = match deny {
                    UxDeny::Expired => "callback.expired",
                    _ => "callback.invalid",
                };
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, key).to_string(),
                };
            }
        };

        let ctx = TapContext {
            chat_id,
            user_id,
            locale,
            now,
            ttl_secs: tg.callback_ttl_secs,
        };
        let (toast, reply_settings, show_menu) = match tap.action {
            UxAction::MainMenu => ("menu.main", settings.clone(), true),
            UxAction::SettingsMenu => ("menu.settings", settings.clone(), false),
            UxAction::LangEn | UxAction::LangBn => {
                let new_locale = if tap.action == UxAction::LangEn {
                    Locale::En
                } else {
                    Locale::Bn
                };
                let mut updated = settings.clone();
                updated.apply(SettingsUpdate::Language(new_locale));
                if self.store.put(chat_id, user_id, &updated).await.is_err() {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "settings.unavailable").to_string(),
                    };
                }
                ("lang.changed", updated, false)
            }
            UxAction::ToggleAlerts => {
                let mut updated = settings.clone();
                updated.apply(SettingsUpdate::Alerts(!settings.alerts_enabled));
                if self.store.put(chat_id, user_id, &updated).await.is_err() {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "settings.unavailable").to_string(),
                    };
                }
                (
                    if updated.alerts_enabled {
                        "alerts.enabled"
                    } else {
                        "alerts.disabled"
                    },
                    updated,
                    false,
                )
            }
            UxAction::ToggleCompact => {
                let mut updated = settings.clone();
                updated.apply(SettingsUpdate::Compact(!settings.panel_compact));
                if self.store.put(chat_id, user_id, &updated).await.is_err() {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "settings.unavailable").to_string(),
                    };
                }
                (
                    if updated.panel_compact {
                        "compact.enabled"
                    } else {
                        "compact.disabled"
                    },
                    updated,
                    false,
                )
            }
            UxAction::BuyTenth
            | UxAction::BuyHalf
            | UxAction::BuyOne
            | UxAction::BuyCustom
            | UxAction::SellQuarter
            | UxAction::SellHalf
            | UxAction::SellAll
            | UxAction::SellCustom => {
                // A preset tap NEVER executes. It resolves to the console
                // command the operator must send, which then goes through
                // consent and the signed confirmation protocol.
                if !tg.panel_enabled {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "panel.disabled").to_string(),
                    };
                }
                return match resolve_preset(
                    &self.panel_context,
                    chat_id,
                    user_id,
                    tap.action,
                    now,
                    tg.callback_ttl_secs,
                ) {
                    Ok(command) => UxCallbackOutcome::Handled {
                        toast: self.i18n.t(locale, "panel.preset_hint").to_string(),
                        reply: UxReply {
                            text: format!(
                                "{}\n{}\n{}",
                                self.i18n.t(locale, "panel.preset_hint"),
                                command,
                                self.i18n.t(locale, "panel.preset_consent")
                            ),
                            keyboard: None,
                        },
                    },
                    Err(key) => UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, key).to_string(),
                    },
                };
            }
            UxAction::WalletsMenu => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.wallets_outcome(&req, "wallets.title").await;
            }
            UxAction::WalletCreate => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                // A stable, non-secret label. Custody owns the key material;
                // this surface never sees it.
                if let Err(err) = port.create_wallet(&org, "telegram").await {
                    tracing::warn!(error = %err.detail(), "wallet creation refused");
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "wallets.unavailable").to_string(),
                    };
                }
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.wallets_outcome(&req, "wallets.created").await;
            }
            UxAction::Wallet0
            | UxAction::Wallet1
            | UxAction::Wallet2
            | UxAction::Wallet3
            | UxAction::Wallet4
            | UxAction::Wallet5
            | UxAction::Wallet6
            | UxAction::Wallet7
            | UxAction::Wallet8
            | UxAction::Wallet9 => {
                let index = wallets::select_index(tap.action).unwrap_or(usize::MAX);
                return self.wallet_select_outcome(&ctx, index).await;
            }
            UxAction::PositionsMenu | UxAction::PositionsNext | UxAction::PositionsPrev => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let page = if tap.action == UxAction::PositionsMenu {
                    0
                } else {
                    positions_view::step_page(
                        self.menu_state
                            .page(chat_id, user_id, now, tg.callback_ttl_secs),
                        tap.action,
                    )
                };
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.positions_outcome(&req, page).await;
            }
            UxAction::Position0
            | UxAction::Position1
            | UxAction::Position2
            | UxAction::Position3
            | UxAction::Position4
            | UxAction::Position5
            | UxAction::Position6
            | UxAction::Position7
            | UxAction::Position8
            | UxAction::Position9 => {
                let index = positions_view::select_index(tap.action).unwrap_or(usize::MAX);
                let Some(mint) = self.menu_state.position_mint(
                    chat_id,
                    user_id,
                    index,
                    now,
                    tg.callback_ttl_secs,
                ) else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "panel.context_missing").to_string(),
                    };
                };
                return self
                    .position_card_outcome(&ctx, &mint, settings.panel_compact)
                    .await;
            }
            UxAction::OrdersMenu
            | UxAction::OrdersAll
            | UxAction::OrdersLimit
            | UxAction::OrdersDca => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let filter = OrderFilter::from_action(tap.action).unwrap_or_default();
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.orders_outcome(&req, filter, "orders.title").await;
            }
            UxAction::Order0
            | UxAction::Order1
            | UxAction::Order2
            | UxAction::Order3
            | UxAction::Order4
            | UxAction::Order5
            | UxAction::Order6
            | UxAction::Order7
            | UxAction::Order8
            | UxAction::Order9 => {
                let index = orders_menu::select_index(tap.action).unwrap_or(usize::MAX);
                let Some(order_id) =
                    self.menu_state
                        .order_id(chat_id, user_id, index, now, tg.callback_ttl_secs)
                else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let order = match port.open_orders(&org).await {
                    Ok(rows) => rows.into_iter().find(|o| o.id == order_id),
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "order view unavailable");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "orders.unavailable").to_string(),
                        };
                    }
                };
                let Some(order) = order else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                // Remember exactly one order, so the detail card's cancel
                // tap resolves to it and nothing else.
                if !self.menu_state.remember_orders(
                    chat_id,
                    user_id,
                    std::slice::from_ref(&order.id),
                    now,
                    tg.callback_ttl_secs,
                ) {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                }
                return UxCallbackOutcome::Handled {
                    toast: self.i18n.t(locale, "orders.detail_title").to_string(),
                    reply: UxReply {
                        text: orders_menu::render_order_detail(&self.i18n, locale, &order),
                        keyboard: Some(orders_menu::order_detail_keyboard(
                            &self.signer,
                            &self.i18n,
                            locale,
                            now,
                        )),
                    },
                };
            }
            UxAction::OrderCancelAsk => {
                // The detail card remembered exactly one order; index 0 is
                // that order. A stale or absent card is refused.
                let Some(order_id) =
                    self.menu_state
                        .order_id(chat_id, user_id, 0, now, tg.callback_ttl_secs)
                else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let order = match port.open_orders(&org).await {
                    Ok(rows) => rows.into_iter().find(|o| o.id == order_id),
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "order view unavailable");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "orders.unavailable").to_string(),
                        };
                    }
                };
                let Some(order) = order else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let prompt = orders_menu::cancel_prompt(&self.i18n, locale, &order);
                return self.staged_outcome(&ctx, orders_menu::cancel_intent(&order.id), prompt);
            }
            UxAction::CopyMenu => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.copy_outcome(&req, "copy.title").await;
            }
            UxAction::CopyPause | UxAction::CopyResume => {
                let action = if tap.action == UxAction::CopyPause {
                    CopyAction::Pause
                } else {
                    CopyAction::Resume
                };
                let prompt = copy_menu::copy_prompt(&self.i18n, locale, &action);
                return self.staged_outcome(&ctx, copy_menu::intent(action), prompt);
            }
            UxAction::CopyLeader0
            | UxAction::CopyLeader1
            | UxAction::CopyLeader2
            | UxAction::CopyLeader3
            | UxAction::CopyLeader4
            | UxAction::CopyLeader5
            | UxAction::CopyLeader6
            | UxAction::CopyLeader7
            | UxAction::CopyLeader8
            | UxAction::CopyLeader9 => {
                let index = copy_menu::select_index(tap.action).unwrap_or(usize::MAX);
                let Some(address) = self.menu_state.leader_address(
                    chat_id,
                    user_id,
                    index,
                    now,
                    tg.callback_ttl_secs,
                ) else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let leader = match port.copy_settings(&org).await {
                    Ok(s) => s.followed.into_iter().find(|l| l.address == address),
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "copy settings unavailable");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "copy.unavailable").to_string(),
                        };
                    }
                };
                let Some(leader) = leader else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                // Remember which leader the sizing/unfollow taps apply to.
                if !self.menu_state.remember_leaders(
                    chat_id,
                    user_id,
                    std::slice::from_ref(&leader.address),
                    now,
                    tg.callback_ttl_secs,
                ) {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                }
                return UxCallbackOutcome::Handled {
                    toast: self.i18n.t(locale, "copy.leader_title").to_string(),
                    reply: UxReply {
                        text: copy_menu::render_leader_detail(&self.i18n, locale, &leader),
                        keyboard: Some(copy_menu::leader_keyboard(
                            &self.signer,
                            &self.i18n,
                            locale,
                            leader.size_bps,
                            now,
                        )),
                    },
                };
            }
            UxAction::CopyUnfollowAsk
            | UxAction::CopySize10
            | UxAction::CopySize25
            | UxAction::CopySize50
            | UxAction::CopySize100 => {
                // The detail card remembered exactly one leader; index 0 is
                // that leader. A stale or absent card is refused.
                let Some(leader) =
                    self.menu_state
                        .leader_address(chat_id, user_id, 0, now, tg.callback_ttl_secs)
                else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let action = match copy_menu::size_action(tap.action) {
                    Some(bps) => CopyAction::Follow {
                        leader,
                        size_bps: bps,
                    },
                    None => CopyAction::Unfollow { leader },
                };
                let prompt = copy_menu::copy_prompt(&self.i18n, locale, &action);
                return self.staged_outcome(&ctx, copy_menu::intent(action), prompt);
            }
            UxAction::SnipeMenu => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.snipe_outcome(&req, "snipe.title").await;
            }
            UxAction::SnipeEnable | UxAction::SnipeDisable => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let current = match port.snipe_settings(&org).await {
                    Ok(s) => s,
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "snipe settings unavailable");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "snipe.unavailable").to_string(),
                        };
                    }
                };
                let action = if tap.action == UxAction::SnipeEnable {
                    SnipeAction::Enable
                } else {
                    SnipeAction::Disable
                };
                let prompt = snipe_menu::snipe_prompt(&self.i18n, locale, &action, &current);
                return self.staged_outcome(&ctx, snipe_menu::intent(action), prompt);
            }
            UxAction::SnipeFilter0
            | UxAction::SnipeFilter1
            | UxAction::SnipeFilter2
            | UxAction::SnipeFilter3
            | UxAction::SnipeFilter4
            | UxAction::SnipeFilter5
            | UxAction::SnipeFilter6
            | UxAction::SnipeFilter7
            | UxAction::SnipeFilter8
            | UxAction::SnipeFilter9 => {
                let index = snipe_menu::filter_index(tap.action).unwrap_or(usize::MAX);
                let Some(label) = self.menu_state.filter_label(
                    chat_id,
                    user_id,
                    index,
                    now,
                    tg.callback_ttl_secs,
                ) else {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                };
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let current = match port.snipe_settings(&org).await {
                    Ok(s) => s,
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "snipe settings unavailable");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "snipe.unavailable").to_string(),
                        };
                    }
                };
                // Only a filter the backend actually reports can be toggled.
                if !current.filters.iter().any(|f| f == &label) {
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
                    };
                }
                let action = SnipeAction::SetFilters {
                    filters: snipe_menu::toggle_filter(&current.filters, &label),
                };
                let prompt = snipe_menu::snipe_prompt(&self.i18n, locale, &action, &current);
                return self.staged_outcome(&ctx, snipe_menu::intent(action), prompt);
            }
            UxAction::ReferralMenu | UxAction::ReferralRefresh => {
                let (port, org) = match self.menu_port(chat_id, user_id).await {
                    Ok(v) => v,
                    Err(key) => {
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, key).to_string(),
                        };
                    }
                };
                let req = MenuRender {
                    tap: ctx,
                    port: &port,
                    org: &org,
                };
                return self.referral_outcome(&req).await;
            }
            UxAction::MenuConfirm => {
                return self.confirm_outcome(&ctx).await;
            }
            UxAction::MenuAbort => {
                self.menu_state.clear_pending(chat_id, user_id);
                return UxCallbackOutcome::Handled {
                    toast: self.i18n.t(locale, "menu.abort").to_string(),
                    reply: UxReply {
                        text: self.i18n.t(locale, "menu.change_aborted").to_string(),
                        keyboard: Some(main_menu_with_menus(
                            &self.signer,
                            &self.i18n,
                            locale,
                            now,
                            self.has_menu_context(),
                        )),
                    },
                };
            }
            UxAction::Help => {
                return UxCallbackOutcome::Handled {
                    toast: self.i18n.t(locale, "menu.help").to_string(),
                    reply: UxReply {
                        text: self.i18n.t(locale, "help.ux").to_string(),
                        keyboard: None,
                    },
                };
            }
        };

        let reply_locale = reply_settings.language;
        let reply = if show_menu {
            UxReply {
                text: format!(
                    "{}\n{}",
                    self.i18n.t(reply_locale, "menu.title"),
                    self.i18n.t(reply_locale, "menu.choose")
                ),
                keyboard: Some(main_menu_with_menus(
                    &self.signer,
                    &self.i18n,
                    reply_locale,
                    now,
                    self.has_menu_context(),
                )),
            }
        } else {
            UxReply {
                text: self.settings_summary(reply_locale, &reply_settings),
                keyboard: Some(settings_menu(
                    &self.signer,
                    &self.i18n,
                    reply_locale,
                    &reply_settings,
                    now,
                )),
            }
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(reply_locale, toast).to_string(),
            reply,
        }
    }

    /// Resolve the port and organization for an account menu. The error is
    /// an i18n key, so every refusal is explained to the operator.
    async fn menu_port(
        &self,
        chat_id: i64,
        user_id: i64,
    ) -> Result<(Arc<dyn TradeCommandPort>, String), &'static str> {
        let ctx = self.menu_ctx.as_ref().ok_or("menu.unavailable")?;
        let org = ctx
            .organization(chat_id, user_id)
            .await
            .ok_or("menu.not_linked")?;
        Ok((ctx.port(), org))
    }

    /// Gather the read-only observations the panel card can show. A backend
    /// failure is logged and becomes `None` — never an invented figure.
    async fn observations_for(&self, mint: &str, now_ms: i64) -> PanelObservations {
        let mut observations = PanelObservations::default();
        if let Some(source) = &self.panel_source {
            observations.market = match source.market(mint, now_ms).await {
                Ok(m) => m,
                Err(_) => {
                    tracing::warn!(mint = %mint, "panel market source unavailable");
                    None
                }
            };
            observations.position = match source.position(mint, now_ms).await {
                Ok(p) => p,
                Err(_) => {
                    tracing::warn!(mint = %mint, "panel position source unavailable");
                    None
                }
            };
            observations.gates = match source.gates(mint, now_ms).await {
                Ok(g) => g,
                Err(_) => {
                    tracing::warn!(mint = %mint, "panel gate source unavailable");
                    None
                }
            };
        }
        observations
    }

    /// Render the wallets menu after a read or a successful change.
    async fn wallets_outcome(&self, req: &MenuRender<'_>, toast_key: &str) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let list = match req.port.wallets(req.org).await {
            Ok(l) => l,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "wallet view unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "wallets.unavailable").to_string(),
                };
            }
        };
        let ids: Vec<String> = list.iter().map(|w| w.id.clone()).collect();
        let remembered =
            self.menu_state
                .remember_wallets(tap.chat_id, tap.user_id, &ids, tap.now, tap.ttl_secs);
        let keyboard = if remembered {
            Some(wallets::wallets_keyboard(
                &self.signer,
                &self.i18n,
                locale,
                &list,
                tap.now,
            ))
        } else {
            None
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, toast_key).to_string(),
            reply: UxReply {
                text: wallets::render_wallets(&self.i18n, locale, &list),
                keyboard,
            },
        }
    }

    /// Render one page of the positions menu.
    async fn positions_outcome(&self, req: &MenuRender<'_>, page: u32) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let page_data = match req.port.positions(req.org, page, PAGE_SIZE).await {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "position view unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "positions.unavailable").to_string(),
                };
            }
        };
        let mints: Vec<String> = page_data.items.iter().map(|p| p.mint.clone()).collect();
        let remembered = self.menu_state.remember_positions(
            tap.chat_id,
            tap.user_id,
            &mints,
            page_data.page,
            tap.now,
            tap.ttl_secs,
        );
        let keyboard = if remembered {
            Some(positions_view::positions_keyboard(
                &self.signer,
                &self.i18n,
                locale,
                &page_data,
                tap.now,
            ))
        } else {
            None
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, "positions.title").to_string(),
            reply: UxReply {
                text: positions_view::render_positions(&self.i18n, locale, &page_data),
                keyboard,
            },
        }
    }

    /// Open one remembered position as a token card, so the panel's sell
    /// presets apply to it. This places no order.
    async fn position_card_outcome(
        &self,
        tap: &TapContext,
        mint: &str,
        compact: bool,
    ) -> UxCallbackOutcome {
        let locale = tap.locale;
        let observations = self
            .observations_for(mint, tap.now.saturating_mul(1000))
            .await;
        let view = compose_panel(&crate::panel::PanelRequest {
            i18n: &self.i18n,
            locale,
            signer: &self.signer,
            context: &self.panel_context,
            chat_id: tap.chat_id,
            user_id: tap.user_id,
            mint,
            observations: &observations,
            compact,
            presets_enabled: true,
            now: tap.now,
            ttl_secs: tap.ttl_secs,
        });
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, "panel.title").to_string(),
            reply: UxReply {
                text: view.text,
                keyboard: view.keyboard,
            },
        }
    }

    /// Handle a wallet-select tap: resolve the remembered id, ask the port to
    /// switch, then re-render. An id that was never shown is refused.
    async fn wallet_select_outcome(&self, tap: &TapContext, index: usize) -> UxCallbackOutcome {
        let locale = tap.locale;
        let Some(wallet_id) =
            self.menu_state
                .wallet_id(tap.chat_id, tap.user_id, index, tap.now, tap.ttl_secs)
        else {
            return UxCallbackOutcome::Denied {
                toast: self.i18n.t(locale, "wallets.pick_failed").to_string(),
            };
        };
        let (port, org) = match self.menu_port(tap.chat_id, tap.user_id).await {
            Ok(v) => v,
            Err(key) => {
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, key).to_string(),
                };
            }
        };
        let switched: WalletSummary = match port.switch_wallet(&org, &wallet_id).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "wallet switch refused");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "wallets.unavailable").to_string(),
                };
            }
        };
        tracing::info!(wallet = %switched.id, "telegram wallet switched");
        let req = MenuRender {
            tap: *tap,
            port: &port,
            org: &org,
        };
        self.wallets_outcome(&req, "wallets.switched").await
    }

    /// Render the orders menu for one filter.
    async fn orders_outcome(
        &self,
        req: &MenuRender<'_>,
        filter: OrderFilter,
        toast_key: &str,
    ) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let all = match req.port.open_orders(req.org).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "order view unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "orders.unavailable").to_string(),
                };
            }
        };
        let visible = orders_menu::filter_rows(&all, filter);
        let ids: Vec<String> = visible.iter().map(|o| o.id.clone()).collect();
        let remembered =
            self.menu_state
                .remember_orders(tap.chat_id, tap.user_id, &ids, tap.now, tap.ttl_secs);
        let keyboard = if remembered {
            Some(orders_menu::orders_keyboard(
                &self.signer,
                &self.i18n,
                locale,
                &all,
                filter,
                tap.now,
            ))
        } else {
            None
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, toast_key).to_string(),
            reply: UxReply {
                text: orders_menu::render_orders(&self.i18n, locale, &all, filter),
                keyboard,
            },
        }
    }

    /// Render the copy menu, remembering the leader list it showed.
    async fn copy_outcome(&self, req: &MenuRender<'_>, toast_key: &str) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let settings = match req.port.copy_settings(req.org).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "copy settings unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "copy.unavailable").to_string(),
                };
            }
        };
        let addresses: Vec<String> = settings
            .followed
            .iter()
            .map(|l| l.address.clone())
            .collect();
        let remembered = self.menu_state.remember_leaders(
            tap.chat_id,
            tap.user_id,
            &addresses,
            tap.now,
            tap.ttl_secs,
        );
        let keyboard = if remembered {
            Some(copy_menu::copy_keyboard(
                &self.signer,
                &self.i18n,
                locale,
                &settings,
                tap.now,
            ))
        } else {
            None
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, toast_key).to_string(),
            reply: UxReply {
                text: copy_menu::render_copy(&self.i18n, locale, &settings),
                keyboard,
            },
        }
    }

    /// Render the auto-snipe menu, remembering the filter list it showed.
    async fn snipe_outcome(&self, req: &MenuRender<'_>, toast_key: &str) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let settings = match req.port.snipe_settings(req.org).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "snipe settings unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "snipe.unavailable").to_string(),
                };
            }
        };
        let remembered = self.menu_state.remember_filters(
            tap.chat_id,
            tap.user_id,
            &settings.filters,
            tap.now,
            tap.ttl_secs,
        );
        let keyboard = if remembered {
            Some(snipe_menu::snipe_keyboard(
                &self.signer,
                &self.i18n,
                locale,
                &settings,
                tap.now,
            ))
        } else {
            None
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, toast_key).to_string(),
            reply: UxReply {
                text: snipe_menu::render_snipe(&self.i18n, locale, &settings),
                keyboard,
            },
        }
    }

    /// Render the read-only referral summary.
    async fn referral_outcome(&self, req: &MenuRender<'_>) -> UxCallbackOutcome {
        let tap = &req.tap;
        let locale = tap.locale;
        let summary = match req.port.referral_summary(req.org).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err.detail(), "referral view unavailable");
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, "referral.unavailable").to_string(),
                };
            }
        };
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, "referral.title").to_string(),
            reply: UxReply {
                text: referral_menu::render_referral(&self.i18n, locale, &summary),
                keyboard: Some(referral_menu::referral_keyboard(
                    &self.signer,
                    &self.i18n,
                    locale,
                    tap.now,
                )),
            },
        }
    }

    /// Stage a change and show its confirm/abort prompt. Nothing is applied.
    fn staged_outcome(
        &self,
        tap: &TapContext,
        action: PendingMenuAction,
        prompt: String,
    ) -> UxCallbackOutcome {
        let locale = tap.locale;
        if !self
            .menu_state
            .stage(tap.chat_id, tap.user_id, action, tap.now, tap.ttl_secs)
        {
            return UxCallbackOutcome::Denied {
                toast: self.i18n.t(locale, "menu.pick_failed").to_string(),
            };
        }
        UxCallbackOutcome::Handled {
            toast: self.i18n.t(locale, "menu.confirm").to_string(),
            reply: UxReply {
                text: prompt,
                keyboard: Some(orders_menu::confirm_keyboard(
                    &self.signer,
                    &self.i18n,
                    locale,
                    tap.now,
                )),
            },
        }
    }

    /// Apply the staged change, then re-render the menu it came from.
    ///
    /// The staged action is TAKEN before the port call, so a second confirm
    /// tap finds nothing and cannot apply the change twice.
    async fn confirm_outcome(&self, tap: &TapContext) -> UxCallbackOutcome {
        let locale = tap.locale;
        let Some(pending) =
            self.menu_state
                .take_pending(tap.chat_id, tap.user_id, tap.now, tap.ttl_secs)
        else {
            return UxCallbackOutcome::Denied {
                toast: self.i18n.t(locale, "menu.nothing_pending").to_string(),
            };
        };
        let (port, org) = match self.menu_port(tap.chat_id, tap.user_id).await {
            Ok(v) => v,
            Err(key) => {
                return UxCallbackOutcome::Denied {
                    toast: self.i18n.t(locale, key).to_string(),
                };
            }
        };
        let req = MenuRender {
            tap: *tap,
            port: &port,
            org: &org,
        };
        match pending {
            PendingMenuAction::CancelOrder { order_id } => {
                match port.cancel_order(&org, &order_id).await {
                    Ok(o) => tracing::info!(order = %o.id, "telegram order canceled"),
                    Err(err) => {
                        tracing::warn!(error = %err.detail(), "order cancel refused");
                        return UxCallbackOutcome::Denied {
                            toast: self.i18n.t(locale, "menu.change_refused").to_string(),
                        };
                    }
                }
                self.orders_outcome(&req, OrderFilter::All, "orders.canceled")
                    .await
            }
            PendingMenuAction::Copy(action) => {
                if let Err(err) = port.apply_copy_action(&org, &action).await {
                    tracing::warn!(error = %err.detail(), "copy change refused");
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.change_refused").to_string(),
                    };
                }
                self.copy_outcome(&req, "menu.change_applied").await
            }
            PendingMenuAction::Snipe(action) => {
                if let Err(err) = port.apply_snipe_action(&org, &action).await {
                    tracing::warn!(error = %err.detail(), "snipe change refused");
                    return UxCallbackOutcome::Denied {
                        toast: self.i18n.t(locale, "menu.change_refused").to_string(),
                    };
                }
                self.snipe_outcome(&req, "menu.change_applied").await
            }
        }
    }

    fn settings_summary(&self, locale: Locale, s: &UserSettings) -> String {
        let on_off = |b: bool| {
            if b {
                self.i18n.t(locale, "common.on")
            } else {
                self.i18n.t(locale, "common.off")
            }
        };
        format!(
            "{}\n{}: {}\n{}: {}\n{}: {} {}\n{}: {} {}\n{}: {}",
            self.i18n.t(locale, "settings.title"),
            self.i18n.t(locale, "settings.language"),
            self.i18n.t(
                locale,
                match s.language {
                    Locale::En => "lang.en",
                    Locale::Bn => "lang.bn",
                }
            ),
            self.i18n.t(locale, "settings.alerts"),
            on_off(s.alerts_enabled),
            self.i18n.t(locale, "settings.slippage"),
            s.slippage_bps,
            self.i18n.t(locale, "common.bps"),
            self.i18n.t(locale, "settings.default_buy"),
            s.default_buy_lamports,
            self.i18n.t(locale, "common.lamports"),
            self.i18n.t(locale, "settings.compact"),
            on_off(s.panel_compact),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::MemorySettingsStore;

    fn tg() -> TelegramConfig {
        TelegramConfig {
            default_language: "en".into(),
            panel_enabled: true,
            callback_ttl_secs: 300,
            callback_rate_limit_per_min: 30,
            ..TelegramConfig::default()
        }
    }

    fn ux() -> Ux {
        Ux::new(Arc::new(MemorySettingsStore::new()), 30).unwrap()
    }

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn parse_recognizes_only_the_four_ux_commands() {
        assert_eq!(parse_ux_command("/menu", ""), Some(UxCommand::Menu));
        assert_eq!(
            parse_ux_command("/language bn", ""),
            Some(UxCommand::Language(Some("bn".into())))
        );
        assert_eq!(
            parse_ux_command("/lang", ""),
            Some(UxCommand::Language(None))
        );
        assert_eq!(
            parse_ux_command("/settings alerts off", ""),
            Some(UxCommand::Settings(Some("alerts off".into())))
        );
        assert_eq!(
            parse_ux_command("/panel abc", ""),
            Some(UxCommand::Panel(Some("abc".into())))
        );
        assert_eq!(parse_ux_command("/status", ""), None);
        assert_eq!(parse_ux_command("/buy x 1", ""), None);
        assert_eq!(parse_ux_command("hello", ""), None);
        // Prefix handling: a message not addressed to us is not a UX command.
        assert_eq!(parse_ux_command("/menu", "!"), None);
        assert_eq!(parse_ux_command("!/menu", "!"), Some(UxCommand::Menu));
        // @botname suffix.
        assert_eq!(parse_ux_command("/menu@mybot", ""), Some(UxCommand::Menu));
    }

    #[tokio::test]
    async fn menu_command_returns_a_verifiable_keyboard() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        let reply = ux.handle_command(UxCommand::Menu, 1, 2, &tg(), NOW).await;
        assert!(reply.text.contains("Control menu"));
        let kb = reply.keyboard.unwrap();
        assert!(kb.contains("inline_keyboard"));
    }

    #[tokio::test]
    async fn language_command_sets_and_localizes() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        let reply = ux
            .handle_command(UxCommand::Language(Some("bn".into())), 1, 2, &tg(), NOW)
            .await;
        assert!(reply.text.contains("বাংলা"));
        // Subsequent settings render in Bengali.
        let settings = ux
            .handle_command(UxCommand::Settings(None), 1, 2, &tg(), NOW)
            .await;
        assert!(settings.text.contains("আপনার সেটিংস"));
        // Invalid language → usage, no change.
        let bad = ux
            .handle_command(UxCommand::Language(Some("fr".into())), 1, 2, &tg(), NOW)
            .await;
        assert!(bad.text.contains("/language en|bn"));
    }

    #[tokio::test]
    async fn settings_command_edits_and_refuses() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        let ok = ux
            .handle_command(
                UxCommand::Settings(Some("slippage 250".into())),
                1,
                2,
                &tg(),
                NOW,
            )
            .await;
        assert!(ok.text.contains("250"));
        assert!(ok.text.contains("saved"));
        let bad = ux
            .handle_command(
                UxCommand::Settings(Some("slippage 99999".into())),
                1,
                2,
                &tg(),
                NOW,
            )
            .await;
        assert!(bad.text.contains("Invalid value"));
    }

    #[tokio::test]
    async fn panel_respects_enabled_and_mint_validation() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        let mint = bs58::encode([3u8; 32]).into_string();
        let ok = ux
            .handle_command(UxCommand::Panel(Some(mint.clone())), 1, 2, &tg(), NOW)
            .await;
        assert!(ok.text.contains(&mint));
        assert!(ok.text.contains("Market data unavailable"));
        let bad = ux
            .handle_command(UxCommand::Panel(Some("nope".into())), 1, 2, &tg(), NOW)
            .await;
        assert!(bad.text.contains("not a valid Solana mint"));
        let mut off = tg();
        off.panel_enabled = false;
        let disabled = ux
            .handle_command(UxCommand::Panel(Some(mint)), 1, 2, &off, NOW)
            .await;
        assert!(disabled.text.contains("disabled"));
        let usage = ux
            .handle_command(UxCommand::Panel(None), 1, 2, &tg(), NOW)
            .await;
        assert!(usage.text.contains("/panel <mint>"));
    }

    #[tokio::test]
    async fn callback_toggles_settings_and_renders_menu() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        let menu = ux.handle_command(UxCommand::Menu, 1, 2, &tg(), NOW).await;
        let kb = menu.keyboard.unwrap();
        let v: serde_json::Value = serde_json::from_str(&kb).unwrap();
        let settings_data = v["inline_keyboard"][0][0]["callback_data"]
            .as_str()
            .unwrap();
        let outcome = ux.handle_callback(settings_data, 1, 2, &tg(), NOW).await;
        match outcome {
            UxCallbackOutcome::Handled { reply, .. } => {
                assert!(reply.keyboard.unwrap().contains("inline_keyboard"));
            }
            other => panic!("expected Handled, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn callback_language_toggle_persists() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        // Encode a LangBn tap directly.
        let data = ux.signer.encode(UxAction::LangBn, NOW);
        let outcome = ux.handle_callback(&data, 1, 2, &tg(), NOW).await;
        assert!(matches!(outcome, UxCallbackOutcome::Handled { .. }));
        let settings = ux
            .handle_command(UxCommand::Settings(None), 1, 2, &tg(), NOW)
            .await;
        assert!(settings.text.contains("বাংলা"));
    }

    #[tokio::test]
    async fn expired_foreign_and_rate_limited_taps_are_refused() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = ux();
        // Foreign payload falls through.
        assert_eq!(
            ux.handle_callback(
                "sc:v1:0123456789abcdef:00000000000000000000000000000000",
                1,
                2,
                &tg(),
                NOW
            )
            .await,
            UxCallbackOutcome::NotOurs
        );
        // Expired UX tap.
        let old = ux.signer.encode(UxAction::MainMenu, NOW - 1000);
        match ux.handle_callback(&old, 1, 2, &tg(), NOW).await {
            UxCallbackOutcome::Denied { toast } => assert!(toast.contains("expired")),
            other => panic!("expected Denied, got {other:?}"),
        }
        // Rate limit 0 refuses all.
        let strict = Ux::new(Arc::new(MemorySettingsStore::new()), 0).unwrap();
        let data = strict.signer.encode(UxAction::MainMenu, NOW);
        match strict.handle_callback(&data, 1, 2, &tg(), NOW).await {
            UxCallbackOutcome::Denied { toast } => assert!(toast.contains("Too many taps")),
            other => panic!("expected rate-limit Denied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn configured_default_language_applies_to_a_fresh_user() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let mut bn_default = tg();
        bn_default.default_language = "bn".into();
        let ux = ux();
        let reply = ux
            .handle_command(UxCommand::Settings(None), 9, 9, &bn_default, NOW)
            .await;
        assert!(reply.text.contains("আপনার সেটিংস"));
    }

    struct BrokenStore;
    #[async_trait::async_trait]
    impl SettingsStore for BrokenStore {
        async fn get(&self, _: i64, _: i64) -> Result<UserSettings, SettingsError> {
            Err(SettingsError::Storage)
        }
        async fn put(&self, _: i64, _: i64, _: &UserSettings) -> Result<(), SettingsError> {
            Err(SettingsError::Storage)
        }
    }

    #[tokio::test]
    async fn storage_failure_refuses_honestly_and_never_claims_saved() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = Ux::new(Arc::new(BrokenStore), 30).unwrap();
        let reply = ux
            .handle_command(
                UxCommand::Settings(Some("alerts off".into())),
                1,
                2,
                &tg(),
                NOW,
            )
            .await;
        assert!(reply.text.contains("unavailable"));
        assert!(!reply.text.contains("saved"));
        // A callback on a broken store is denied, not silently applied.
        let data = ux.signer.encode(UxAction::ToggleAlerts, NOW);
        match ux.handle_callback(&data, 1, 2, &tg(), NOW).await {
            UxCallbackOutcome::Denied { toast } => assert!(toast.contains("unavailable")),
            other => panic!("expected Denied, got {other:?}"),
        }
    }

    struct FakePanel;
    #[async_trait::async_trait]
    impl crate::panel::PanelDataSource for FakePanel {
        async fn market(
            &self,
            _: &str,
            _: i64,
        ) -> Result<Option<crate::panel::PanelMarket>, crate::panel::PanelDataError> {
            Ok(Some(crate::panel::PanelMarket {
                price_micros: Some(1_234_567),
                source: Some("test-tape".into()),
                as_of_ms: Some(NOW * 1000),
                ..Default::default()
            }))
        }
    }

    #[tokio::test]
    async fn panel_renders_attached_source_with_provenance() {
        let _env = crate::test_env::PROCESS_ENV.lock().await;
        let ux = Ux::new(Arc::new(MemorySettingsStore::new()), 30)
            .unwrap()
            .with_panel_source(Arc::new(FakePanel));
        let mint = bs58::encode([2u8; 32]).into_string();
        let reply = ux
            .handle_command(UxCommand::Panel(Some(mint)), 1, 2, &tg(), NOW)
            .await;
        assert!(reply.text.contains("1234567"));
        assert!(reply.text.contains("test-tape"));
        assert!(!reply.text.contains("Market data unavailable"));
    }
}

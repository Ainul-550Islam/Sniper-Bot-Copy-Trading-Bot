//! Module 5 — Telegram control plane.
//!
//! Long-polls `getUpdates`, authorizes each command against the configured
//! allowlist, dispatches it against shared state (enable/disable modules,
//! kill switch, mode switch, status queries), and replies. A separate task
//! forwards notable events (fills, risk rejections, disconnects, loss-limit)
//! to the alert chat.
//!
//! The bot token is read from the environment variable named by
//! `telegram.bot_token_env` (default `TELEGRAM_BOT_TOKEN`). With no token the
//! module idles harmlessly.
//!
//! ## Trading (BATCH 04)
//!
//! When a [`commands::TradeConsole`] is attached ([`TelegramBot::with_trade_console`])
//! the router sends `/consent`, `/buy`, `/sell`, `/confirm`, `/cancel` and
//! `/pending` to it. The console implements the consent-gated flow against a
//! [`trade_port::TradeCommandPort`] — implemented by the server in Batch 07
//! (`telegram_trade_port`) and attached through [`spawn_with_console`] when
//! Telegram trading is enabled and risk-gated on. Without a console attached
//! the new commands answer "not configured" and every pre-existing command
//! behaves exactly as before.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod alerts;
pub mod api;
pub mod callbacks;
pub mod commands;
pub mod consent;
pub mod copy_menu;
pub mod i18n;
pub mod menu;
pub mod menu_state;
pub mod orders_menu;
pub mod panel;
pub mod port_views;
pub mod positions_view;
pub mod referral_menu;
pub mod settings;
pub mod snipe_menu;
pub mod trade_port;
pub mod trade_session;
pub mod ux;
pub mod ux_callback;
pub mod wallets;

pub use commands::{
    ChatLink, LinkDeny, MemoryStores, TradeConsole, TradeConsoleConfig, TradeStores,
};
pub use consent::{
    Consent, ConsentBounds, ConsentError, ConsentScope, ConsentStatus, ConsentStore,
    InMemoryConsentStore, CONSENT_PHRASE,
};
pub use menu_state::{MenuState, PendingMenuAction};
pub use port_views::{
    CopyAction, CopySettings, FollowedLeader, OrderKind, OrderSummary, PositionPage,
    PositionSummary, ReferralSummary, SnipeAction, SnipeSettings, WalletSummary,
};
pub use trade_port::{
    ExecutionReceipt, FakeTradePort, OrderRequest, OrgRiskLimits, PortError, PortMode, TradeAction,
    TradeCommandPort,
};

use std::sync::Arc;

use tracing::{info, warn};

use bot_core::error::BotResult;
use bot_core::state::Shared;

use api::{BotCommand, TelegramApi};
use commands::{handle, parse_command, telegram_role};

/// The Telegram control bot.
pub struct TelegramBot {
    state: Shared,
    api: TelegramApi,
    alert_chat_id: Option<i64>,
    /// Optional trade desk (GAP-MAP v2 P2): when attached, /buy and /sell
    /// become available behind inline-keyboard confirmations; when absent
    /// those commands reply with a "trading not configured" notice and the
    /// bot stays read-only exactly like before.
    trade_desk: Option<Arc<commands::TradeDesk>>,
    /// Optional consent-gated trade console (BATCH 04). When attached it takes
    /// priority over `trade_desk` for `/buy`, `/sell`, `/consent`, `/confirm`,
    /// `/cancel` and `/pending`.
    trade_console: Option<Arc<commands::TradeConsole>>,
    /// Optional durable per-user UX settings store (server wiring). When
    /// absent the bot uses the in-memory store; a durable backend failure is
    /// surfaced honestly by the UX, never silently defaulted.
    settings_store: Option<Arc<dyn settings::SettingsStore>>,
    /// Optional read-only market-data source for `/panel`.
    panel_source: Option<Arc<dyn panel::PanelDataSource>>,
    /// Optional account-menu context (Part A batch 19). Without it the main
    /// menu shows no account buttons and every account tap is refused.
    menu_context: Option<Arc<dyn ux::MenuContext>>,
}

impl TelegramBot {
    /// Build the bot. Reads the token from the configured environment variable.
    /// Returns `Ok(None)` when no token is configured (module disabled).
    pub async fn new(state: Shared) -> BotResult<Option<Self>> {
        let cfg = state.config_snapshot().await;
        let tg = cfg.telegram.clone();
        if !tg.enabled {
            info!("telegram module disabled in config");
            return Ok(None);
        }
        let token = std::env::var(&tg.bot_token_env).unwrap_or_default();
        let token = token.trim();
        if token.is_empty() {
            warn!(
                env = %tg.bot_token_env,
                "no telegram bot token in environment; control bot disabled"
            );
            return Ok(None);
        }
        let api = TelegramApi::new(token)?;
        let alert_chat_id = tg
            .alert_chat_id
            .or_else(|| tg.allowed_chat_ids.first().copied());
        Ok(Some(TelegramBot {
            state,
            api,
            alert_chat_id,
            trade_desk: None,
            trade_console: None,
            settings_store: None,
            panel_source: None,
            menu_context: None,
        }))
    }

    /// Build a bot around an explicit [`TelegramApi`] (a token-free entry point
    /// for embeddings and for the end-to-end dispatcher tests, which point the
    /// client at a local stand-in server instead of Telegram).
    pub fn from_api(state: Shared, api: TelegramApi, alert_chat_id: Option<i64>) -> Self {
        Self {
            state,
            api,
            alert_chat_id,
            trade_desk: None,
            trade_console: None,
            settings_store: None,
            panel_source: None,
            menu_context: None,
        }
    }

    /// Attach a durable per-user settings store (server wiring). The UX
    /// refuses actions honestly when this backend cannot read or write.
    #[must_use]
    pub fn with_settings_store(mut self, store: Arc<dyn settings::SettingsStore>) -> Self {
        self.settings_store = Some(store);
        self
    }

    /// Attach a read-only market-data source for the token panel.
    #[must_use]
    pub fn with_panel_source(mut self, source: Arc<dyn panel::PanelDataSource>) -> Self {
        self.panel_source = Some(source);
        self
    }

    /// Attach the account-menu context (Part A batch 19): the port the
    /// wallets/positions/orders/copy/snipe/referral menus read from, and the
    /// chat-to-organization resolution that keeps them tenant-scoped.
    #[must_use]
    pub fn with_menu_context(mut self, ctx: Arc<dyn ux::MenuContext>) -> Self {
        self.menu_context = Some(ctx);
        self
    }

    /// Attach the trade desk (server wiring supplies the executor and the
    /// tenant chat bindings).
    #[must_use]
    pub fn with_trade_desk(mut self, desk: Arc<commands::TradeDesk>) -> Self {
        self.trade_desk = Some(desk);
        self
    }

    /// Attach the consent-gated trade console (BATCH 04). Server wiring supplies
    /// the [`trade_port::TradeCommandPort`] implementation and the chat links.
    #[must_use]
    pub fn with_trade_console(mut self, console: Arc<commands::TradeConsole>) -> Self {
        self.trade_console = Some(console);
        self
    }

    /// The API client this bot uses (read-only borrow; used by tests to assert
    /// which base URL is in force).
    pub fn api(&self) -> &TelegramApi {
        &self.api
    }

    /// Run the control bot: register commands, start alerting, then poll.
    pub async fn run(&self) -> BotResult<()> {
        self.state
            .set_running(bot_core::models::BotModule::Telegram, true, true)
            .await;

        // Ensure long polling receives updates (no webhook set).
        if let Err(e) = self.api.delete_webhook().await {
            warn!(error = %e, "deleteWebhook failed (continuing)");
        }
        if let Err(e) = self.api.set_my_commands(&menu()).await {
            warn!(error = %e, "setMyCommands failed (continuing)");
        }

        // Alert forwarder.
        if let Some(chat_id) = self.alert_chat_id {
            let state = self.state.clone();
            let api = self.api.clone();
            tokio::spawn(async move {
                alerts::run_alert_forwarder(state, api, chat_id).await;
            });
            info!(chat_id, "telegram alerts forwarding");
        } else {
            warn!("no alert chat id configured; alerts disabled");
        }

        let cfg = self.state.config_snapshot().await;
        let poll_timeout = cfg.telegram.poll_interval_secs.clamp(5, 60);
        // Part A batch 7: the UX surface (i18n, settings, menus, panel, signed
        // callbacks). Built once from the startup config; an invalid shared
        // trade secret fails closed here rather than silently downgrading.
        let settings_store: Arc<dyn settings::SettingsStore> = self
            .settings_store
            .clone()
            .unwrap_or_else(|| Arc::new(settings::MemorySettingsStore::new()));
        let mut ux = ux::Ux::new(settings_store, cfg.telegram.callback_rate_limit_per_min)
            .map_err(bot_core::error::BotError::config)?;
        if let Some(source) = &self.panel_source {
            ux = ux.with_panel_source(Arc::clone(source));
        }
        if let Some(ctx) = &self.menu_context {
            ux = ux.with_menu_context(Arc::clone(ctx));
        }
        let ux = std::sync::Arc::new(ux);
        info!("telegram control bot polling for commands");

        let mut offset: i64 = 0;
        loop {
            // Shutdown-aware long poll: SIGTERM does not wait out the poll.
            let result = tokio::select! {
                r = self.api.get_updates(offset, poll_timeout) => r,
                _ = self.state.wait_shutdown() => {
                    info!("module 5 (telegram) stopping (shutdown)");
                    break Ok(());
                }
            };
            let updates = match result {
                Ok(u) => u,
                Err(e) => {
                    warn!(error = %e, "getUpdates failed; backing off");
                    self.state
                        .record_error(bot_core::models::BotModule::Telegram, &e.to_string())
                        .await;
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    continue;
                }
            };

            for update in updates {
                offset = update.update_id + 1;
                // Inline-keyboard taps (trade confirmations) first — they
                // carry no message text and must never fall through.
                if let Some(query) = update.callback_query.clone() {
                    self.handle_callback_query(&query, &ux).await;
                    continue;
                }
                let Some(message) = update.message else {
                    continue;
                };
                let Some(text) = message.text.clone() else {
                    continue;
                };
                let chat_id = message.chat.id;
                let user_id = message.from.as_ref().map(|u| u.id);

                let cfg = self.state.config_snapshot().await;
                let tg = cfg.telegram.clone();
                if !tg.enabled {
                    continue;
                }

                // Echo the command into the event log.
                let Some(role) = telegram_role(chat_id, user_id, &tg) else {
                    warn!(chat_id, user_id = ?user_id, "unauthorized telegram command attempt");
                    let _ = self
                        .api
                        .send_message(
                            chat_id,
                            "⛔ You are not authorized to control this bot.",
                            Some(&tg.parse_mode),
                        )
                        .await;
                    self.state
                        .events
                        .publish(bot_core::events::AppEvent::Command {
                            ts: chrono::Utc::now(),
                            chat_id,
                            user_id,
                            text: text.clone(),
                            accepted: false,
                            response: None,
                        });
                    continue;
                };
                self.state
                    .events
                    .publish(bot_core::events::AppEvent::Command {
                        ts: chrono::Utc::now(),
                        chat_id,
                        user_id,
                        text: text.clone(),
                        accepted: true,
                        response: None,
                    });

                // Part A batch 7: UX commands (/menu, /language, /settings,
                // /panel) are intercepted here. They never move money and
                // never touch the trade console; anything else falls through
                // to the pre-existing dispatcher unchanged.
                if let Some(ux_cmd) = ux::parse_ux_command(&text, &tg.prefix) {
                    let reply = ux
                        .handle_command(
                            ux_cmd,
                            chat_id,
                            user_id.unwrap_or(0),
                            &tg,
                            chrono::Utc::now().timestamp(),
                        )
                        .await;
                    self.send_ux_reply(chat_id, &reply, &tg.parse_mode).await;
                    continue;
                }
                // Part A batch 19 (A075): a bare mint or an accepted
                // token-page link opens the panel without a /panel prefix.
                // This runs AFTER the UX commands and only for text that is
                // not a command, so the consent flow, the trade desk and
                // every existing command keep their exact meaning. A paste
                // that the parser refuses still gets an explained reply.
                if commands::is_free_text_paste(&text, &tg.prefix) {
                    let paste = text.trim().trim_start_matches(tg.prefix.trim()).trim();
                    let reply = ux
                        .handle_command(
                            ux::UxCommand::Panel(Some(paste.to_string())),
                            chat_id,
                            user_id.unwrap_or(0),
                            &tg,
                            chrono::Utc::now().timestamp(),
                        )
                        .await;
                    self.send_ux_reply(chat_id, &reply, &tg.parse_mode).await;
                    continue;
                }
                let command = parse_command(&text, &tg.prefix);
                // BATCH 04: the consent-gated console takes priority for the
                // commands it owns when it is attached. Everything else falls
                // through to the pre-existing handlers unchanged.
                if let Some(console) = &self.trade_console {
                    if commands::is_console_command(&command) {
                        let reply = console
                            .handle(command, role, chat_id, user_id, chrono::Utc::now())
                            .await;
                        if let Some(reply) = reply {
                            self.send_console_reply(chat_id, &reply, console.parse_mode())
                                .await;
                        }
                        continue;
                    }
                }
                // Trade commands go through the desk when one is attached
                // (they need the session + confirmation keyboard).
                if matches!(
                    command,
                    commands::Command::Buy { .. }
                        | commands::Command::Sell { .. }
                        | commands::Command::Limit
                ) {
                    match &self.trade_desk {
                        Some(desk) => {
                            let now = chrono::Utc::now();
                            desk.prune(now).await;
                            let reply = commands::handle_trade_command(
                                desk,
                                &self.state,
                                command,
                                role,
                                chat_id,
                                user_id.unwrap_or(0),
                                now,
                            )
                            .await;
                            if let Some(tr) = reply {
                                self.send_trade_reply(chat_id, &tr, &tg.parse_mode).await;
                            }
                            continue;
                        }
                        None => {
                            let _ = self
                                .api
                                .send_message(
                                    chat_id,
                                    "⚠️ Telegram trading is not configured on this deployment.",
                                    Some(&tg.parse_mode),
                                )
                                .await;
                            continue;
                        }
                    }
                }
                let reply = handle(&self.state, command, role).await;
                if reply.is_empty() {
                    continue;
                }
                if let Err(e) = self
                    .api
                    .send_message(chat_id, &reply, Some(&tg.parse_mode))
                    .await
                {
                    warn!(error = %e, "failed to send command reply");
                }
            }
        }
    }
}

impl TelegramBot {
    /// Resolve one inline-keyboard tap. UX navigation buttons (Part A batch
    /// 7) are tried first; a payload that is not ours falls through to the
    /// trade desk exactly as before.
    async fn handle_callback_query(&self, query: &api::CallbackQuery, ux: &ux::Ux) {
        let Some(data) = query.data.clone() else {
            return;
        };
        let user_id = query.from.as_ref().map(|u| u.id).unwrap_or(0);
        // UX callbacks edit the TAPPER's own per-user settings and re-render
        // menus; they never move money. A foreign payload falls through.
        if let Some(chat_id) = query.message.as_ref().map(|m| m.chat.id) {
            let cfg = self.state.config_snapshot().await;
            let outcome = ux
                .handle_callback(
                    &data,
                    chat_id,
                    user_id,
                    &cfg.telegram,
                    chrono::Utc::now().timestamp(),
                )
                .await;
            match outcome {
                ux::UxCallbackOutcome::NotOurs => { /* fall through to the desk */ }
                ux::UxCallbackOutcome::Denied { toast } => {
                    let _ = self.api.answer_callback_query(&query.id, &toast).await;
                    return;
                }
                ux::UxCallbackOutcome::Handled { toast, reply } => {
                    let _ = self.api.answer_callback_query(&query.id, &toast).await;
                    self.send_ux_reply(chat_id, &reply, &cfg.telegram.parse_mode)
                        .await;
                    return;
                }
            }
        }
        let Some(desk) = &self.trade_desk else {
            // Keyboard from a desk that no longer exists (restart): ack it
            // so the client spinner stops.
            let _ = self
                .api
                .answer_callback_query(&query.id, "This confirmation is no longer valid.")
                .await;
            return;
        };
        let (toast, follow_up) = desk
            .resolve_callback(&data, user_id, chrono::Utc::now())
            .await;
        if let Err(e) = self.api.answer_callback_query(&query.id, &toast).await {
            warn!(error = %e, "answerCallbackQuery failed");
        }
        if let Some(reply) = follow_up {
            let chat_id = query.message.as_ref().map(|m| m.chat.id);
            if let Some(chat_id) = chat_id {
                let cfg = self.state.config_snapshot().await;
                self.send_trade_reply(chat_id, &reply, &cfg.telegram.parse_mode)
                    .await;
            }
        }
    }

    /// Send a trade-console reply. Console replies are always MarkdownV2 and
    /// already fully escaped by [`commands::reply`].
    async fn send_console_reply(&self, chat_id: i64, reply: &commands::reply::Reply, mode: &str) {
        if let Err(e) = self
            .api
            .send_message(chat_id, &reply.markdown_v2(), Some(mode))
            .await
        {
            warn!(error = %e, "failed to send trade console reply");
        }
    }

    /// Send a trade reply, attaching the confirmation keyboard when present.
    async fn send_trade_reply(&self, chat_id: i64, reply: &commands::TradeReply, parse_mode: &str) {
        let result = match &reply.keyboard {
            Some(kb) => {
                self.api
                    .send_message_with_keyboard(chat_id, &reply.text, Some(parse_mode), kb)
                    .await
            }
            None => {
                self.api
                    .send_message(chat_id, &reply.text, Some(parse_mode))
                    .await
            }
        };
        if let Err(e) = result {
            warn!(error = %e, "failed to send trade reply");
        }
    }

    /// Send a UX reply (Part A batch 7), attaching its keyboard when present.
    async fn send_ux_reply(&self, chat_id: i64, reply: &ux::UxReply, parse_mode: &str) {
        let result = match &reply.keyboard {
            Some(kb) => {
                self.api
                    .send_message_with_keyboard(chat_id, &reply.text, Some(parse_mode), kb)
                    .await
            }
            None => {
                self.api
                    .send_message(chat_id, &reply.text, Some(parse_mode))
                    .await
            }
        };
        if let Err(e) = result {
            warn!(error = %e, "failed to send UX reply");
        }
    }
}

/// The `/`-menu shown in Telegram clients.
pub fn menu() -> Vec<BotCommand> {
    vec![
        BotCommand {
            command: "status".into(),
            description: "All modules, PnL, kill switch".into(),
        },
        BotCommand {
            command: "on".into(),
            description: "Enable a module (or all)".into(),
        },
        BotCommand {
            command: "off".into(),
            description: "Disable a module (or all)".into(),
        },
        BotCommand {
            command: "kill".into(),
            description: "Engage the kill switch".into(),
        },
        BotCommand {
            command: "resume".into(),
            description: "Clear the kill switch".into(),
        },
        BotCommand {
            command: "positions".into(),
            description: "Open positions".into(),
        },
        BotCommand {
            command: "trades".into(),
            description: "Recent fills".into(),
        },
        BotCommand {
            command: "pnl".into(),
            description: "Realized/unrealized PnL".into(),
        },
        BotCommand {
            command: "balance".into(),
            description: "Wallet balances".into(),
        },
        BotCommand {
            command: "mode".into(),
            description: "Show/set paper|simulate|live".into(),
        },
        BotCommand {
            command: "config".into(),
            description: "Key configuration".into(),
        },
        BotCommand {
            command: "buy".into(),
            description: "Buy: /buy <mint> <sol> (keyboard confirm)".into(),
        },
        BotCommand {
            command: "sell".into(),
            description: "Sell: /sell <mint> <percent> (keyboard confirm)".into(),
        },
        BotCommand {
            command: "snipe".into(),
            description: "Toggle the sniper module on|off".into(),
        },
        BotCommand {
            command: "wallets".into(),
            description: "Configured wallets + balances".into(),
        },
        BotCommand {
            command: "limit".into(),
            description: "This chat's trade limits and usage".into(),
        },
        BotCommand {
            command: "consent".into(),
            description: "Grant|status|revoke trade consent".into(),
        },
        BotCommand {
            command: "confirm".into(),
            description: "Confirm a pending trade by nonce".into(),
        },
        BotCommand {
            command: "pending".into(),
            description: "Pending trade commands".into(),
        },
        BotCommand {
            command: "menu".into(),
            description: "Open the control menu (buttons)".into(),
        },
        BotCommand {
            command: "language".into(),
            description: "UI language: /language en|bn".into(),
        },
        BotCommand {
            command: "settings".into(),
            description: "Your UX settings (language, alerts, slippage)".into(),
        },
        BotCommand {
            command: "panel".into(),
            description: "Token card: /panel <mint> (read-only)".into(),
        },
        BotCommand {
            command: "help".into(),
            description: "Show this help".into(),
        },
    ]
}

/// Convenience for the server binary: build + run if a token is present.
pub async fn spawn(state: Shared) -> BotResult<Option<tokio::task::JoinHandle<()>>> {
    spawn_with_console(state, None, None).await
}

/// Spawn the bot with an optional consent-gated trade console attached
/// (Batch 07 server wiring).
///
/// `tenant_org` binds the PostgreSQL RLS tenant for the whole bot task:
/// the console's stores run on the application pool, whose checkout hook
/// takes `app.org_id` from the task-local tenant, and Tokio task-locals
/// do not propagate into `tokio::spawn` — so the scope wraps the spawned
/// future itself. Pass the deployment organization when a console is
/// attached; without a tenant the stores stay fail-closed under RLS.
pub async fn spawn_with_console(
    state: Shared,
    console: Option<Arc<commands::TradeConsole>>,
    tenant_org: Option<uuid::Uuid>,
) -> BotResult<Option<tokio::task::JoinHandle<()>>> {
    spawn_with_services(state, console, tenant_org, None, None).await
}

/// Spawn the bot with optional durable UX settings and a read-only panel
/// market-data source attached (Part A batch 11 server wiring). The tenant
/// RLS scope wraps the whole spawned future exactly as [`spawn_with_console`].
pub async fn spawn_with_services(
    state: Shared,
    console: Option<Arc<commands::TradeConsole>>,
    tenant_org: Option<uuid::Uuid>,
    settings_store: Option<Arc<dyn settings::SettingsStore>>,
    panel_source: Option<Arc<dyn panel::PanelDataSource>>,
) -> BotResult<Option<tokio::task::JoinHandle<()>>> {
    match TelegramBot::new(state.clone()).await? {
        Some(mut bot) => {
            if let Some(console) = console {
                bot = bot.with_trade_console(console);
            }
            if let Some(store) = settings_store {
                bot = bot.with_settings_store(store);
            }
            if let Some(source) = panel_source {
                bot = bot.with_panel_source(source);
            }
            let bot = Arc::new(bot);
            let handle = tokio::spawn(async move {
                let run = async move {
                    if let Err(e) = bot.run().await {
                        warn!(error = %e, "telegram bot stopped");
                    }
                };
                match tenant_org {
                    Some(org) => {
                        bot_core::tenant::rls_context::scope_tenant_context(org, run).await
                    }
                    None => run.await,
                }
            });
            Ok(Some(handle))
        }
        None => Ok(None),
    }
}

/// Test-only serialization for the process-global `TELEGRAM_TRADE_SECRET`.
///
/// Batch 15 found a REAL flake here, not a hypothetical one:
/// `callbacks::tests::env_loading_accepts_hex_and_rejects_junk` sets that env
/// var to `"zzzz"` and `"00ff"` to prove fail-closed parsing, while every
/// `ux::tests` case builds `Ux::new(..).unwrap()`, which reads the SAME var via
/// `UxSigner::from_env_or_random()`. A neighbour's junk value makes that
/// constructor return `Err`, so the `unwrap()` panics. Two modules, one test
/// binary, one shared variable.
///
/// Both the mutator and every reader hold this lock for their WHOLE body. A
/// tokio mutex so async tests may hold it across `.await` without tripping
/// `clippy::await_holding_lock`; sync tests use `blocking_lock()`. This binary
/// is its own process, so a crate-root lock is exactly the right scope.
#[cfg(test)]
pub(crate) mod test_env {
    pub static PROCESS_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_has_the_core_commands() {
        let cmds = menu();
        let names: Vec<&str> = cmds.iter().map(|c| c.command.as_str()).collect();
        for expected in [
            "status", "on", "off", "kill", "resume", "mode", "help", "buy", "sell", "snipe",
            "wallets", "limit",
        ] {
            assert!(names.contains(&expected), "menu missing {expected}");
        }
    }
}

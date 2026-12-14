#![forbid(unsafe_code)]
#![recursion_limit = "1024"]
#![allow(dead_code)]
#![allow(clippy::result_large_err)]
//! sniper-suite — the control-plane binary.
//!
//! Loads config, opens the optional persistence backends (PostgreSQL,
//! Redis), builds the shared state + dedup + OMS + audit + auth layers,
//! spawns each enabled trading module (1 sniper, 2 copy, 3 polymarket,
//! 5 telegram) on its own task, runs the recovery/reconciliation workers,
//! and serves the Axum REST + WebSocket + dashboard control plane.
//! Module 4 (the staking program) is an on-chain program managed
//! separately; the server exposes its config but does not run it as a task.
//!
//! Shutdown is orchestrated: SIGTERM/SIGINT → coordinator → HTTP stops
//! accepting → module loops drain → journals flush → workers stop → pools
//! close, each phase under its own deadline.
//!
//! Everything defaults to **paper** trading: no transaction is broadcast
//! unless `execution.mode = "live"` and `execution.allow_live_trading = true`.

mod accounting;
mod api;
pub mod backup;
mod dashboard;
pub mod email;
mod ha;
pub mod module_runtime;
mod obs;
pub mod openapi_control_plane_surface;
pub mod openapi_team_security;
pub mod openapi_trading_data_plane;
pub mod ops;
mod persist;
pub mod provisioning;
mod recon;
mod reservation_chain;
pub mod runtime_registry;
pub mod saas;
pub mod telegram_trade_port;
pub mod telegram_trade_store_pg;
pub mod tenant;
pub mod tenant_background;
pub mod tenant_config;
pub mod tenant_observability;
pub mod tenant_streams;
pub mod trading_data_plane;
// TASK 7B — response-header hardening and the authenticated, tenant-scoped
// event stream. The two files live under src/security/; this inline parent
// module keeps the mandated file tree (no extra security/mod.rs).
// BATCH — production-safe CORS and reusable tenant-context extraction.
mod security {
    pub mod cors_policy;
    pub mod headers;
    pub mod legacy_websocket_guard;
    pub mod security_headers;
    pub mod tenant_context;
    pub mod websocket;
}
pub mod solana {
    pub mod connection_contract;
    pub mod geyser_contract;
}
pub mod staking {
    pub mod deployment_contract;
    pub mod validator_contract;
}
#[cfg(test)]
pub(crate) mod test_env {
    /// ONE lock for every test in this binary that reads or writes a
    /// process-global environment variable (billing opt-ins, custody
    /// credentials, live flags, provider keys, Geyser/public-base-URL config).
    ///
    /// `std::env` is process-wide, so two such tests running concurrently can
    /// observe each other's writes. Batch 12 saw this as a
    /// `paddle_handles_missing_url` flake; batch 13 guarded the billing family;
    /// batch 15 unified the custody family onto the SAME lock, because the
    /// `network_policy` canary clears `LIVE_CUSTODY`/`DEPLOYMENT_SMOKE_LIVE`/
    /// `STAKING_E2E` too — two separate locks could not prevent that race.
    ///
    /// Held for the WHOLE test body, not just around the mutation (the older
    /// `custody::test_support::ENV_LOCK` only covered the mutation, which let a
    /// reader observe a neighbour's value mid-test). A tokio mutex lets an async
    /// guard cross `.await` without tripping `clippy::await_holding_lock`; sync
    /// tests use `blocking_lock()`.
    ///
    /// Declared in both crate roots (lib and bin) because these modules compile
    /// into each. Each test binary is its own process, so each gets its own
    /// lock — exactly the scope of the environment it guards. Integration tests
    /// under `tests/` are separate binaries and declare a file-local lock.
    pub static PROCESS_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
}

pub mod billing {
    pub mod live_provider_contract;
    pub mod live_provider_fixture;
    pub mod paddle_adapter;
    pub mod provider_registry;
    pub mod stripe_adapter;
}
pub mod custody;
mod ws;

use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use bot_core::audit::AuditTrail;
use bot_core::auth::{sha256_hex, Authenticator, RateLimiter};
use bot_core::config::{AppConfig, Config, ObservabilityConfig};
use bot_core::dedup::{DedupBackend, DedupStore};
use bot_core::error::BotResult;
use bot_core::events::AppEvent;
use bot_core::lifecycle::{install_signal_handlers, Shutdown};
use bot_core::models::{BotModule, ExecutionMode};
use bot_core::obs::health::HealthRegistry;
use bot_core::oms::OrderManager;
use bot_core::state::AppState;

use solana_kit::rpc::Rpc;
use solana_kit::signer::{build_signer_registry, SignerRegistry};
use solana_kit::tokens::Wallet;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ---- config (loaded first so it can drive log level/format) ----------
    // Configuration errors must never reset security settings to defaults.
    let app = AppConfig::load()?;
    let cfg = app.raw.clone();
    init_tracing(&cfg.observability);
    let environment = std::env::var("SNIPER_ENVIRONMENT").unwrap_or_else(|_| "development".into());
    let live_billing = std::env::var("LIVE_BILLING").is_ok_and(|value| value == "1");
    let migration_only = migrate_only_requested();
    let webhook_key = std::env::var("WEBHOOK_SECRET_ENCRYPTION_KEY").ok();
    let preflight_checks = if migration_only {
        ops::deployment_preflight::migration_security_checks(&cfg, &environment)
    } else {
        ops::deployment_preflight::startup_security_checks(
            &cfg,
            &environment,
            live_billing,
            webhook_key.as_deref(),
        )
    };
    for check in preflight_checks {
        match check.status {
            ops::deployment_preflight::PreflightStatus::Block => {
                anyhow::bail!("startup preflight failed: {}: {}", check.name, check.detail);
            }
            ops::deployment_preflight::PreflightStatus::Warn => {
                warn!(check = %check.name, detail = %check.detail, "startup preflight");
            }
            ops::deployment_preflight::PreflightStatus::Pass => {}
        }
    }

    for w in &app.warnings {
        warn!(warning = %w, "config");
    }

    // Inject secrets from config into the environment so modules that read
    // their key material from env (telegram token, polygon key) find it. Env
    // values already present win over config, letting operators override.
    seed_secret_env(&cfg);

    // ---- `--migrate-only`: apply the schema, then exit --------------------
    // Production sets DATABASE_AUTO_MIGRATE=false so that five replicas
    // rolling at once do not race each other through the migrator. The
    // schema is instead advanced ONCE, by this mode, from the very image
    // about to be deployed (scripts/deploy-release.sh step 3). Running the
    // migration from the deployed build is the point: a schema advanced by
    // some other binary is a schema nobody verified against this one.
    if migration_only {
        return run_migrations_only(&cfg).await;
    }

    // ---- lifecycle --------------------------------------------------------
    let shutdown = Shutdown::new();
    install_signal_handlers(shutdown.clone());

    // ---- core -------------------------------------------------------------
    let state = AppState::new(app);
    state.attach_shutdown(shutdown.clone());
    let rpc = Rpc::new(&cfg.network)?;
    let wallet = Arc::new(load_wallet(&cfg)?);

    // ---- signing subsystem (key-custody boundary) ---------------------------
    // Fails startup (never falls back) when the configured provider is not
    // supported by this build or a configured identity cannot be resolved.
    // Registers the primary trading wallet plus every [[signing.identities]]
    // entry; logs identity -> pubkey pairs (public information only).
    let signers = Arc::new(build_signer_registry(&cfg, Arc::clone(&wallet))?);

    // Seed demo balances in paper mode so sizing works with no funds.
    if cfg.execution.mode == ExecutionMode::Paper {
        state.set_balances(Some(10.0), Some(1000.0)).await;
    }

    // ---- persistence backends (optional, degrade loudly) -------------------
    let db = bot_core::db::open(&cfg.database).await?.map(Arc::new);
    let redis = bot_core::redis_kv::open(&cfg.redis).await?;
    let email_config = crate::email::EmailConfig::from_env()?;

    // Dedup facade: L1 memory always; L2 per config.
    let dedup_backend = DedupBackend::parse(&cfg.storage.dedup_backend);
    let dedup_ttl = if dedup_backend == DedupBackend::Redis {
        cfg.redis.dedup_ttl_secs
    } else {
        cfg.storage.dedup_ttl_secs
    };
    let dedup = DedupStore::new(
        dedup_backend,
        redis.clone(),
        db.clone(),
        Duration::from_secs(dedup_ttl),
        cfg.storage.max_dedup_entries,
    );
    state.attach_dedup(dedup.clone());

    // OMS ledger (bounded mirror + DB durability when attached).
    let orders = OrderManager::new(db.clone(), cfg.storage.max_dedup_entries.max(1024));
    state.attach_orders(orders.clone());

    // TASK 5 — global ledger + global risk journals (Postgres when attached,
    // memory otherwise). Installed BEFORE restore / modules so no financial
    // event or decision can be booked against the wrong journal.
    accounting::attach(&state, db.as_ref()).await;

    // Part A §B — realized platform revenue poster. Installed BEFORE modules
    // so a confirmed fee can never be recognized against a missing poster.
    // `enabled = false` (the default) still attaches a poster: every attempt
    // is then an explicit `skipped:disabled`, never a silent drop. With no
    // database the sink is absent and attempts report `skipped:no_store`.
    {
        use bot_core::billing::revenue::{DbRevenueSink, RevenuePoster, RevenueSink};
        let sink = db
            .clone()
            .map(|db| Arc::new(DbRevenueSink::new(db)) as Arc<dyn RevenueSink>);
        let poster = RevenuePoster::new(&cfg.platform_revenue, sink, state.events.clone());
        if poster.enabled() {
            tracing::info!(
                post_paper = cfg.platform_revenue.post_paper,
                "platform revenue recognition ENABLED (realized evidence only)"
            );
        }
        state.attach_revenue(Arc::new(poster));
    }

    // Part A §C — deployment tracked-wallet registry (0084). Attached when a
    // database exists; the copy feed consults it only when
    // `copy.wallet_tracker.enabled` is on. Without a database the feed uses
    // the configured `copy.wallets` list alone (explicit, never invented).
    if let Some(db) = db.clone() {
        state.attach_wallet_tracker(Arc::new(
            bot_core::trading_repository::wallet_tracker::DeploymentWalletTracker::new(db.clone()),
        ));
        state.attach_feed_retry(Arc::new(bot_core::db::feed_retry::FeedRetryRepo::new(db)));
    }

    // TASK 6 — HA store (workers, leases with fencing, durable cursors,
    // recovery journal). Installed BEFORE registration and recovery.
    ha::attach(&state, db.as_ref()).await;

    // Audit trail (hash-chained when the DB is attached).
    let audit = AuditTrail::new(db.clone(), state.events.clone());

    // Execution lifecycle ledger → durable rows (when the DB is attached) +
    // audit records for every money-relevant transition. Installed BEFORE
    // restore/modules so no transition can be missed.
    persist::ExecutionLedgerSink::new(db.clone(), audit.clone())
        .install()
        .await;

    // ---- distributed execution ownership (Prompt 3 §B/§C/§D/§K) -----------
    // Store authority: Postgres (authoritative, durable audit) > Redis
    // (leases only, used when no DB) > Memory (process-local: single
    // instance / paper only — NEVER an HA safety mechanism).
    let claim_store: Arc<dyn bot_core::ownership::ClaimStore> = if let Some(d) = &db {
        Arc::new(bot_core::db::claims::PostgresClaimStore::new(d.clone()))
    } else if let Some(kv) = &redis {
        bot_core::redis_ownership::redis_claim_store(kv.clone())
    } else {
        warn!(
            "no shared ownership backend ([database] and [redis] both off) — using PROCESS-LOCAL              execution claims; run EXACTLY ONE replica in this configuration"
        );
        Arc::new(bot_core::ownership::MemoryClaimStore::new())
    };
    if claim_store.backend() == "memory" && cfg.execution.mode == ExecutionMode::Live {
        warn!(
            "LIVE trading on a PROCESS-LOCAL ownership store: a multi-replica deployment WILL              double-execute. Configure [database] (authoritative) or [redis] before scaling out."
        );
    }
    let ownership = Arc::new(bot_core::ownership::OwnershipRegistry::new(
        claim_store,
        state.replica_id(),
        Duration::from_secs(cfg.ha.claim_lease_secs),
        Duration::from_secs(cfg.ha.claim_handoff_grace_secs),
    ));
    bot_core::obs::metrics::global()
        .gauge(
            "bot_replica_info",
            "Static replica identity gauge (always 1; labels carry the identity).",
            &[
                ("replica", state.replica_id()),
                ("backend", ownership.backend()),
            ],
        )
        .set(1);
    info!(
        replica = state.replica_id(),
        backend = ownership.backend(),
        lease_secs = cfg.ha.claim_lease_secs,
        handoff_grace_secs = cfg.ha.claim_handoff_grace_secs,
        "execution ownership registry ready"
    );

    // ---- runtime-flag propagation (§Q): kill switch + module gates --------
    let (flags_writer, flags_reader): (
        Arc<dyn bot_core::ownership::RuntimeFlagsWriter>,
        Arc<dyn bot_core::ownership::RuntimeFlagsReader>,
    ) = if let Some(d) = &db {
        let f = Arc::new(bot_core::db::claims::PostgresFlags::new(d.clone()));
        (f.clone(), f)
    } else if let Some(kv) = &redis {
        let f = Arc::new(bot_core::redis_ownership::RedisFlags::new(kv.clone()));
        (f.clone(), f)
    } else {
        let f = Arc::new(bot_core::ownership::MemoryFlags::default());
        (f.clone(), f)
    };
    state.attach_flags_writer(flags_writer);

    // Cluster-wide risk view (§Q gap closure): with Postgres attached, the
    // risk engine consults the shared positions table for open-position
    // capacity and today's realized PnL on every check, so global limits
    // converge within one query instead of within `[ha].book_sync_secs`.
    // Oracle failures fall back to the local view (risk never depends on
    // store availability).
    if let Some(d) = &db {
        state.attach_risk_oracle(Arc::new(bot_core::db::claims::PostgresRiskOracle::new(
            d.clone(),
        )));
        info!("global risk oracle attached (postgres): capacity + daily-loss converge per check");
    }

    // RBAC registry: None when no keys are configured anywhere (loopback
    // dev mode); otherwise the legacy key is auto-registered as owner.
    let authenticator = Authenticator::from_config(&cfg);
    let auth = if authenticator.len().await == 0 {
        None
    } else {
        Some(Arc::new(authenticator))
    };
    let limiter = RateLimiter::new(cfg.api.rate_limit_rpm);

    // JSONL journal (crash-safe history, always on).
    let store = match bot_core::storage::Store::open(&cfg.storage).await {
        Ok(s) => Some(s),
        Err(e) => {
            warn!(error = %e, "could not open the JSONL journal directory — continuing without it");
            None
        }
    };

    // ---- config versioning (durable deployments record what is running) ---
    if let Some(db) = &db {
        record_config_version(db, &cfg).await;
        register_wallet(db, &wallet).await;
    }

    // ---- restart recovery (BEFORE modules start trading) -------------------
    if let Some(db) = &db {
        persist::restore(db, &state).await;
    }
    // TASK 5 — rebuild the global ledger / risk state from the journal
    // against the restored positions (replay-safe; gaps reported, never
    // synthesised), then one reconciliation pass and the portfolio gauges.
    let accounting_report = accounting::recover(&state).await;
    state.events.publish(AppEvent::Lifecycle {
        ts: chrono::Utc::now(),
        message: format!("global ledger recovered: {}", accounting_report.summary()),
    });
    // TASK 6 — register this worker life and journal one deterministic
    // recovery action per unfinished order (§6). The venue has not been read
    // yet at this point, so nothing is ever finalized here: ambiguous work is
    // held for reconciliation, provably-unsent work is closed.
    let ambiguous_intents: Vec<String> = bot_core::execution::ledger()
        .open()
        .await
        .into_iter()
        .filter(|r| {
            matches!(
                r.state,
                bot_core::execution::ExecutionState::Submitted
                    | bot_core::execution::ExecutionState::Pending
            )
        })
        .map(|r| r.intent_id)
        .collect();
    let worker_state = ha::register_and_recover(
        &state,
        env!("CARGO_PKG_VERSION"),
        &ambiguous_intents,
        &accounting_report,
    )
    .await;
    info!(state = %worker_state, worker = %state.replica_id(), "worker ready");

    // ---- observability: event pump + state sampler ------------------------
    let health = Arc::new(HealthRegistry::new());
    obs::spawn_event_pump(state.clone(), bot_core::obs::metrics::global());
    obs::spawn_state_sampler(
        state.clone(),
        rpc.clone(),
        Arc::clone(&health),
        bot_core::obs::metrics::global(),
        Duration::from_millis(cfg.observability.sample_interval_ms),
    );
    obs::spawn_persistence_sampler(
        db.clone(),
        cfg.database.required,
        redis.clone(),
        cfg.redis.required,
        Arc::clone(&health),
        bot_core::obs::metrics::global(),
        Duration::from_secs(15),
    );

    // ---- journal + persistence pumps ---------------------------------------
    let mut pump_handles = Vec::new();
    if let Some(store) = &store {
        pump_handles.push(persist::JournalPump::spawn(
            store.clone(),
            state.clone(),
            shutdown.clone(),
        ));
    }
    if let Some(db) = &db {
        pump_handles.push(persist::PersistencePump::spawn(
            db.clone(),
            state.clone(),
            shutdown.clone(),
        ));
    }

    info!(
        mode = %cfg.execution.mode.as_str(),
        live_allowed = cfg.execution.live_allowed(),
        cluster = %cfg.network.cluster,
        wallet = %wallet.pubkey,
        database = if db.is_some() { "postgres" } else { "none" },
        redis = if redis.is_some() { "on" } else { "off" },
        dedup = dedup.backend().as_str(),
        auth_keys = auth.as_ref().map(|_a| "on").unwrap_or("off"),
        "starting sniper-suite"
    );
    state.events.publish(bot_core::events::AppEvent::Lifecycle {
        ts: chrono::Utc::now(),
        message: format!(
            "sniper-suite starting in {} mode",
            cfg.execution.mode.as_str()
        ),
    });
    audit
        .success("system", "startup", Some(cfg.execution.mode.as_str()))
        .await;

    // ---- recovery / reconciliation workers ---------------------------------
    let mut worker_handles = Vec::new();

    // ---- public market-data candle pump (batch 12) -------------------------
    // The WRITER half of `market_candles` (0083), which the Telegram panel
    // reads. No tape/chain adapter ships in this build: the ingress handle is
    // retained but idle, so nothing is aggregated or persisted until a
    // verified adapter offers observed trades. The pump never invents a tick.
    let mut _tape_ingest = None;
    if cfg.market_data.candles_enabled {
        let candle_sink = if cfg.market_data.persist {
            db.as_ref().map(|db| {
                Arc::new(bot_core::db::market_candles::MarketCandleRepo::new(
                    db.clone(),
                )) as Arc<dyn sniper_suite::market_data_pump::CandleSink>
            })
        } else {
            None
        };
        if cfg.market_data.persist && candle_sink.is_none() {
            warn!(
                "market_data.persist is on but no database is attached; \
                 candles stay in the in-memory ring only"
            );
        }
        match sniper_suite::market_data_pump::CandlePump::spawn(
            &cfg.market_data,
            candle_sink,
            shutdown.clone(),
        ) {
            Ok((ingest, handle)) => {
                pump_handles.push(handle);
                _tape_ingest = Some(ingest);
                info!(
                    persist = cfg.market_data.persist && db.is_some(),
                    "candle pump attached; awaiting a verified tape source (none ships in this build)"
                );
            }
            Err(e) => {
                anyhow::bail!("market_data candle pump could not start: {e}");
            }
        }
    }

    // ---- leader-discovery refresh (batch 12, ledger source batch 14) --------
    // The WRITER half of `leader_stats` (0085), which the authenticated
    // discovery API reads. The source is the PUBLIC integer leg ledger
    // `market_trade_legs` (0088) — org-neutral, no floats — paired by the pure
    // `round_trips::pair`. The chain observer that WRITES legs into that ledger
    // is still open, so until it runs the ledger is empty and the job honestly
    // reports `empty_observation` and writes nothing.
    if let Some(db) = &db {
        let stats_sink = Arc::new(bot_core::db::leader_stats::LeaderStatsRepo::new(db.clone()))
            as Arc<dyn sniper_suite::discovery_refresh::LeaderStatsSink>;
        let leg_source = Arc::new(
            sniper_suite::ledger_round_trip_source::LedgerRoundTripSource::from_db(
                db.clone(),
                bot_core::db::market_trade_legs::MAX_LEG_READ_LIMIT,
            ),
        ) as Arc<dyn sniper_suite::discovery_refresh::RoundTripSource>;
        if let Some(handle) = sniper_suite::discovery_refresh::DiscoveryRefresh::spawn(
            Some(leg_source),
            stats_sink,
            cfg.copy.discovery.clone(),
            shutdown.clone(),
        ) {
            worker_handles.push(handle);
        }
    }
    if email_config.enabled {
        if let Some(db_email) = db.as_ref() {
            let provider = email_config.build_provider()?;
            let dispatcher = std::sync::Arc::new(
                crate::email::outbox::OutboxDispatcher::new(
                    db_email.pool().clone(),
                    provider,
                    email_config.from_address.clone(),
                )
                .with_rate_limit(email_config.per_minute_limit),
            );
            info!("email outbox dispatcher enabled");
            worker_handles.push(tokio::spawn(
                dispatcher.run(Duration::from_secs(5), Some(shutdown.clone())),
            ));
        } else {
            warn!("email delivery enabled but PostgreSQL is unavailable; outbox dispatcher not started");
        }
    }
    if let Some(db) = &db {
        use bot_core::recovery::{run_maintenance, startup_reconcile, RecoveryWorker};
        use recon::{IntentTruth, PolymarketOrderTruth, SolanaPositionTruth, SolanaTxTruth};

        let mut worker = RecoveryWorker::new(db.clone(), shutdown.clone());
        worker.register(Arc::new(IntentTruth::new(db.clone())));
        worker.register(Arc::new(SolanaTxTruth::new(
            rpc.clone(),
            state.clone(),
            db.clone(),
        )));
        worker.register(Arc::new(SolanaPositionTruth::new(
            rpc.clone(),
            state.clone(),
            db.clone(),
            wallet.pubkey.to_string(),
        )));
        if cfg.polymarket.enabled {
            if let Some(poly) = PolymarketOrderTruth::new(state.clone(), db.clone()).await {
                // Orders: CLOB status truth. Positions: settled CTF balance
                // truth (same PolyBot handle, same correction policy as the
                // Solana position source).
                worker.register(Arc::new(poly.position_truth()));
                worker.register(Arc::new(poly));
            }
        }
        let worker = Arc::new(worker);

        // ---- startup reconciliation gate (§H) ------------------------------
        // Resolve pending claims against external truth BEFORE any trading
        // module spawns, then disable the modules whose claims are still
        // unresolved: a module must never trade on state the venue has not
        // confirmed (e.g. book says 100 tokens, chain says 0).
        // Crash point C (§I): pre-broadcast intents never linked to a
        // signature become `intent` claims BEFORE the gate pass, so the gate
        // sees them and entry-gates their symbols. Anything still pending
        // from a previous life of this process is an orphan by definition.
        let orphans = bot_core::recovery::sweep_orphan_intents(db, Duration::from_secs(30)).await;
        if !orphans.is_empty() {
            warn!(
                count = orphans.len(),
                "orphaned pre-broadcast intents found at startup (ambiguous; gated, never resubmitted)"
            );
        }

        let report = startup_reconcile(
            &worker,
            cfg.recovery.startup_batch,
            Duration::from_secs(cfg.recovery.startup_reconcile_secs),
        )
        .await;
        state.set_recon_unresolved(report.unresolved.clone()).await;
        if cfg.recovery.block_modules_on_unresolved && report.total_unresolved() > 0 {
            block_for_unresolved(&state, db, &report.unresolved, &audit).await;
        }

        // TASK 6 — the venue/chain reconciliation worker is a CLUSTER
        // SINGLETON: exactly one worker may resolve claims, or two replicas
        // would race on the same reconciliation item. The lease is fenced
        // before every sweep; a worker that lost it steps down instead of
        // continuing to mutate shared state.
        {
            let w = worker.clone();
            worker_handles.push(
                ha::LeasedWorker::new(
                    state.clone(),
                    bot_core::ha::LeaseRole::Reconciliation,
                    Duration::from_secs(30),
                )
                .spawn(shutdown.clone(), move |_state, _guard| {
                    let w = w.clone();
                    async move {
                        w.run_once(32).await;
                    }
                }),
            );
        }

        // Keep the reconciliation backlog snapshot fresh for /api/status,
        // Telegram /status and the metrics gauge (60 s cadence, cheap count).
        {
            let db3 = db.clone();
            let state3 = state.clone();
            let shutdown3 = shutdown.clone();
            worker_handles.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(60));
                ticker.tick().await; // first tick is immediate — skip it
                loop {
                    tokio::select! {
                        _ = shutdown3.wait() => break,
                        _ = ticker.tick() => {
                            use bot_core::db::repo::ReconRepo;
                            match ReconRepo::new(db3.clone()).unresolved_counts(false).await {
                                Ok(rows) => {
                                    bot_core::obs::metrics::global()
                                        .gauge(
                                            "bot_reconciliation_unresolved",
                                            "Reconciliation claims not yet resolved, by kind.",
                                            &[],
                                        )
                                        .set(rows.iter().map(|(_, n)| *n).sum::<i64>().max(0));
                                    state3.set_recon_unresolved(rows).await;
                                    // Per-symbol gate refresh: claims resolved
                                    // since the last sample unblock their
                                    // symbols automatically; new claims gate.
                                    match ReconRepo::new(db3.clone())
                                        .list_unresolved_items(true, 1000)
                                        .await
                                    {
                                        Ok(items) => {
                                            let mut syms: Vec<String> = Vec::new();
                                            for (kind, subj) in &items {
                                                if let Some(sym) =
                                                    symbol_for_claim(&db3, &state3, kind, subj).await
                                                {
                                                    if !syms.contains(&sym) {
                                                        syms.push(sym);
                                                    }
                                                }
                                            }
                                            syms.sort();
                                            state3.set_blocked_symbols(syms).await;
                                        }
                                        Err(e) => warn!(error = %e, "symbol gate refresh failed"),
                                    }
                                    // Runtime orphans (e.g. a failed link write)
                                    // join the queue with a wider age floor so
                                    // in-flight broadcasts are never swept.
                                    bot_core::recovery::sweep_orphan_intents(
                                        &db3,
                                        Duration::from_secs(120),
                                    )
                                    .await;
                                }
                                Err(e) => warn!(error = %e, "recon backlog sample failed"),
                            }
                        }
                    }
                }
            }));
        }

        // Periodic position re-verification (§J): re-arm a claim for every
        // open LIVE Solana position so the worker re-compares book quantity
        // against the aggregated on-chain balance. reopen_resolved only
        // touches resolved rows — parked (failed) claims stay with operators
        // and in-flight claims keep their backoff.
        {
            let db4 = db.clone();
            let state4 = state.clone();
            let shutdown4 = shutdown.clone();
            let recheck = Duration::from_secs(cfg.recovery.position_recheck_interval_secs.max(30));
            // Polymarket positions are verifiable on-chain only through the
            // CTF reader; without `[polymarket].ctf_rpc_url` nothing could
            // ever resolve such a claim, so none is raised.
            let poly_chain_truth =
                cfg.polymarket.enabled && !cfg.polymarket.ctf_rpc_url.trim().is_empty();
            // TASK 6 — cluster singleton under the `state_sync` lease: the
            // sweep enqueues reconciliation claims, and N replicas would
            // enqueue the same ones N times.
            worker_handles.push(
                ha::LeasedWorker::new(state4.clone(), bot_core::ha::LeaseRole::StateSync, recheck)
                    .spawn(shutdown4.clone(), move |state4, _guard| {
                        let db4 = db4.clone();
                        async move {
                            use bot_core::db::repo::ReconRepo;
                            use bot_core::models::Venue;
                            {
                                let repo = ReconRepo::new(db4.clone());
                                let mut queued = 0usize;
                                for p in state4.open_positions().await {
                                    if p.mode != ExecutionMode::Live {
                                        continue; // paper/simulate have no chain truth
                                    }
                                    let kind = match p.venue {
                                        Venue::Paper => continue, // no chain truth
                                        Venue::PolymarketClob => {
                                            if !poly_chain_truth {
                                                continue; // no CTF reader configured
                                            }
                                            "polymarket_position" // settled ERC-1155 balance
                                        }
                                        _ => "position", // Solana token balance
                                    };
                                    let _ = repo.reopen_resolved(kind, &p.id).await;
                                    if repo.enqueue(kind, &p.id).await.is_ok() {
                                        queued += 1;
                                    }
                                }
                                if queued > 0 {
                                    debug!(queued, "positions queued for on-chain re-verification");
                                }
                            }
                        }
                    }),
            );
        }

        // Hourly housekeeping (dedup TTLs, idempotency keys, aged events).
        // TASK 6 — cluster singleton under the `recovery` lease: retention
        // deletes must run once, not once per replica.
        {
            let db2 = db.clone();
            worker_handles.push(
                ha::LeasedWorker::new(
                    state.clone(),
                    bot_core::ha::LeaseRole::Recovery,
                    Duration::from_secs(3600),
                )
                .spawn(shutdown.clone(), move |_state, _guard| {
                    let db2 = db2.clone();
                    async move {
                        run_maintenance(&db2, 30).await;
                    }
                }),
            );
        }
    }

    // Runtime-flag sync (§Q): converge kill switch / module gates across
    // replicas. Staleness rules live in `AppState::apply_flag_sync`
    // (kill ON immediate; OFF/flags only when the shared row is newer than
    // the last local decision). Store failures keep the local view (§K:
    // a stale local view is safer than a reset one) and are metered.
    {
        let state2 = state.clone();
        let shutdown2 = shutdown.clone();
        let every = Duration::from_secs(cfg.ha.flag_sync_secs.max(1));
        worker_handles.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(every);
            ticker.tick().await; // first tick is immediate — skip it
            loop {
                tokio::select! {
                    _ = shutdown2.wait() => break,
                    _ = ticker.tick() => {
                        match flags_reader.read_all().await {
                            Ok(rows) => {
                                state2.apply_flag_sync(&rows).await;
                            }
                            Err(e) => {
                                bot_core::obs::metrics::global()
                                    .counter(
                                        "bot_distributed_flag_sync_errors_total",
                                        "Runtime-flag sync failures (local view kept).",
                                        &[],
                                    )
                                    .inc();
                                debug!(error = %e, "flag sync read failed — keeping local view");
                            }
                        }
                    }
                }
            }
            info!("runtime-flag sync stopped");
        }));
    }

    // Position-book sync (§Q): converge risk capacity across replicas.
    // Merge rule: insert positions this replica has never seen; overwrite a
    // local row only when the DB row is NEWER and the local row is not
    // terminal (never resurrect locally closed positions).
    if let Some(db2) = db.clone() {
        let state2 = state.clone();
        let shutdown2 = shutdown.clone();
        let every = Duration::from_secs(cfg.ha.book_sync_secs.max(5));
        worker_handles.push(tokio::spawn(async move {
            use bot_core::db::repo::PositionRepo;
            let repo = PositionRepo::new(db2);
            let mut ticker = tokio::time::interval(every);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = shutdown2.wait() => break,
                    _ = ticker.tick() => {
                        match repo.list_open().await {
                            Ok(rows) => {
                                let (inserted, refreshed) = state2.merge_positions(rows).await;
                                if inserted + refreshed > 0 {
                                    debug!(inserted, refreshed, "position book synced from database");
                                }
                            }
                            Err(e) => {
                                debug!(error = %e, "book sync failed — keeping local view");
                            }
                        }
                    }
                }
            }
            info!("position book sync stopped");
        }));
    }

    // TASK 6 — worker heartbeat, stale-worker survey and readiness refresh.
    worker_handles.push(ha::spawn_heartbeat(
        state.clone(),
        shutdown.clone(),
        cfg.ha.heartbeat(),
    ));

    // TASK 5 + 6 — periodic accounting maintenance (flush pending journal
    // writes, reconcile module truth against the ledger, refresh gauges),
    // held by exactly ONE worker through the `accounting_maintenance`
    // singleton lease and fenced before every tick.
    if cfg.global_risk.accounting_reconcile_interval_secs > 0 {
        worker_handles.push(
            ha::LeasedWorker::new(
                state.clone(),
                bot_core::ha::LeaseRole::AccountingMaintenance,
                Duration::from_secs(cfg.global_risk.accounting_reconcile_interval_secs.max(5)),
            )
            .spawn(shutdown.clone(), |state, _guard| async move {
                accounting::maintenance_tick(&state).await;
            }),
        );
    }

    // Durable tenant lifecycle worker (P0-04).
    //
    // This used to spawn a task that logged "background worker started" and
    // then idled on an empty `select!` arm, so `tenant_lifecycle_jobs` rows
    // were never advanced by anything and a tenant close request stalled at
    // `requested` forever (visible only as a log line claiming the opposite).
    // It now drains due jobs, one phase per tick, and parks them at the first
    // phase this build cannot perform unattended.
    match db.clone() {
        Some(db_lc) => {
            let shutdown_lc = shutdown.clone();
            let config_lc = crate::provisioning::lifecycle_worker::LifecycleWorkerConfig::default();
            let poll_dur = config_lc
                .poll_interval
                .to_std()
                .unwrap_or(std::time::Duration::from_secs(5));
            worker_handles.push(tokio::spawn(async move {
                info!(
                    role = "tenant_lifecycle",
                    poll_secs = poll_dur.as_secs(),
                    "tenant lifecycle worker started"
                );
                let mut ticker = tokio::time::interval(poll_dur);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = shutdown_lc.wait() => break,
                        _ = ticker.tick() => {
                            match crate::provisioning::lifecycle_worker::drain_due_jobs(&db_lc, 20)
                                .await
                            {
                                Ok(report) if report.claimed > 0 => info!(
                                    claimed = report.claimed,
                                    advanced = report.advanced,
                                    parked = report.parked,
                                    skipped = report.skipped,
                                    "tenant lifecycle pass"
                                ),
                                Ok(_) => {}
                                Err(error) => warn!(
                                    error = %error,
                                    "tenant lifecycle pass failed; jobs stay durably pending"
                                ),
                            }
                        }
                    }
                }
                info!("tenant lifecycle worker stopped");
            }));
        }
        None => warn!(
            "tenant lifecycle worker not started: it needs a database (close requests stay \
             durably queued in tenant_lifecycle_jobs until one is configured)"
        ),
    }

    // Limit-order worker (Batch 01 §B). `limit_orders` rows were previously
    // evaluated by nothing: the worker existed with `MarkSource`/`TriggerSink`
    // ports, but the only implementations were test doubles, so it could not be
    // started without inventing a price or a fill. Both ports now come from
    // real infrastructure:
    //   * marks — Jupiter's public price API (usdPrice(mint) / usdPrice(WSOL));
    //     a missing or non-finite mark returns None and the order simply waits,
    //     which is the worker's documented fail-closed rule;
    //   * hand-off — a durable, idempotent row in the project's own write-ahead
    //     `execution_intents` journal, keyed by order id. It journals an intent,
    //     not a fill: no signature, balance or venue state is fabricated.
    // It needs the RLS system pool for the same reason the DCA worker does, so
    // it is not started (rather than started unscoped) when RLS is off.
    if let Some(db_lo) = db.as_ref() {
        match db_lo.system_pool().cloned() {
            Some(system_pool_lo) => {
                let host_lo = std::env::var("HOSTNAME")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "local".to_string());
                let lo_cfg = crate::trading_data_plane::limit_order_worker::WorkerConfig {
                    worker_id: format!("limit-order-{}-{}", host_lo, std::process::id()),
                    lease_secs: 30.0,
                    tick: std::time::Duration::from_secs(5),
                };
                let marks: std::sync::Arc<
                    dyn crate::trading_data_plane::limit_order_worker::MarkSource,
                > = std::sync::Arc::new(
                    crate::trading_data_plane::limit_order_ports::JupiterMarkSource::new(),
                );
                let sink: std::sync::Arc<
                    dyn crate::trading_data_plane::limit_order_worker::TriggerSink,
                > = std::sync::Arc::new(
                    crate::trading_data_plane::limit_order_ports::IntentJournalSink::new(
                        db_lo.pool().clone(),
                    ),
                );
                let app_pool_lo = db_lo.pool().clone();
                let lo_stop = shutdown.subscribe();
                worker_handles.push(tokio::spawn(async move {
                    info!(worker = %lo_cfg.worker_id, "limit-order worker started");
                    crate::trading_data_plane::limit_order_worker::run(
                        app_pool_lo,
                        system_pool_lo,
                        lo_cfg,
                        marks,
                        sink,
                        lo_stop,
                    )
                    .await;
                    info!("limit-order worker stopped");
                }));
            }
            None => {
                warn!(
                    "limit-order worker not started: RLS system pool unavailable \
                     (database.rls_enabled must be true for scoped background work)"
                );
            }
        }
    }

    // Webhook delivery retries (GAP-MAP P1): failed tenant-webhook attempts
    // are re-delivered on an exponential schedule and dead-lettered after
    // MAX_ATTEMPTS. SKIP LOCKED makes extra replicas harmless.
    if let Some(db_wh) = db.clone() {
        let dispatcher = std::sync::Arc::new(
            crate::saas::webhook_delivery::WebhookRetryDispatcher::new(db_wh.pool().clone()),
        );
        worker_handles.push(tokio::spawn(dispatcher.run(shutdown.clone())));
    }

    // Trusted backtest worker (GAP-MAP P1): claims queued backtest_runs
    // with SKIP LOCKED, runs the deterministic module-sniper simulator in
    // spawn_blocking, and writes the authoritative result_json. Without it
    // queued runs never finish.
    if let Some(db_bt) = db.clone() {
        let worker = std::sync::Arc::new(
            crate::trading_data_plane::backtest_worker::BacktestWorker::new(
                db_bt,
                Default::default(),
            ),
        );
        worker_handles.push(tokio::spawn(worker.run(shutdown.clone())));
    }

    // DCA schedule worker (Batch 01 §B). `POST /api/tenant/dca-schedules`
    // creates rows; nothing executed them before this task existed, so a
    // tenant could schedule a recurring buy that never ran. The worker
    // discovers tenant identifiers through an audited `with_system_scope`
    // audit reason and then ticks each tenant inside `with_tenant_scope`,
    // so no schedule query ever runs unbound and no row is visible across
    // tenants (app pool + system pool, migration 0068 grants; proven by
    // `crates/server/tests/rls_background_paths.rs`).
    //
    // It requires the RLS system pool: with RLS disabled there is no
    // privileged pool to discover tenants with, so the worker is not started
    // rather than silently scanning as the app role.
    if let Some(db_dca) = db.as_ref() {
        match db_dca.system_pool().cloned() {
            Some(system_pool) => {
                let host = std::env::var("HOSTNAME")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "local".to_string());
                let dca_cfg = crate::trading_data_plane::dca_worker::DcaWorkerConfig {
                    // One id per process: the lease is per worker, so two
                    // replicas must never present the same id or one would
                    // steal the other's claims.
                    worker_id: format!("dca-{}-{}", host, std::process::id()),
                    lease_secs: 30.0,
                    tick: std::time::Duration::from_secs(5),
                };
                let app_pool = db_dca.pool().clone();
                let dca_stop = shutdown.subscribe();
                worker_handles.push(tokio::spawn(async move {
                    info!(worker = %dca_cfg.worker_id, "DCA schedule worker started");
                    crate::trading_data_plane::dca_worker::run(
                        app_pool,
                        system_pool,
                        dca_cfg,
                        dca_stop,
                    )
                    .await;
                    info!("DCA schedule worker stopped");
                }));
            }
            None => {
                warn!(
                    "DCA schedule worker not started: RLS system pool unavailable \
                     (database.rls_enabled must be true for scoped background work)"
                );
            }
        }
    }

    // ---- modules -----------------------------------------------------------
    // Write-ahead intent journal (§I crash point C): DB-backed sink handed to
    // the Solana trading modules when enabled and a durable backend exists.
    let intents: Option<Arc<dyn bot_core::recovery::IntentSink>> = if cfg.recovery.intent_journal {
        db.as_ref().map(|d| {
            Arc::new(recon::DbIntentSink::new(d.clone())) as Arc<dyn bot_core::recovery::IntentSink>
        })
    } else {
        None
    };
    // Durable copy journal (TASK 3): leaders, processed leader events and
    // leader ↔ follower links live in Postgres when a database is configured.
    let copy_store: Option<Arc<dyn module_copy::recovery::CopyStore>> = db.as_ref().map(|d| {
        Arc::new(recon::DbCopyStore::new(d.clone())) as Arc<dyn module_copy::recovery::CopyStore>
    });
    // Durable Polymarket journal (TASK 4): signals, venue orders, fills and
    // reconciliation findings live in Postgres when a database is configured.
    let poly_store: Option<Arc<dyn module_polymarket::store::PolyStore>> = db.as_ref().map(|d| {
        Arc::new(recon::DbPolyStore::new(d.clone())) as Arc<dyn module_polymarket::store::PolyStore>
    });
    // ---- TASK 7A: SaaS control plane ---------------------------------------
    // The tenant store is created before the modules and the API so the
    // deployment organization exists on the first request — and so the
    // Batch 07 Telegram trade console can bind to it (the port and the
    // RLS-scoped trade stores are deployment-organization-only). A
    // single-tenant operator keeps using their deployment key; it maps to
    // this organization and can never reach another one.
    let saas = Arc::new(saas::SaasStore::with_database(db.clone()).await?);
    // Adopt the id the schema already uses for the deployment tenant, if any.
    // `public.deployment_organization_id()` (migration 0024) creates that row
    // on demand and is the column DEFAULT of every legacy tenant-keyed table,
    // so a startup write can create it BEFORE this bootstrap runs. Minting a
    // second id here made the identity projection violate
    // `organizations_slug_key` and aborted startup on a fresh database.
    let deployment_hint = match db.as_ref().and_then(|d| d.system_pool().cloned()) {
        Some(system_pool) => {
            match bot_core::tenant::rls_context::with_system_scope(
                &system_pool,
                "resolve deployment organization id for SaaS bootstrap",
                |connection| {
                    Box::pin(async move {
                        sqlx::query_scalar::<_, uuid::Uuid>(
                            "SELECT public.deployment_organization_id()",
                        )
                        .fetch_one(connection)
                        .await
                    })
                },
            )
            .await
            {
                Ok(id) => Some(bot_core::tenant::OrganizationId::from(id)),
                Err(error) => {
                    // Fail closed: without the schema's answer a second id
                    // could be minted, so surface the storage failure instead
                    // of silently continuing.
                    return Err(anyhow::anyhow!(
                        "failed to resolve the deployment organization id: {error}"
                    ));
                }
            }
        }
        None => None,
    };
    let deployment_org =
        match saas::ensure_deployment_organization_with_id(&saas, deployment_hint).await? {
            Some(org) => org,
            None => anyhow::bail!("failed to initialize the deployment organization"),
        };
    let deployment_org_id = deployment_org.id;

    // ---- tenant execution control plane (migration 0025) -------------------
    // The runtime registry, the fence/heartbeat/reaper loops and the tenant
    // execution gateway are assembled HERE, once, against PostgreSQL. Before
    // this, `RuntimeRegistryService` existed only inside `#[cfg(test)]` blocks:
    // `tenant_runtimes` never received a row for the running process and no
    // tenant admission could ever pass the fence guard. Registration failure is
    // a startup error (a deployment that cannot name its own runtime must not
    // accept tenant traffic).
    let tenant_control_plane = match db.as_ref() {
        Some(database) => {
            let hostname = std::env::var("HOSTNAME")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "local".to_string());
            let worker_id = format!("worker-{}-{}", hostname, std::process::id());
            match crate::tenant::control_plane::spawn(
                database.clone(),
                saas.clone(),
                deployment_org_id,
                &worker_id,
            )
            .await
            {
                Ok(plane) => Some(std::sync::Arc::new(plane)),
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "failed to assemble the tenant execution control plane: {error}"
                    ));
                }
            }
        }
        None => {
            tracing::warn!(
                "no database configured: the tenant runtime registry is not assembled, so tenant \
                 executions cannot be admitted (operator/single-key mode is unaffected)"
            );
            None
        }
    };

    let module_handles = spawn_modules(
        &state,
        &rpc,
        &wallet,
        &signers,
        &cfg,
        intents.as_ref(),
        copy_store.as_ref(),
        poly_store.as_ref(),
        &ownership,
        db.as_ref(),
        Some(deployment_org_id),
        &shutdown,
    )
    .await;

    // ---- Geyser ingest (optional Yellowstone subscription) -----------------
    // Off unless GEYSER_ENDPOINT is set; see solana::geyser_ingest.
    let geyser_ingest = match sniper_suite::solana::geyser_ingest::GeyserIngestConfig::from_env() {
        Some(geyser_cfg) => {
            let ingest = sniper_suite::solana::geyser_ingest::GeyserIngest::new(geyser_cfg.clone());
            let stats = ingest.stats();
            let handle = ingest.spawn(shutdown.clone());
            info!(
                endpoint = %geyser_cfg.endpoint,
                programs = ?geyser_cfg.programs,
                commitment = ?geyser_cfg.commitment,
                "geyser ingest enabled (Yellowstone gRPC transaction stream)"
            );
            Some((handle, stats))
        }
        None => {
            debug!("geyser ingest disabled: GEYSER_ENDPOINT is not set");
            None
        }
    };

    // ---- control plane -----------------------------------------------------
    let api_handle = if cfg.api.enabled {
        Some(serve_api(
            &state,
            &health,
            &cfg,
            auth,
            limiter,
            audit.clone(),
            db.clone(),
            store.clone(),
            Arc::clone(&saas),
            shutdown.clone(),
        )?)
    } else {
        info!("api disabled; idling (modules still run)");
        None
    };

    // Wait for the shutdown request (signals already wired to the
    // coordinator; the HTTP server also stops on it).
    shutdown.wait().await;
    let reason = shutdown.reason().unwrap_or_else(|| "unknown".into());
    info!(%reason, "sniper-suite shutting down");
    audit.success("system", "shutdown", Some(&reason)).await;

    // ---- ordered shutdown phases (each time-bounded) ------------------------
    // 1) HTTP server drains (its graceful-shutdown future is the coordinator).
    if let Some(handle) = api_handle {
        shutdown
            .run_phase("http-drain", Duration::from_secs(10), async move {
                let _ = handle.await;
            })
            .await;
    }
    // 2) Module loops observe the coordinator and finish in-flight work;
    //    recovery workers stop on the same signal.
    shutdown
        .run_phase("module-drain", Duration::from_secs(15), async move {
            for h in module_handles.into_iter().chain(worker_handles) {
                let _ = h.await;
            }
        })
        .await;
    // 2b) TASK 6 — HA drain: stop accepting, persist cursors, release every
    //     singleton lease so a standby takes over immediately, mark stopped.
    {
        let state_ha = state.clone();
        let reason_ha = reason.clone();
        shutdown
            .run_phase("ha-drain", Duration::from_secs(10), async move {
                ha::shutdown(&state_ha, &reason_ha).await;
            })
            .await;
    }
    // 3) Journal + persistence pumps flush their buffers and stop.
    shutdown
        .run_phase("pump-flush", Duration::from_secs(10), async move {
            for h in pump_handles {
                let _ = h.await;
            }
        })
        .await;
    // 3b) Tenant control plane drain: stop this process's runtime row so the
    //     registry never has to reap a runtime that exited on purpose, and so
    //     a standby's fence check sees the tenant as free immediately.
    if let Some(plane) = tenant_control_plane.clone() {
        shutdown
            .run_phase("tenant-runtime-stop", Duration::from_secs(10), async move {
                match plane
                    .runtime
                    .stop(plane.runtime_id, chrono::Utc::now())
                    .await
                {
                    Ok(()) => tracing::info!(
                        runtime = %plane.runtime_id,
                        "tenant runtime registry: deployment runtime stopped"
                    ),
                    Err(error) => tracing::warn!(
                        runtime = %plane.runtime_id,
                        error = %error,
                        "tenant runtime registry: could not stop the runtime row"
                    ),
                }
            })
            .await;
    }
    // 3c) Stop the Geyser ingest task and report what it ingested.
    //     The task selects on the same shutdown signal, so this only joins it.
    if let Some((handle, stats)) = geyser_ingest {
        shutdown
            .run_phase("geyser-ingest-stop", Duration::from_secs(5), async move {
                if tokio::time::timeout(Duration::from_secs(5), handle)
                    .await
                    .is_err()
                {
                    tracing::warn!("geyser ingest: task did not stop within 5 s");
                }
                tracing::info!(
                    transactions = stats.transactions(),
                    reconnects = stats.reconnects(),
                    votes_dropped = stats.votes_dropped(),
                    last_slot = stats.last_slot(),
                    "geyser ingest: final counters"
                );
            })
            .await;
    }

    // 4) Close the pools (waits for in-flight statements).
    if let Some(db) = &db {
        shutdown
            .run_phase("db-close", Duration::from_secs(10), db.close())
            .await;
    }

    info!("sniper-suite stopped cleanly");
    Ok(())
}

/// Record the running configuration (content-addressed) so every deployment
/// is answerable to "what config produced this behaviour?".
async fn record_config_version(db: &Arc<bot_core::db::Database>, cfg: &Config) {
    use bot_core::db::repo::{ConfigVersionRepo, SystemEventRepo};
    let snapshot = serde_json::to_value(cfg).unwrap_or_else(|_| serde_json::json!({}));
    // Hash the redacted snapshot: secrets are never in `Config` TOML fields,
    // but SecretConfig Option<String>s may hold env-injected values — strip.
    let mut redacted = snapshot.clone();
    if let Some(obj) = redacted.as_object_mut() {
        obj.insert("secrets".to_string(), serde_json::json!("<redacted>"));
    }
    let hash = sha256_hex(&redacted.to_string());
    let repo = ConfigVersionRepo::new(db.clone());
    match repo.record(&hash, &redacted, "startup", None).await {
        Ok(true) => info!(%hash, "config version recorded"),
        Ok(false) => debug_once("config unchanged since last startup"),
        Err(e) => warn!(error = %e, "config version recording failed"),
    }
    if let Err(e) = SystemEventRepo::new(db.clone())
        .append(
            "startup",
            None,
            "info",
            &format!("config sha256={hash}"),
            &serde_json::json!({}),
        )
        .await
    {
        warn!(error = %e, "startup system-event failed");
    }
}

fn debug_once(msg: &str) {
    tracing::debug!("{}", msg);
}

/// Register the hot wallet in the durable registry (public key only).
async fn register_wallet(db: &Arc<bot_core::db::Database>, wallet: &Wallet) {
    use bot_core::db::repo::WalletRepo;
    if let Err(e) = WalletRepo::new(db.clone())
        .upsert("hot", "solana", &wallet.pubkey.to_string(), "hot")
        .await
    {
        warn!(error = %e, "wallet registration failed");
    }
}

/// Spawn every enabled module on its own task. Returns the task handles so
/// the shutdown sequence can join (drain) them under a deadline.
#[allow(clippy::too_many_arguments)]
async fn spawn_modules(
    state: &bot_core::state::Shared,
    rpc: &Rpc,
    wallet: &Arc<Wallet>,
    signers: &Arc<SignerRegistry>,
    cfg: &Config,
    intents: Option<&Arc<dyn bot_core::recovery::IntentSink>>,
    copy_store: Option<&Arc<dyn module_copy::recovery::CopyStore>>,
    poly_store: Option<&Arc<dyn module_polymarket::store::PolyStore>>,
    ownership: &Arc<bot_core::ownership::OwnershipRegistry>,
    db: Option<&Arc<bot_core::db::Database>>,
    deployment_org: Option<bot_core::tenant::OrganizationId>,
    shutdown: &Arc<Shutdown>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles = Vec::new();

    // Module 1 — sniper.
    if cfg.sniper.enabled {
        match module_sniper::Sniper::new(
            state.clone(),
            rpc.clone(),
            wallet.clone(),
            Some(Arc::clone(signers)),
        )
        .await
        {
            Ok(sniper) => {
                let sniper = match intents {
                    Some(sink) => sniper.with_intent_sink(Arc::clone(sink)),
                    None => sniper,
                };
                let sniper = sniper.with_ownership(Arc::clone(ownership));
                // Batch 07 — launch-dataset recorder runtime. The sink is
                // offered every observed launch before the trading gates;
                // when the sniper task ends it drops the sink, the channel
                // closes, and the recorder task seals the dataset. The
                // recorder handle rides in `handles`, so the module-drain
                // phase (15s) bounds the seal like every other module.
                let sniper = if cfg.sniper.record_launch_dataset {
                    match build_launch_recorder(cfg) {
                        Ok((sink, task)) => {
                            handles.push(tokio::spawn(async move {
                                match task.finish().await {
                                    Ok(manifest) => info!(
                                        dataset_id = %manifest.dataset_id,
                                        records = manifest.record_count,
                                        status = ?manifest.status,
                                        "launch dataset recorder sealed"
                                    ),
                                    Err(e) => error!(
                                        error = %e,
                                        "launch dataset recorder failed to seal"
                                    ),
                                }
                            }));
                            info!(
                                dir = %cfg.sniper.launch_dataset_dir,
                                "launch dataset recorder attached"
                            );
                            sniper.with_recorder(sink)
                        }
                        Err(e) => {
                            error!(
                                error = %e,
                                "launch dataset recorder failed to initialise; \
                                 sniper continues without recording"
                            );
                            sniper
                        }
                    }
                } else {
                    sniper
                };
                handles.push(tokio::spawn(async move { sniper.run().await }));
                info!("module 1 (sniper) spawned");
            }
            Err(e) => error!(error = %e, "module 1 (sniper) failed to initialise"),
        }
    }

    // Module 2 — copy trading.
    if cfg.copy.enabled {
        let mut copy = module_copy::CopyBot::new(
            state.clone(),
            rpc.clone(),
            wallet.clone(),
            Some(Arc::clone(signers)),
        )
        .await;
        if let Some(sink) = intents {
            copy = copy.with_intent_sink(Arc::clone(sink));
        }
        if let Some(store) = copy_store {
            copy = copy.with_copy_store(Arc::clone(store));
        }
        let mut copy = copy.with_ownership(Arc::clone(ownership));
        match copy.spawn_feed().await {
            Ok(feed) => {
                handles.push(tokio::spawn(async move {
                    if let Err(e) = copy.run(feed).await {
                        error!(error = %e, "module 2 (copy) stopped");
                    }
                }));
                info!("module 2 (copy) spawned");
            }
            Err(e) => error!(error = %e, "module 2 (copy) feed failed to start"),
        }
    }

    // Module 3 — polymarket.
    if cfg.polymarket.enabled {
        match module_polymarket::PolyBot::new(state.clone()).await {
            Ok(poly) => {
                let mut poly = poly.with_ownership(Arc::clone(ownership));
                if let Some(store) = poly_store {
                    poly = poly.with_store(Arc::clone(store));
                }
                // Durable PRE-BROADCAST reservation: with the journal attached
                // a LIVE CLOB POST needs a durably granted claim, exactly like
                // copy/sniper/Telegram.
                if let Some(sink) = intents {
                    poly = poly.with_intent_sink(Arc::clone(sink));
                }
                handles.push(tokio::spawn(async move {
                    if let Err(e) = poly.run().await {
                        error!(error = %e, "module 3 (polymarket) stopped");
                    }
                }));
                info!("module 3 (polymarket) spawned");
            }
            Err(e) => error!(error = %e, "module 3 (polymarket) failed to initialise"),
        }
    }

    // Module 5 — telegram control. Batch 07: when trading is enabled and
    // every gate holds (database + deployment organization + positive caps
    // + the three Batch 04 tables), the consent-gated trade console is
    // attached and the bot task runs under the deployment-org RLS scope.
    // Any missing piece downgrades to the notify/control-only bot — never
    // to an in-memory or unscoped trading console.
    if cfg.telegram.enabled {
        let console = if cfg.telegram.trading_enabled {
            build_telegram_console(
                state,
                rpc,
                wallet,
                signers,
                cfg,
                intents,
                db,
                deployment_org,
            )
            .await
        } else {
            None
        };
        // Batch 11: durable per-user UX settings when a database + deployment
        // organization are known; otherwise the bot keeps the in-memory store.
        // A durable backend failure is surfaced honestly by the UX, never
        // silently defaulted. The panel source is read-only persisted candles.
        let settings_store: Option<Arc<dyn module_telegram::settings::SettingsStore>> =
            match (db, deployment_org) {
                (Some(database), Some(org)) => Some(Arc::new(
                    sniper_suite::telegram_settings_store::PgSettingsStore::new(
                        Arc::clone(database),
                        org,
                    ),
                )),
                _ => None,
            };
        let panel_source: Option<Arc<dyn module_telegram::panel::PanelDataSource>> =
            if cfg.telegram.panel_enabled {
                db.map(|database| {
                    Arc::new(sniper_suite::telegram_panel_source::CandlePanelSource::new(
                        Arc::clone(database),
                        cfg.telegram.panel_max_age_secs,
                    )) as Arc<dyn module_telegram::panel::PanelDataSource>
                })
            } else {
                None
            };
        match console {
            Some(console) => {
                let org = deployment_org.map(|o| o.as_uuid());
                // Durable chat binding → in-memory ChatLink. Sync once now
                // (so the link exists before the first message), then keep
                // it fresh on a 5s tick until shutdown.
                if let (Some(database), Some(org_id)) = (db, deployment_org) {
                    let initial = sync_telegram_chat_link(database, org_id, &console, None).await;
                    let database = Arc::clone(database);
                    let console_sync = Arc::clone(&console);
                    let shutdown_sync = Arc::clone(shutdown);
                    handles.push(tokio::spawn(async move {
                        let mut applied = initial;
                        loop {
                            tokio::select! {
                                () = shutdown_sync.wait() => break,
                                () = tokio::time::sleep(Duration::from_secs(5)) => {
                                    applied = sync_telegram_chat_link(
                                        &database,
                                        org_id,
                                        &console_sync,
                                        applied,
                                    )
                                    .await;
                                }
                            }
                        }
                    }));
                }
                match module_telegram::spawn_with_services(
                    state.clone(),
                    Some(console),
                    org,
                    settings_store.clone(),
                    panel_source.clone(),
                )
                .await
                {
                    Ok(Some(handle)) => {
                        handles.push(handle);
                        info!("module 5 (telegram) spawned with trade console");
                    }
                    Ok(None) => {
                        info!("module 5 (telegram) disabled (no bot token)")
                    }
                    Err(e) => {
                        error!(error = %e, "module 5 (telegram) failed to initialise")
                    }
                }
            }
            None => match module_telegram::spawn_with_services(
                state.clone(),
                None,
                deployment_org.map(|o| o.as_uuid()),
                settings_store,
                panel_source,
            )
            .await
            {
                Ok(Some(handle)) => {
                    handles.push(handle);
                    info!("module 5 (telegram) spawned");
                }
                Ok(None) => info!("module 5 (telegram) disabled (no bot token)"),
                Err(e) => {
                    error!(error = %e, "module 5 (telegram) failed to initialise")
                }
            },
        }
    }

    // Module 4 — staking program is on-chain; nothing to run here.
    if cfg.contract.program_id.is_some() {
        info!(program = ?cfg.contract.program_id, "module 4 (staking) program configured (managed off-process)");
    }

    handles
}

/// Build the launch-dataset recorder from `[sniper]` config (Batch 07).
///
/// Returns the sink for the sniper plus the spawned recorder task. The
/// dataset id comes from config when set, otherwise it is derived from the
/// startup time so two boots never append into one dataset directory. The
/// source is always `Recorded` — this path only ever sees live feed
/// observations, and `authoritative` still has to be earned from the
/// verifier, never from this constructor.
fn build_launch_recorder(
    cfg: &Config,
) -> Result<
    (
        module_sniper::dataset::RecorderSink,
        module_sniper::dataset::recorder::RecorderTask,
    ),
    bot_core::error::BotError,
> {
    use module_sniper::dataset::{
        DatasetManifest, DatasetSource, FsDatasetStore, Recorder, RecorderConfig,
    };
    let sn = &cfg.sniper;
    let rcfg = RecorderConfig::new(
        sn.launch_dataset_dir.clone(),
        sn.launch_dataset_chunk_max_records,
        sn.launch_dataset_chunk_max_bytes,
        sn.launch_dataset_channel_capacity,
    )?;
    let dataset_id = if sn.launch_dataset_id.trim().is_empty() {
        format!("launch-{}", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"))
    } else {
        sn.launch_dataset_id.trim().to_string()
    };
    let store = FsDatasetStore::new(sn.launch_dataset_dir.clone());
    let manifest = DatasetManifest::new(
        dataset_id,
        "server launch recording".to_string(),
        DatasetSource::Recorded,
    );
    let (sink, recorder) = Recorder::new(store, manifest, &rcfg)?;
    Ok((sink, recorder.spawn()))
}

/// Build the Telegram trade console when every Batch 07 gate holds.
///
/// Fail-closed ladder, each rung logged: database present → deployment
/// organization known → both Telegram lamport caps positive → all three
/// Batch 04 trade tables installed → console limit configuration valid.
/// Any failure returns `None` and the caller runs the notify/control-only
/// bot; there is deliberately no in-memory-store fallback for money
/// commands in the server binary.
#[allow(clippy::too_many_arguments)]
async fn build_telegram_console(
    state: &bot_core::state::Shared,
    rpc: &Rpc,
    wallet: &Arc<Wallet>,
    signers: &Arc<SignerRegistry>,
    cfg: &Config,
    intents: Option<&Arc<dyn bot_core::recovery::IntentSink>>,
    db: Option<&Arc<bot_core::db::Database>>,
    deployment_org: Option<bot_core::tenant::OrganizationId>,
) -> Option<Arc<module_telegram::TradeConsole>> {
    let Some(database) = db else {
        warn!(
            "telegram trading_enabled but no database is configured; \
             trade console not attached"
        );
        return None;
    };
    let Some(org) = deployment_org else {
        warn!(
            "telegram trading_enabled but the deployment organization is \
             unknown; trade console not attached"
        );
        return None;
    };
    if cfg.telegram.trading_max_order_lamports == 0 || cfg.telegram.trading_daily_cap_lamports == 0
    {
        warn!(
            max_order = cfg.telegram.trading_max_order_lamports,
            daily_cap = cfg.telegram.trading_daily_cap_lamports,
            "telegram trading caps must both be positive; trade console not attached"
        );
        return None;
    }
    let store = telegram_trade_store_pg::PgTradeStore::new(database.pool().clone());
    match store.installed_tables().await {
        Ok(3) => {}
        Ok(n) => {
            warn!(
                installed = n,
                "telegram trade tables incomplete (need migrations 0066+0067); \
                 trade console not attached"
            );
            return None;
        }
        Err(e) => {
            warn!(error = %e.detail(), code = e.code(), "telegram trade table probe failed; trade console not attached");
            return None;
        }
    }
    let port = telegram_trade_port::DeploymentTradePort::new(
        state.clone(),
        rpc.clone(),
        Arc::clone(wallet),
        Some(Arc::clone(signers)),
        intents.map(Arc::clone),
        org.to_string(),
        cfg,
    );
    match module_telegram::TradeConsole::new(
        state.clone(),
        Arc::new(port),
        store.trade_stores(),
        module_telegram::TradeConsoleConfig::default(),
    ) {
        Ok(console) => {
            info!(organization_id = %org, "telegram trade console attached");
            Some(Arc::new(console))
        }
        Err(e) => {
            error!(error = ?e, "telegram trade console configuration rejected");
            None
        }
    }
}

/// The chat link a durable binding implies, if any.
///
/// Pure and fail-closed: no binding, or a binding without a positive
/// Telegram user id, never produces a link (a chat id alone is not an
/// identity). `trading_enabled` on the binding decides between a trading
/// link and an alerts-only link.
fn desired_chat_link(
    binding: Option<&trading_data_plane::telegram::TelegramBinding>,
    organization_id: &str,
) -> Option<(i64, module_telegram::ChatLink)> {
    let binding = binding?;
    let user_id = binding.telegram_user_id.filter(|u| *u > 0)?;
    let link = if binding.trading_enabled {
        module_telegram::ChatLink::trading(organization_id, user_id)
    } else {
        module_telegram::ChatLink::alerts_only(organization_id, user_id)
    };
    Some((binding.chat_id, link))
}

/// Reconcile the console's in-memory chat link with the durable binding.
///
/// Runs inside the deployment-org RLS scope (the config store and the
/// command store both sit behind tenant RLS). On any change the previous
/// chat is unlinked first — which cancels its pending commands — so a
/// rebind, an unbind, or a trading-flag flip can never leave a live money
/// button behind. A load error keeps the previously applied link and
/// retries on the next tick; it never invents a link.
async fn sync_telegram_chat_link(
    db: &Arc<bot_core::db::Database>,
    org: bot_core::tenant::OrganizationId,
    console: &Arc<module_telegram::TradeConsole>,
    applied: Option<(i64, module_telegram::ChatLink)>,
) -> Option<(i64, module_telegram::ChatLink)> {
    bot_core::tenant::rls_context::scope_tenant_context(org.as_uuid(), async move {
        let binding = match trading_data_plane::telegram::load_binding(db, org).await {
            Ok(binding) => binding,
            Err(e) => {
                warn!(error = %e, "telegram binding sync failed; keeping current link");
                return applied;
            }
        };
        let desired = desired_chat_link(binding.as_ref(), &org.to_string());
        if desired == applied {
            return applied;
        }
        if let Some((prev_chat, _)) = &applied {
            let cancelled = console.unlink_chat(*prev_chat, chrono::Utc::now()).await;
            info!(
                chat_id = prev_chat,
                cancelled_pending = cancelled.len(),
                "telegram chat link removed by binding sync"
            );
        }
        if let Some((chat_id, link)) = &desired {
            info!(
                chat_id,
                user_id = link.user_id,
                trading_enabled = link.trading_enabled,
                "telegram chat link applied from durable binding"
            );
            console.link_chat(*chat_id, link.clone()).await;
        }
        desired
    })
    .await
}

use bot_core::config::is_loopback_host as is_loopback;

/// Build and serve the Axum control plane. Returns the server handle; the
/// caller awaits it during the ordered shutdown (it stops on the
/// coordinator's signal via `with_graceful_shutdown`).
#[allow(clippy::too_many_arguments)]
fn serve_api(
    state: &bot_core::state::Shared,
    health: &Arc<HealthRegistry>,
    cfg: &Config,
    auth: Option<Arc<Authenticator>>,
    limiter: Arc<RateLimiter>,
    audit: Arc<AuditTrail>,
    db: Option<Arc<bot_core::db::Database>>,
    journal: Option<bot_core::storage::Store>,
    saas: Arc<saas::SaasStore>,
    shutdown: Arc<Shutdown>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let api_key = bot_core::config::resolve_api_key(cfg);

    // Fail closed: never expose an unauthenticated control plane on a
    // reachable interface. Binding to a non-loopback host REQUIRES keys.
    if auth.is_none() && api_key.is_none() && !is_loopback(&cfg.api.bind_host) {
        anyhow::bail!(
            "refusing to bind the control API to non-loopback host '{}' without an API key; \
             set {} (or [[auth.keys]] / secrets.api_key), or bind to 127.0.0.1 behind a TLS reverse proxy",
            cfg.api.bind_host,
            cfg.api.api_key_env
        );
    }

    // PROMPT 3/10 — the tenant trading data plane exists exactly when
    // the database is attached (routes answer 503 otherwise).
    let trading = db.as_ref().map(|d| {
        Arc::new(trading_data_plane::TenantTradingDataPlane::new(
            Arc::clone(d),
            cfg,
        ))
    });
    // §H — the live tenant module registry backing the customer bots
    // surface. Starts empty; runtime module launches register into it.
    let module_registry = Arc::new(module_runtime::module_registry::TenantModuleRegistry::new());
    let api_state = api::ApiState {
        shared: state.clone(),
        api_key: api_key.clone(),
        auth,
        limiter,
        sensitive_limiter: RateLimiter::new(10),
        trusted_proxies: saas::trusted_proxy::TrustedProxies::from_config(
            &cfg.api.trusted_proxies,
        )?,
        audit,
        db,
        journal,
        chain_probe: crate::reservation_chain::ChainExistenceProbe::from_config(&cfg.network),
        serve_dashboard: cfg.api.serve_dashboard,
        health: Arc::clone(health),
        metrics_enabled: cfg.observability.metrics_enabled,
        saas: Arc::clone(&saas),
        module_registry,
        trading,
    };
    let app = with_cors(api::router(api_state), &cfg.api.cors_origins);

    let addr = format!("{}:{}", cfg.api.bind_host, cfg.api.bind_port);
    let std_listener = std::net::TcpListener::bind(&addr)?;
    std_listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(std_listener)?;
    match &api_key {
        Some(_) => {
            info!(%addr, "control API + dashboard listening (role keys required for mutating routes and the event stream)")
        }
        None => {
            info!(%addr, "control API + dashboard listening (loopback-only, no API key set — dev mode)")
        }
    }

    let handle = tokio::spawn(async move {
        let svc = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
        if let Err(e) = axum::serve(listener, svc)
            .with_graceful_shutdown(async move { shutdown.wait().await })
            .await
        {
            error!(error = %e, "control API server stopped with an error");
        }
    });
    Ok(handle)
}

/// Attach a CORS layer from the configured origins.
/// Production-safe: wildcard is NOT the default for authenticated SaaS APIs; empty means no CORS.
fn with_cors(router: axum::Router, origins: &[String]) -> axum::Router {
    // Use the hardened policy resolver so invalid config fails loud and default is closed.
    match crate::security::cors_policy::CorsPolicy::from_config(origins) {
        Ok(policy) => router.layer(policy.into_layer()),
        Err(e) => {
            tracing::warn!(error = %e, "invalid CORS config — failing closed with no CORS");
            router.layer(
                crate::security::cors_policy::CorsPolicy::from_config(&[])
                    .unwrap()
                    .into_layer(),
            )
        }
    }
}

/// Load the Solana wallet from config/env, or generate an ephemeral one.
fn load_wallet(cfg: &Config) -> BotResult<Wallet> {
    let spec = cfg
        .secrets
        .solana_keypair
        .clone()
        .or_else(|| std::env::var("SOLANA_KEYPAIR").ok())
        .unwrap_or_default();
    if spec.trim().is_empty() {
        warn!("no Solana keypair configured — generating an ephemeral wallet (paper only)");
        Ok(Wallet::generate())
    } else {
        Wallet::load(&spec)
    }
}

/// Push config secrets into the environment (without clobbering explicit env).
fn seed_secret_env(cfg: &Config) {
    if let Some(tok) = &cfg.secrets.telegram_bot_token {
        if std::env::var(&cfg.telegram.bot_token_env)
            .unwrap_or_default()
            .is_empty()
        {
            std::env::set_var(&cfg.telegram.bot_token_env, tok);
        }
    }
    if let Some(pk) = &cfg.secrets.polygon_private_key {
        if std::env::var(module_polymarket::PRIVATE_KEY_ENV)
            .unwrap_or_default()
            .is_empty()
        {
            std::env::set_var(module_polymarket::PRIVATE_KEY_ENV, pk);
        }
    }
    if let Some(key) = &cfg.secrets.solana_keypair {
        if std::env::var("SOLANA_KEYPAIR")
            .unwrap_or_default()
            .is_empty()
        {
            std::env::set_var("SOLANA_KEYPAIR", key);
        }
    }
}

/// Initialise tracing from the `[observability]` config section.
///
/// * `RUST_LOG` always wins over `observability.log_level` so operators can
///   override without touching files.
/// * `log_format = "json"` emits one structured JSON object per event (with
///   target/module and span fields such as `request_id`); `"text"` keeps the
///   human-readable development format.
/// * `EnvFilter` is not `Clone`, so the filter is built inside the closure and
///   each format arm gets its own instance.
fn init_tracing(cfg: &ObservabilityConfig) {
    let filter = || {
        EnvFilter::try_from_default_env()
            .or_else(|_| EnvFilter::try_new(cfg.log_level.trim()))
            .unwrap_or_else(|_| {
                eprintln!(
                    "invalid log filter (RUST_LOG / observability.log_level); falling back to info"
                );
                EnvFilter::new("info")
            })
    };
    let result = match cfg.log_format.as_str() {
        "json" => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .json()
            .try_init(),
        _ => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_target(false)
            .try_init(),
    };
    let _ = result;
}

/// Map a reconciliation claim kind to the trading modules that must not run
/// while claims of that kind are unresolved (§H). Conservative: unknown kinds
/// block every trading module.
/// Attribute one unresolved claim to a tradable symbol when possible:
/// intents carry their symbol; positions are keyed by symbol-bearing ids;
/// transactions / polymarket orders resolve through their order row.
/// `None` = not attributable (e.g. `balance:<addr>`) → module-level fallback.
async fn symbol_for_claim(
    db: &Arc<bot_core::db::Database>,
    state: &bot_core::state::Shared,
    kind: &str,
    subject: &str,
) -> Option<String> {
    use bot_core::db::repo::{IntentRepo, OrderRepo, PositionRepo, TransactionRepo};
    fn non_empty(s: String) -> Option<String> {
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    }
    match kind {
        "intent" => IntentRepo::new(db.clone())
            .get(subject)
            .await
            .ok()
            .flatten()
            .map(|r| r.symbol)
            .and_then(non_empty),
        "position" | "polymarket_position" => {
            if let Some(p) = state.position(subject).await {
                if let Some(sym) = non_empty(p.symbol.clone()) {
                    return Some(sym);
                }
            }
            PositionRepo::new(db.clone())
                .get(subject)
                .await
                .ok()
                .flatten()
                .map(|p| p.symbol)
                .and_then(non_empty)
        }
        "transaction" => {
            let order_id = TransactionRepo::new(db.clone())
                .get_order_id(subject)
                .await
                .ok()
                .flatten()?;
            OrderRepo::new(db.clone())
                .get(&order_id)
                .await
                .ok()
                .flatten()
                .map(|o| o.symbol)
                .and_then(non_empty)
        }
        "polymarket_order" => OrderRepo::new(db.clone())
            .get(subject)
            .await
            .ok()
            .flatten()
            .map(|o| o.symbol)
            .and_then(non_empty),
        _ => None,
    }
}

/// Per-symbol startup gate (§H): every ACTIVE claim attributable to a symbol
/// gates only that symbol's ENTRIES (exits always allowed); only claims that
/// cannot be attributed fall back to the conservative module-wide disable.
/// Both paths are auditable (audit trail + event bus + logs).
async fn block_for_unresolved(
    state: &bot_core::state::Shared,
    db: &Arc<bot_core::db::Database>,
    unresolved: &[(String, i64)],
    audit: &AuditTrail,
) {
    let items = match bot_core::db::repo::ReconRepo::new(db.clone())
        .list_unresolved_items(true, 1000)
        .await
    {
        Ok(items) => items,
        Err(e) => {
            warn!(error = %e, "claim attribution failed — falling back to module-level blocking");
            block_modules_for_unresolved(state, unresolved, audit).await;
            return;
        }
    };
    let mut symbols: Vec<String> = Vec::new();
    let mut residual: Vec<(String, i64)> = Vec::new();
    for (kind, subject) in &items {
        match symbol_for_claim(db, state, kind, subject).await {
            Some(sym) => {
                if !symbols.contains(&sym) {
                    symbols.push(sym);
                }
            }
            None => {
                if let Some(entry) = residual.iter_mut().find(|(k, _)| k == kind) {
                    entry.1 += 1;
                } else {
                    residual.push((kind.clone(), 1));
                }
            }
        }
    }
    symbols.sort();
    state.set_blocked_symbols(symbols.clone()).await;
    if !symbols.is_empty() {
        warn!(symbols = ?symbols, "symbols entry-gated at startup: unresolved reconciliation claims");
        state.events.publish(AppEvent::Error {
            ts: chrono::Utc::now(),
            module: None,
            message: format!(
                "startup reconciliation: entries gated for {} symbol(s) [{}] until claims                  resolve (exits remain allowed)",
                symbols.len(),
                symbols.join(", ")
            ),
            fatal: false,
        });
        audit
            .denied(
                "recovery",
                "startup_symbol_gate",
                Some(&symbols.join(",")),
                "unresolved reconciliation claims (per-symbol entry gate)",
            )
            .await;
    }
    // Unattributable claims keep the conservative module-level behaviour.
    if !residual.is_empty() {
        block_modules_for_unresolved(state, &residual, audit).await;
    }
}

fn modules_for_recon_kind(kind: &str) -> &'static [BotModule] {
    match kind {
        "transaction" | "position" | "balance" | "intent" => &[BotModule::Sniper, BotModule::Copy],
        "polymarket_order" | "polymarket_position" => &[BotModule::Polymarket],
        // "order" (or anything future): cannot attribute to one module.
        _ => &[BotModule::Sniper, BotModule::Copy, BotModule::Polymarket],
    }
}

/// Disable trading modules with actively unresolved reconciliation claims so
/// they cannot trade on unverified state. Every block is auditable (audit
/// trail + event bus + log); re-enabling is an explicit operator action via
/// the API or Telegram once the backlog clears.
async fn block_modules_for_unresolved(
    state: &bot_core::state::Shared,
    unresolved: &[(String, i64)],
    audit: &AuditTrail,
) {
    let mut blocked: Vec<BotModule> = Vec::new();
    for (kind, count) in unresolved {
        if *count <= 0 {
            continue;
        }
        for m in modules_for_recon_kind(kind) {
            if !blocked.contains(m) {
                blocked.push(*m);
            }
        }
    }
    // Stable order for deterministic logs/audit (BotModule::ALL order).
    blocked.sort_by_key(|m| {
        BotModule::ALL
            .iter()
            .position(|a| a == m)
            .unwrap_or(usize::MAX)
    });
    for m in blocked {
        let was_enabled = state.set_enabled(m, false).await;
        let kinds: Vec<String> = unresolved
            .iter()
            .filter(|(k, n)| *n > 0 && modules_for_recon_kind(k).contains(&m))
            .map(|(k, n)| format!("{k}={n}"))
            .collect();
        let detail = kinds.join(", ");
        warn!(
            module = ?m,
            unresolved = %detail,
            previously_enabled = was_enabled,
            "module blocked at startup: unresolved reconciliation claims"
        );
        state.events.publish(AppEvent::Error {
            ts: chrono::Utc::now(),
            module: Some(m),
            message: format!(
                "startup reconciliation: module disabled until an operator re-enables it \
                 (unresolved claims: {detail})"
            ),
            fatal: false,
        });
        audit
            .denied(
                "recovery",
                "startup_module_block",
                Some(m.as_str()),
                &format!("unresolved reconciliation claims: {detail}"),
            )
            .await;
    }
}

/// Did the operator ask for a migrate-only run?
///
/// Accepts either the `--migrate-only` argument or `MIGRATE_ONLY=1`,
/// because a container platform can set an environment variable far more
/// easily than it can override an entrypoint's arguments.
fn migrate_only_requested() -> bool {
    if std::env::args().skip(1).any(|a| a == "--migrate-only") {
        return true;
    }
    matches!(
        std::env::var("MIGRATE_ONLY").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
    )
}

/// Apply every outstanding migration and exit.
///
/// FAILS LOUDLY in every ambiguous case. This runs in a deploy pipeline
/// immediately before new replicas start, so "the database was not
/// configured, so I did nothing, successfully" is the one outcome that
/// must never be reported as success — the deploy would then roll a build
/// that expects a schema which was never applied.
async fn run_migrations_only(cfg: &Config) -> anyhow::Result<()> {
    let mut db_cfg = cfg.database.clone();
    if !db_cfg.enabled {
        anyhow::bail!(
            "--migrate-only requires the database to be enabled \
             (set DATABASE_ENABLED=true and POSTGRES_URL)"
        );
    }
    // Both forced: this mode exists to migrate, and a silent
    // "continuing without the database" degrade would make the exit code
    // a lie.
    db_cfg.auto_migrate = true;
    db_cfg.required = true;

    let db = bot_core::db::open(&db_cfg)
        .await?
        .ok_or_else(|| anyhow::anyhow!("--migrate-only: the database could not be opened"))?;

    let applied = db.migration_count().await?;
    info!(applied, "migrations applied; exiting (--migrate-only)");
    // stdout as well as the log: a deploy script reads this.
    println!("migrations applied: {applied}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::desired_chat_link;
    use super::is_loopback;
    use super::{block_modules_for_unresolved, modules_for_recon_kind};
    use bot_core::audit::AuditTrail;
    use bot_core::config::{AppConfig, Config};
    use bot_core::models::BotModule;
    use bot_core::state::AppState;

    #[test]
    fn desired_chat_link_requires_an_identified_user() {
        use super::trading_data_plane::telegram::TelegramBinding;
        let at = chrono::Utc::now();
        let base = TelegramBinding {
            chat_id: -99,
            bound_at: at,
            bound_by: "operator".to_string(),
            telegram_user_id: None,
            trading_enabled: true,
        };
        // No binding at all: no link.
        assert_eq!(desired_chat_link(None, "org"), None);
        // Trading flag without a user: still no link — a chat id alone is
        // not an identity, whatever the durable document claims.
        assert_eq!(desired_chat_link(Some(&base), "org"), None);
        // Non-positive user ids are not identities either.
        let zero_user = TelegramBinding {
            telegram_user_id: Some(0),
            ..base.clone()
        };
        assert_eq!(desired_chat_link(Some(&zero_user), "org"), None);
        // Identified user + trading flag: a trading link for THAT user.
        let trading = TelegramBinding {
            telegram_user_id: Some(777),
            ..base.clone()
        };
        assert_eq!(
            desired_chat_link(Some(&trading), "org"),
            Some((-99, module_telegram::ChatLink::trading("org", 777)))
        );
        // Identified user without the flag: alerts only.
        let alerts = TelegramBinding {
            trading_enabled: false,
            ..trading
        };
        assert_eq!(
            desired_chat_link(Some(&alerts), "org"),
            Some((-99, module_telegram::ChatLink::alerts_only("org", 777)))
        );
    }

    #[tokio::test]
    async fn startup_gate_blocks_only_affected_modules() {
        // §V24-style: unresolved Solana transaction claims block Sniper+Copy
        // but must leave unrelated modules (Polymarket) alone.
        let state = AppState::new(AppConfig {
            raw: Config::default(),
            source_path: None,
            warnings: Vec::new(),
        });
        for m in [BotModule::Sniper, BotModule::Copy, BotModule::Polymarket] {
            state.set_enabled(m, true).await;
        }
        let audit = AuditTrail::new(None, state.events.clone());
        block_modules_for_unresolved(
            &state,
            &[
                ("transaction".to_string(), 2i64),
                ("position".to_string(), 1i64),
            ],
            &audit,
        )
        .await;
        assert!(!state.module_status(BotModule::Sniper).await.enabled);
        assert!(!state.module_status(BotModule::Copy).await.enabled);
        assert!(
            state.module_status(BotModule::Polymarket).await.enabled,
            "unrelated module must keep running"
        );
    }

    #[tokio::test]
    async fn polymarket_claims_block_only_polymarket() {
        let state = AppState::new(AppConfig {
            raw: Config::default(),
            source_path: None,
            warnings: Vec::new(),
        });
        for m in [BotModule::Sniper, BotModule::Copy, BotModule::Polymarket] {
            state.set_enabled(m, true).await;
        }
        let audit = AuditTrail::new(None, state.events.clone());
        block_modules_for_unresolved(&state, &[("polymarket_order".to_string(), 1i64)], &audit)
            .await;
        assert!(state.module_status(BotModule::Sniper).await.enabled);
        assert!(state.module_status(BotModule::Copy).await.enabled);
        assert!(!state.module_status(BotModule::Polymarket).await.enabled);

        // An unresolved settled-balance claim is Module 3's alone as well.
        state.set_enabled(BotModule::Polymarket, true).await;
        block_modules_for_unresolved(&state, &[("polymarket_position".to_string(), 1i64)], &audit)
            .await;
        assert!(state.module_status(BotModule::Sniper).await.enabled);
        assert!(state.module_status(BotModule::Copy).await.enabled);
        assert!(!state.module_status(BotModule::Polymarket).await.enabled);
    }

    #[test]
    fn unknown_claim_kinds_block_everything_conservatively() {
        // An unattributable kind ("order" or future kinds) must fail safe.
        assert_eq!(modules_for_recon_kind("order").len(), 3);
        assert_eq!(modules_for_recon_kind("something_new").len(), 3);
        assert_eq!(modules_for_recon_kind("transaction").len(), 2);
        assert_eq!(modules_for_recon_kind("polymarket_order").len(), 1);
        // Polymarket position claims (settled CTF balance) gate only Module 3.
        assert_eq!(
            modules_for_recon_kind("polymarket_position"),
            &[BotModule::Polymarket]
        );
        // Intent claims (crash point C) are Solana-side money movement.
        assert_eq!(modules_for_recon_kind("intent").len(), 2);
    }

    #[test]
    fn loopback_hosts_are_recognised() {
        for h in [
            "127.0.0.1",
            "localhost",
            "::1",
            "[::1]",
            "",
            "  127.0.0.1  ",
        ] {
            assert!(is_loopback(h), "{h:?} should be treated as loopback");
        }
    }

    #[test]
    fn reachable_hosts_are_not_loopback() {
        // Every non-loopback bind must read as reachable so the control plane
        // fails closed (refuses to start) unless an API key is configured.
        for h in [
            "0.0.0.0",
            "::",
            "10.0.0.5",
            "192.168.1.10",
            "172.16.0.1",
            "8.8.8.8",
            "example.com",
            "127.0.0.2",
        ] {
            assert!(!is_loopback(h), "{h:?} must NOT be treated as loopback");
        }
    }
}

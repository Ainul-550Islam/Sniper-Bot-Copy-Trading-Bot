//! Persistence pump (BUILD PLAN §4-iii/§7).
//!
//! ONE event-bus consumer materialises durable state into PostgreSQL:
//! OMS orders, on-chain transactions, trades, positions, risk events and
//! system events. Modules publish without waiting for this consumer. Writes
//! are best effort: database failures and broadcast lag can leave gaps, and
//! this pump does not guarantee exactly-once delivery or durable retries.
//! Some writes use deterministic idempotency keys or guarded inserts; errors
//! are logged and the consumer continues.
//!
//! The pump also owns the restart-restore path: [`restore`] loads open
//! positions and unfinished orders back into memory before trading resumes.
//!
//! The execution lifecycle ledger (`bot_core::execution`) has its own durable
//! path here too: [`ExecutionLedgerSink`] writes every state transition to
//! `execution_lifecycle` / `execution_events` (write-ahead for `Submitted`)
//! and turns the money-relevant ones into hash-chained audit rows, and
//! [`restore_execution_ledger`] rehydrates the ledger after a restart so the
//! duplicate guard and reconciliation know about attempts from the previous
//! life of the process.

use std::sync::Arc;
use std::time::Duration;

use bot_core::audit::{AuditOutcome, AuditTrail};
use bot_core::auth::sha256_hex;
use bot_core::db::execution::ExecutionRepo;
use bot_core::db::repo::{
    OrderRepo, PositionRepo, ReconRepo, RiskEventRepo, SystemEventRepo, TradeRepo, TransactionRepo,
};
use bot_core::db::Database;
use bot_core::events::AppEvent;
use bot_core::execution::{
    ExecutionRecord as LifecycleRecord, ExecutionSink, ExecutionState, ExecutionTransition,
};
use bot_core::lifecycle::Shutdown;
use bot_core::models::{BotModule, ExecutionMode, TradeSource, Venue};
use bot_core::oms::{ExecutionRecord, OrderDraft, OrderManager, OrderStatus};
use bot_core::state::Shared;
use tokio::sync::broadcast;
use tracing::{debug, error, info, warn};

pub struct PersistencePump {
    db: Arc<Database>,
    state: Shared,
    shutdown: Arc<Shutdown>,
}

impl PersistencePump {
    /// Spawn the pump task. Returns its handle (joined during shutdown).
    pub fn spawn(
        db: Arc<Database>,
        state: Shared,
        shutdown: Arc<Shutdown>,
    ) -> tokio::task::JoinHandle<()> {
        let pump = PersistencePump {
            db,
            state,
            shutdown,
        };
        tokio::spawn(async move { pump.run().await })
    }

    async fn run(self) {
        let mut rx = self.state.events.subscribe();
        info!("persistence pump started");
        loop {
            tokio::select! {
                _ = self.shutdown.wait() => {
                    // Drain whatever is already buffered, then stop. A hard
                    // cut here would lose the last events before exit.
                    while let Ok(ev) = rx.try_recv() {
                        self.handle(&ev).await;
                    }
                    info!("persistence pump stopped (shutdown)");
                    break;
                }
                res = rx.recv() => {
                    match res {
                        Ok(ev) => self.handle(&ev).await,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(skipped = n, "persistence pump lagged — durable state may miss events; recovery is not guaranteed");
                            bot_core::obs::metrics::global()
                                .counter(
                                    "bot_persist_lagged_total",
                                    "Events skipped by the persistence pump due to lag.",
                                    &[],
                                )
                                .inc_by(n);
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    }

    fn orders(&self) -> Option<Arc<OrderManager>> {
        self.state.orders().cloned()
    }

    async fn handle(&self, ev: &AppEvent) {
        match ev {
            AppEvent::OrderSent {
                ts,
                module,
                symbol,
                venue,
                mode,
                quote_amount,
                signature,
                signer,
                attempts,
                latency_ms,
            } => {
                self.on_order_sent(
                    *ts,
                    *module,
                    symbol,
                    venue,
                    mode,
                    *quote_amount,
                    signature.as_deref(),
                    signer.as_deref(),
                    *attempts,
                    *latency_ms,
                )
                .await;
            }
            AppEvent::Fill { trade, .. } => self.on_fill(trade).await,
            AppEvent::PositionUpdate { position, .. } => {
                if let Err(e) = PositionRepo::new(self.db.clone()).upsert(position).await {
                    warn!(error = %e, id = %position.id, "position persistence failed");
                }
            }
            AppEvent::PositionClosed { position, .. } => {
                if let Err(e) = PositionRepo::new(self.db.clone()).upsert(position).await {
                    warn!(error = %e, id = %position.id, "closed-position persistence failed");
                }
            }
            AppEvent::RiskRejected {
                module,
                symbol,
                reason,
                ..
            } => {
                let repo = RiskEventRepo::new(self.db.clone());
                if let Err(e) = repo
                    .append(
                        module.as_str(),
                        "rejected",
                        Some(symbol),
                        reason,
                        &serde_json::json!({}),
                    )
                    .await
                {
                    debug!(error = %e, "risk-event persistence failed");
                }
            }
            AppEvent::Error {
                module,
                message,
                fatal,
                ..
            } => {
                let repo = SystemEventRepo::new(self.db.clone());
                let severity = if *fatal { "error" } else { "warn" };
                if let Err(e) = repo
                    .append(
                        "module_error",
                        module.map(|m| m.as_str()),
                        severity,
                        message,
                        &serde_json::json!({}),
                    )
                    .await
                {
                    debug!(error = %e, "system-event persistence failed");
                }
            }
            AppEvent::Lifecycle { message, .. } => {
                let repo = SystemEventRepo::new(self.db.clone());
                if let Err(e) = repo
                    .append("lifecycle", None, "info", message, &serde_json::json!({}))
                    .await
                {
                    debug!(error = %e, "lifecycle persistence failed");
                }
            }
            // Audit events are written by the AuditTrail itself; module
            // status/info/launch/wallet/signal/command events stay in the
            // JSONL journal + metrics (writing them all to SQL would be
            // write amplification without operational value).
            _ => {}
        }
    }

    /// OrderSent → OMS order (Created → Submitted), transaction row and a
    /// reconciliation claim on the signature.
    #[allow(clippy::too_many_arguments)]
    async fn on_order_sent(
        &self,
        ts: chrono::DateTime<chrono::Utc>,
        module: BotModule,
        symbol: &str,
        venue: &str,
        mode: &str,
        quote_amount: f64,
        signature: Option<&str>,
        signer: Option<&str>,
        attempts: Option<u8>,
        latency_ms: Option<u64>,
    ) {
        let Some(mgr) = self.orders() else {
            return;
        };
        // Deterministic intent identity: with a signature it is the anchor;
        // paper/simulated sends key on (module, symbol, ts-millis).
        let idem = match signature {
            Some(sig) => sha256_hex(&format!("ordersent|{module}|{symbol}|{sig}")),
            None => sha256_hex(&format!(
                "ordersent|{module}|{symbol}|{}",
                ts.timestamp_millis()
            )),
        };
        let exec_mode = mode
            .parse::<ExecutionMode>()
            .unwrap_or(ExecutionMode::Paper);
        // Module 3 (TASK 4) creates its OMS order BEFORE publishing OrderSent
        // and attaches the venue order id as `external_id`; that record is
        // the one authoritative order — reuse it instead of minting a second
        // one under an `ordersent|…` key. The module also owns its lifecycle
        // transitions and execution records, so only the venue claim
        // (transaction row + reconciliation queue) is added here.
        let module_owned = match signature {
            Some(sig) if venue == "polymarket" => find_by_external_id(&mgr, sig, module).await,
            _ => None,
        };
        let owned_by_module = module_owned.is_some();
        let order = match module_owned {
            Some(o) => o,
            None => {
                let draft = OrderDraft {
                    idempotency_key: idem,
                    module,
                    side: "buy".into(), // refined by the Fill event when it arrives
                    symbol: symbol.to_string(),
                    venue: venue.to_string(),
                    mode: exec_mode,
                    qty: quote_amount,
                    price: None,
                    meta: serde_json::json!({
                        "quote_amount": quote_amount,
                        "source_event": "order_sent",
                    }),
                };
                let order = match mgr.create(draft).await {
                    Ok(o) => o,
                    Err(e) => {
                        warn!(error = %e, "OMS create failed for OrderSent event");
                        return;
                    }
                };
                if order.status == OrderStatus::Created {
                    let _ = mgr
                        .transition(&order.id, OrderStatus::Submitted, Some("order sent"))
                        .await;
                }
                order
            }
        };
        if let Some(sig) = signature {
            // Polymarket submissions carry the derived CLOB order id in
            // `signature`; they reconcile through the venue adapter queue,
            // not the Solana transaction queue.
            let is_poly = venue == "polymarket";
            if is_poly {
                if !owned_by_module {
                    let _ = mgr
                        .attach_external(&order.id, Some(sig.to_string()), None)
                        .await;
                }
            } else {
                let _ = mgr
                    .attach_external(&order.id, None, Some(sig.to_string()))
                    .await;
            }
            let tx_repo = TransactionRepo::new(self.db.clone());
            let chain = if is_poly { "polymarket" } else { "solana" };
            match tx_repo
                .record_submitted(
                    chain,
                    sig,
                    Some(&order.id),
                    signer,
                    Some(venue),
                    i32::from(attempts.unwrap_or(1)),
                )
                .await
            {
                Ok(_) => {
                    let kind = if is_poly {
                        "polymarket_order"
                    } else {
                        "transaction"
                    };
                    if let Err(e) = ReconRepo::new(self.db.clone()).enqueue(kind, sig).await {
                        debug!(error = %e, "recon enqueue failed");
                    }
                }
                Err(e) => warn!(error = %e, %sig, "transaction persistence failed"),
            }
        }
        if owned_by_module {
            return;
        }
        mgr.record_execution(ExecutionRecord {
            order_id: order.id.clone(),
            ts,
            kind: "send".into(),
            endpoint: Some(venue.to_string()),
            latency_ms,
            ok: true,
            detail: Some(format!("mode={mode} quote={quote_amount}")),
        })
        .await;
    }

    /// Fill → durable trade row + OMS order completion.
    async fn on_fill(&self, trade: &bot_core::models::Trade) {
        if let Err(e) = TradeRepo::new(self.db.clone()).append(trade).await {
            warn!(error = %e, id = %trade.id, "trade persistence failed");
        }
        let Some(mgr) = self.orders() else {
            return;
        };

        // Module 3 (TASK 4) fills name their OMS order (`oms=<id>`); that
        // order's lifecycle (partial fills, cancels after partials) and its
        // execution records are driven by the module itself. Persisting the
        // trade row above is all this layer adds for them.
        if let Some(id) = extract_oms_order_id(trade.note.as_deref()) {
            if mgr.get(&id).await.is_some() {
                return;
            }
        }

        // Find the matching order: by signature (solana path) or create the
        // provider order now (polymarket path — its fills are the first
        // durable evidence of the order).
        let mut order = match &trade.signature {
            Some(sig) => OrderRepo::new(self.db.clone())
                .get_by_signature(sig)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        if order.is_none() {
            // In-memory mirror lookup by signature (the DB may have lagged).
            if let Some(sig) = &trade.signature {
                for o in mgr.list(500).await {
                    if o.signature.as_deref() == Some(sig.as_str()) {
                        order = Some(o);
                        break;
                    }
                }
            }
        }

        let side = if trade.is_buy() { "buy" } else { "sell" };
        let order = match order {
            Some(o) => o,
            None => {
                // Polymarket / paper fills without a preceding OrderSent.
                let external = extract_poly_order_id(trade.note.as_deref());
                let idem = sha256_hex(&format!(
                    "fill|{}|{}|{}",
                    trade.source, trade.symbol, trade.id
                ));
                let draft = OrderDraft {
                    idempotency_key: idem,
                    module: match trade.source {
                        TradeSource::Sniper => BotModule::Sniper,
                        TradeSource::Copy => BotModule::Copy,
                        TradeSource::Polymarket => BotModule::Polymarket,
                        _ => BotModule::Sniper,
                    },
                    side: side.to_string(),
                    symbol: trade.symbol.clone(),
                    venue: trade.venue.as_str().to_string(),
                    mode: trade.mode,
                    qty: trade.amount_out,
                    price: Some(trade.price),
                    meta: serde_json::json!({
                        "trade_id": trade.id,
                        "source_event": "fill",
                        "amount_in": trade.amount_in,
                    }),
                };
                match mgr.create(draft).await {
                    Ok(o) => {
                        if let Some(ext) = external {
                            let _ = mgr
                                .attach_external(&o.id, Some(ext.clone()), trade.signature.clone())
                                .await;
                            // Verify the provider agrees this order matched.
                            if trade.source == TradeSource::Polymarket {
                                if let Err(e) = ReconRepo::new(self.db.clone())
                                    .enqueue("polymarket_order", &ext)
                                    .await
                                {
                                    debug!(error = %e, "poly recon enqueue failed");
                                }
                            }
                        } else if let Some(sig) = &trade.signature {
                            let _ = mgr.attach_external(&o.id, None, Some(sig.clone())).await;
                        }
                        o
                    }
                    Err(e) => {
                        warn!(error = %e, "OMS create failed for Fill event");
                        return;
                    }
                }
            }
        };

        // Drive the lifecycle to its terminal fill state.
        if !order.status.is_terminal() {
            let target = OrderStatus::Filled;
            if let Err(e) = mgr
                .transition(&order.id, target, Some("fill observed"))
                .await
            {
                // Illegal from the current status (e.g. still Created): walk
                // the canonical path first.
                let _ = mgr
                    .transition(&order.id, OrderStatus::Submitted, Some("fill recovery"))
                    .await;
                if let Err(e2) = mgr
                    .transition(&order.id, target, Some("fill observed"))
                    .await
                {
                    debug!(error = %e, error2 = %e2, order = %order.id, "fill transition failed");
                }
            }
        }
        // Claim the fill's signature for reconciliation if it is not already
        // claimed (exit paths publish Fill without a preceding OrderSent).
        // Solana signatures only — Polymarket fills are claimed by CLOB order
        // id via the note-based path above. ON CONFLICT DO NOTHING keeps this
        // idempotent with the OrderSent claim.
        if let Some(sig) = trade
            .signature
            .as_deref()
            .filter(|s| !s.is_empty() && trade.venue != Venue::PolymarketClob)
        {
            let tx_repo = TransactionRepo::new(self.db.clone());
            match tx_repo
                .record_submitted(
                    "solana",
                    sig,
                    Some(&order.id),
                    None,
                    Some(trade.venue.as_str()),
                    1,
                )
                .await
            {
                Ok(_) => {
                    if let Err(e) = ReconRepo::new(self.db.clone())
                        .enqueue("transaction", sig)
                        .await
                    {
                        debug!(error = %e, "fill recon enqueue failed");
                    }
                }
                Err(e) => warn!(error = %e, "fill transaction persistence failed"),
            }
        }
        mgr.record_execution(ExecutionRecord {
            order_id: order.id.clone(),
            ts: trade.ts,
            kind: "confirm".into(),
            endpoint: Some(trade.venue.as_str().to_string()),
            latency_ms: trade.latency_ms,
            ok: true,
            detail: Some(format!(
                "fill {side} qty={} price={} trade={}",
                trade.amount_out, trade.price, trade.id
            )),
        })
        .await;
    }
}

/// Extract the CLOB order id from the note format used by module 3
/// (`"<reason> order=<id>"`).
pub fn extract_poly_order_id(note: Option<&str>) -> Option<String> {
    extract_note_field(note, "order=")
}

/// Extract the OMS order id module 3 (TASK 4) writes into fill notes
/// (`"… oms=<order_id> …"`).
pub fn extract_oms_order_id(note: Option<&str>) -> Option<String> {
    extract_note_field(note, "oms=")
}

fn extract_note_field(note: Option<&str>, key: &str) -> Option<String> {
    let note = note?;
    // Match the key at a token boundary so `oms=` never matches inside a
    // longer word and `order=` never matches inside `venue_order=`.
    let mut search_from = 0usize;
    while let Some(rel) = note[search_from..].find(key) {
        let idx = search_from + rel;
        let at_boundary = idx == 0
            || note[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        if at_boundary {
            let rest = &note[idx + key.len()..];
            let id: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
            return if id.is_empty() { None } else { Some(id) };
        }
        search_from = idx + key.len();
    }
    None
}

/// Find the module-owned OMS order that carries `external_id` (the venue
/// order id) — in-memory mirror first (same process), then the database.
async fn find_by_external_id(
    mgr: &Arc<OrderManager>,
    external_id: &str,
    module: BotModule,
) -> Option<bot_core::oms::Order> {
    mgr.list(500).await.into_iter().find(|o| {
        o.module == module
            && o.external_id
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(external_id))
    })
}

/// Restart recovery: reload open positions + unfinished orders into memory
/// and re-enqueue unverified transactions. Runs BEFORE modules start.
pub async fn restore(db: &Arc<Database>, state: &Shared) {
    // 1) Positions.
    match PositionRepo::new(db.clone()).list_open().await {
        Ok(positions) => {
            let n = state.restore_positions(positions).await;
            if n > 0 {
                info!(restored = n, "open positions restored from the database");
            }
        }
        Err(e) => warn!(error = %e, "position restore failed — starting with an empty book"),
    }

    // 2) Orders (non-terminal → Unknown, reconcilers resolve them).
    if let Some(mgr) = state.orders() {
        match mgr.recover_from_db().await {
            Ok(n) if n > 0 => info!(restored = n, "unfinished orders recovered as Unknown"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "order recovery failed"),
        }
    }

    // 3) Transactions whose confirmation was never observed → recon queue.
    let swept =
        bot_core::recovery::sweep_unresolved_transactions(db, Duration::from_secs(90)).await;
    if swept > 0 {
        info!(swept, "unresolved transactions enqueued for reconciliation");
    }

    // 4) Execution lifecycle ledger: duplicate guard + ambiguous attempts.
    restore_execution_ledger(db).await;
}

/// How many recently settled lifecycle rows are loaded back into the
/// in-memory ledger so the duplicate guard also covers intents that landed
/// shortly before a restart (a replayed feed event must not re-buy).
const LEDGER_RESTORE_RECENT: i64 = 2_000;

/// Rehydrate the process-wide execution ledger from `execution_lifecycle`
/// and apply the restart policy:
///
/// * `Created`/`Validated` rows never produced a broadcast → closed as
///   `Failed(Internal)` (the sink is awaited, but its write failures are
///   swallowed, so an absent Submitted row does not prove no send occurred);
/// * `Submitted`/`Pending` rows may have reached the network → kept live
///   (blocking duplicates) and their signatures enqueued for the
///   reconciliation worker, which resolves them against chain truth.
pub async fn restore_execution_ledger(db: &Arc<Database>) {
    let repo = ExecutionRepo::new(db.clone());
    let ledger = bot_core::execution::ledger();
    let mut rows = match repo.list_open().await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = %e, "execution ledger restore: open rows unreadable — duplicate guard starts empty");
            Vec::new()
        }
    };
    match repo.list_recent(LEDGER_RESTORE_RECENT).await {
        Ok(recent) => rows.extend(recent),
        Err(e) => debug!(error = %e, "execution ledger restore: recent rows unreadable"),
    }
    let loaded = ledger.hydrate(rows).await;
    let ambiguous = ledger.resolve_after_restart().await;
    let recon = ReconRepo::new(db.clone());
    let mut enqueued = 0usize;
    for rec in &ambiguous {
        if let Some(sig) = &rec.signature {
            match recon.enqueue("transaction", sig).await {
                Ok(()) => enqueued += 1,
                Err(e) => debug!(intent = %rec.intent_id, error = %e, "recon enqueue failed"),
            }
        }
    }
    bot_core::obs::metrics::global()
        .counter(
            "bot_execution_restart_recovered_total",
            "Execution attempts found live in the durable ledger at startup, by disposition.",
            &[("disposition", "ambiguous")],
        )
        .inc_by(ambiguous.len() as u64);
    if loaded > 0 || !ambiguous.is_empty() {
        info!(
            loaded,
            ambiguous = ambiguous.len(),
            enqueued,
            "execution ledger restored from the database"
        );
    }
}

// ---------------------------------------------------------------------------
// Execution lifecycle sink (durable rows + audit trail)
// ---------------------------------------------------------------------------

/// Durable + audited sink for the execution lifecycle ledger.
///
/// * With a database: every transition upserts the intent's row in
///   `execution_lifecycle` and appends to `execution_events`. The ledger
///   awaits sinks inline; a successful write precedes later transitions,
///   but write failures are swallowed and do not guarantee durability.
/// * Always: `Submitted`, `Confirmed`, `Failed`, `Expired` and `Reconciled`
///   become hash-chained audit records (`executor` actor), which the audit
///   trail also publishes on the event bus for the dashboard / Telegram.
///
/// Failures are metered and logged, never propagated — persistence must not
/// be able to block or fail an execution.
pub struct ExecutionLedgerSink {
    repo: Option<ExecutionRepo>,
    audit: Arc<AuditTrail>,
}

impl ExecutionLedgerSink {
    pub fn new(db: Option<Arc<Database>>, audit: Arc<AuditTrail>) -> Arc<Self> {
        Arc::new(ExecutionLedgerSink {
            repo: db.map(ExecutionRepo::new),
            audit,
        })
    }

    /// Attach to the process-wide ledger. Call once at startup.
    pub async fn install(self: Arc<Self>) {
        bot_core::execution::ledger().attach_sink(self).await;
    }

    fn meter_failure(op: &str) {
        bot_core::obs::metrics::global()
            .counter(
                "bot_execution_persist_failures_total",
                "Execution lifecycle rows/events that could not be written.",
                &[("op", op)],
            )
            .inc();
    }

    fn audit_outcome(state: ExecutionState, record: &LifecycleRecord) -> Option<AuditOutcome> {
        match state {
            ExecutionState::Submitted | ExecutionState::Confirmed => Some(AuditOutcome::Success),
            ExecutionState::Failed | ExecutionState::Expired => Some(AuditOutcome::Failure),
            ExecutionState::Reconciled => Some(if record.failure.is_some() {
                AuditOutcome::Failure
            } else {
                AuditOutcome::Success
            }),
            ExecutionState::Created | ExecutionState::Validated | ExecutionState::Pending => None,
        }
    }
}

#[async_trait::async_trait]
impl ExecutionSink for ExecutionLedgerSink {
    /// Best-effort entry point kept for callers that ignore durability.
    async fn on_transition(&self, record: &LifecycleRecord, transition: &ExecutionTransition) {
        let _ = self.on_transition_checked(record, transition).await;
    }

    /// The checked path: a lifecycle row or event that could not be written is
    /// reported to the ledger, which keeps the intent on its unpersisted list
    /// and meters it. Returning `Ok` here (the previous behaviour) told the
    /// ledger the durable trail was complete when it was not.
    async fn on_transition_checked(
        &self,
        record: &LifecycleRecord,
        transition: &ExecutionTransition,
    ) -> bot_core::error::BotResult<()> {
        let mut failure: Option<String> = None;
        if let Some(repo) = &self.repo {
            if let Err(e) = repo.upsert(record).await {
                Self::meter_failure("upsert");
                warn!(intent = %record.intent_id, error = %e, "execution lifecycle upsert failed");
                failure = Some(format!("lifecycle upsert: {e}"));
            }
            if let Err(e) = repo.append_event(transition).await {
                Self::meter_failure("event");
                warn!(intent = %record.intent_id, error = %e, "execution event append failed");
                let msg = format!("lifecycle event: {e}");
                failure = Some(match failure {
                    Some(prev) => format!("{prev}; {msg}"),
                    None => msg,
                });
            }
        }
        if let Some(outcome) = Self::audit_outcome(transition.to, record) {
            self.audit
                .record(
                    "executor",
                    &format!("execution.{}", transition.to.as_str()),
                    Some(&record.intent_id),
                    outcome,
                    serde_json::json!({
                        "module": record.module,
                        "label": record.label,
                        "symbol": record.symbol,
                        "wallet": record.wallet,
                        "from": transition.from.map(|s| s.as_str()),
                        "attempt": transition.attempt,
                        "signature": transition.signature,
                        "failure": transition.failure.map(|f| f.as_str()),
                        "reason": transition.reason,
                        "priority_fee_micro_lamports": record.priority_fee_micro_lamports,
                        "last_valid_block_height": record.last_valid_block_height,
                    }),
                )
                .await;
        }
        match failure {
            Some(e) => Err(bot_core::error::BotError::db(e)),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// JSONL journal pump
// ---------------------------------------------------------------------------

/// Rotate a journal when it grows past this size (per file).
const ROTATE_AT_BYTES: u64 = 64 * 1024 * 1024;

/// Append attempts before a record is parked in the dead-letter journal.
const JOURNAL_APPEND_ATTEMPTS: u32 = 3;
/// Backoff between attempts (milliseconds), one per retry.
const JOURNAL_RETRY_BACKOFF_MS: [u64; 2] = [25, 100];

/// The JSONL journal consumer: every event is appended to `events.jsonl`,
/// fills to `trades.jsonl` and position changes to `positions.jsonl`.
/// Appends and flushes per line but does not establish fsync or crash-safe
/// durability. Oversized journals are rotated (archived with a timestamp
/// suffix).
///
/// What a failure does now (it used to be a log line and nothing else):
/// * a write is retried a bounded number of times;
/// * a record that still cannot be written is parked in
///   `journal-dead-letter.jsonl` with its payload, so it is replayable;
/// * consumer lag is metered AND declared in the dead-letter journal as a
///   `gap` entry carrying the number of skipped events — the journal's hole
///   is visible instead of silent.
pub struct JournalPump {
    store: bot_core::storage::Store,
    state: Shared,
    shutdown: Arc<Shutdown>,
}

/// Meter one journal write failure that survived its retries.
fn meter_journal_failure(journal: &str) {
    bot_core::obs::metrics::global()
        .counter(
            "bot_journal_dead_letter_total",
            "Journal records parked in the dead-letter file after bounded retries.",
            &[("journal", journal)],
        )
        .inc();
}

/// Meter (and expose) how many events the journal consumer has skipped.
fn meter_journal_lag(skipped: u64) {
    let metrics = bot_core::obs::metrics::global();
    metrics
        .counter(
            "bot_journal_lag_skipped_total",
            "Events the journal consumer skipped because it lagged the event bus.",
            &[],
        )
        .inc_by(skipped);
    metrics
        .gauge(
            "bot_journal_lag_skipped_last",
            "Events skipped by the most recent journal-consumer lag.",
            &[],
        )
        .set(i64::try_from(skipped).unwrap_or(i64::MAX));
}

impl JournalPump {
    pub fn spawn(
        store: bot_core::storage::Store,
        state: Shared,
        shutdown: Arc<Shutdown>,
    ) -> tokio::task::JoinHandle<()> {
        let pump = JournalPump {
            store,
            state,
            shutdown,
        };
        tokio::spawn(async move { pump.run().await })
    }

    async fn run(self) {
        use bot_core::storage::JournalKind;
        let mut rx = self.state.events.subscribe();
        let mut rotate_ticker = tokio::time::interval(Duration::from_secs(60));
        rotate_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        info!(dir = %self.store.dir().display(), "jsonl journal pump started");
        loop {
            tokio::select! {
                _ = self.shutdown.wait() => {
                    while let Ok(ev) = rx.try_recv() {
                        self.write(&ev).await;
                    }
                    info!("journal pump stopped (shutdown)");
                    break;
                }
                _ = rotate_ticker.tick() => {
                    self.rotate_if_needed(JournalKind::Events).await;
                    self.rotate_if_needed(JournalKind::Trades).await;
                    self.rotate_if_needed(JournalKind::Positions).await;
                }
                res = rx.recv() => {
                    match res {
                        Ok(ev) => self.write(&ev).await,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            meter_journal_lag(n);
                            warn!(skipped = n, "journal pump lagged — journal has a gap");
                            self.declare_gap(n).await;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    }

    /// Declare a consumer-lag hole in the dead-letter journal. The skipped
    /// events are gone from the bus; this records HOW MANY and WHEN so an
    /// operator (or reconcile) can see the journal is incomplete. No rows are
    /// invented to fill the hole.
    async fn declare_gap(&self, skipped: u64) {
        let entry = bot_core::storage::DeadLetter {
            at: chrono::Utc::now(),
            journal: "gap".into(),
            reason: "consumer_lagged".into(),
            attempts: 0,
            error: None,
            payload: serde_json::json!({ "skipped_events": skipped }),
        };
        if let Err(e) = self.store.append_dead_letter(&entry).await {
            warn!(error = %e, skipped, "could not record the journal gap in the dead-letter file");
        }
    }

    /// Append with a bounded retry, then park the record instead of losing it.
    async fn append_durable<F, Fut, T>(&self, journal: &str, value: &T, mut write: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bot_core::error::BotResult<()>>,
        T: serde::Serialize,
    {
        let mut last_error = String::new();
        for attempt in 1..=JOURNAL_APPEND_ATTEMPTS {
            match write().await {
                Ok(()) => return,
                Err(e) => {
                    last_error = e.to_string();
                    if attempt < JOURNAL_APPEND_ATTEMPTS {
                        let backoff = JOURNAL_RETRY_BACKOFF_MS[usize::try_from(attempt - 1)
                            .unwrap_or(JOURNAL_RETRY_BACKOFF_MS.len() - 1)
                            .min(JOURNAL_RETRY_BACKOFF_MS.len() - 1)];
                        warn!(
                            journal,
                            attempt, error = %last_error, "journal append failed — retrying"
                        );
                        tokio::time::sleep(Duration::from_millis(backoff)).await;
                    }
                }
            }
        }
        // Retries exhausted: the record must survive somewhere.
        meter_journal_failure(journal);
        warn!(
            journal,
            attempts = JOURNAL_APPEND_ATTEMPTS,
            error = %last_error,
            "journal append failed after retries — parking in the dead-letter journal"
        );
        let payload = serde_json::to_value(value)
            .unwrap_or_else(|e| serde_json::json!({ "serialization_error": e.to_string() }));
        let entry = bot_core::storage::DeadLetter {
            at: chrono::Utc::now(),
            journal: journal.into(),
            reason: "append_failed".into(),
            attempts: JOURNAL_APPEND_ATTEMPTS,
            error: Some(last_error),
            payload,
        };
        if let Err(e) = self.store.append_dead_letter(&entry).await {
            // Nothing else can be done in-process; this is the loudest signal.
            error!(journal, error = %e, "DEAD-LETTER WRITE FAILED — record is lost");
        }
    }

    async fn write(&self, ev: &AppEvent) {
        // Append the typed journals first (money rows), then the event log.
        match ev {
            AppEvent::Fill { trade, .. } => {
                self.append_durable("trades", trade, || self.store.append_trade(trade))
                    .await;
            }
            AppEvent::PositionUpdate { position, .. }
            | AppEvent::PositionClosed { position, .. } => {
                self.append_durable("positions", position, || {
                    self.store.append_position(position)
                })
                .await;
            }
            _ => {}
        }
        self.append_durable("events", ev, || self.store.append_event(ev))
            .await;
    }

    async fn rotate_if_needed(&self, kind: bot_core::storage::JournalKind) {
        let path = match kind {
            bot_core::storage::JournalKind::Trades => self.store.trades_path().to_path_buf(),
            bot_core::storage::JournalKind::Positions => self.store.positions_path().to_path_buf(),
            bot_core::storage::JournalKind::Events => self.store.events_path().to_path_buf(),
        };
        if self.store.size_of(&path).await > ROTATE_AT_BYTES {
            match self.store.rotate(kind).await {
                Ok(Some(archive)) => info!(?kind, archive = %archive.display(), "journal rotated"),
                Ok(None) => {}
                Err(e) => {
                    bot_core::obs::metrics::global()
                        .counter(
                            "bot_journal_rotation_failures_total",
                            "Journal rotations that failed (the live file keeps growing).",
                            &[("journal", kind.as_str())],
                        )
                        .inc();
                    warn!(error = %e, ?kind, "journal rotation failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poly_order_id_extraction_matches_module_format() {
        assert_eq!(
            extract_poly_order_id(Some("momentum burst order=0xabc123")),
            Some("0xabc123".into())
        );
        assert_eq!(extract_poly_order_id(Some("order=abc")), Some("abc".into()));
        assert_eq!(extract_poly_order_id(Some("no id here")), None);
        assert_eq!(extract_poly_order_id(Some("order=")), None);
        assert_eq!(extract_poly_order_id(None), None);
        assert_eq!(
            extract_poly_order_id(Some("x order=id1 trailing")),
            Some("id1".into()),
            "stops at whitespace"
        );
    }

    #[test]
    fn oms_order_id_extraction_matches_task4_fill_notes() {
        let note = "Yes order=0xabc oms=ord_42 fill=0xabc:trade:9";
        assert_eq!(extract_oms_order_id(Some(note)), Some("ord_42".into()));
        assert_eq!(extract_poly_order_id(Some(note)), Some("0xabc".into()));
        // Token boundaries: `venue_order=` is not `order=`, `atoms=` is not
        // `oms=`.
        assert_eq!(extract_poly_order_id(Some("venue_order=1")), None);
        assert_eq!(extract_oms_order_id(Some("atoms=1")), None);
        assert_eq!(
            extract_oms_order_id(Some("atoms=1 oms=2")),
            Some("2".into())
        );
        assert_eq!(extract_oms_order_id(Some("oms=")), None);
        assert_eq!(extract_oms_order_id(None), None);
    }
}

/// A journal write failure must leave a replayable artefact, and a consumer
/// lag hole must be declared. Both used to be a log line and nothing else.
#[cfg(test)]
mod journal_durability_tests {
    use super::*;
    use bot_core::config::AppConfig;
    use bot_core::state::AppState;
    use bot_core::storage::Store;

    async fn pump_with_unwritable_events() -> (JournalPump, Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("journal-dl-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        // A DIRECTORY where the events file should be: every append fails.
        tokio::fs::create_dir_all(dir.join("events.jsonl"))
            .await
            .unwrap();
        let store = Store::from_dir(&dir);
        let pump = JournalPump {
            store: store.clone(),
            state: AppState::new(AppConfig::from_defaults()),
            shutdown: Shutdown::new(),
        };
        (pump, store, dir)
    }

    fn info(message: &str) -> AppEvent {
        AppEvent::Info {
            ts: chrono::Utc::now(),
            module: None,
            message: message.into(),
        }
    }

    #[tokio::test]
    async fn a_record_that_cannot_be_appended_is_parked_with_its_payload() {
        let (pump, store, dir) = pump_with_unwritable_events().await;
        pump.write(&info("must survive")).await;
        let parked = store.load_dead_letters().await.unwrap();
        assert_eq!(parked.len(), 1, "the record must be parked exactly once");
        assert_eq!(parked[0].journal, "events");
        assert_eq!(parked[0].reason, "append_failed");
        assert_eq!(parked[0].attempts, JOURNAL_APPEND_ATTEMPTS);
        assert!(parked[0].error.is_some());
        assert_eq!(parked[0].payload["message"], "must survive");
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn a_lag_hole_is_declared_without_inventing_rows() {
        let (pump, store, dir) = pump_with_unwritable_events().await;
        pump.declare_gap(9).await;
        let parked = store.load_dead_letters().await.unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].journal, "gap");
        assert_eq!(parked[0].reason, "consumer_lagged");
        assert_eq!(parked[0].payload["skipped_events"], 9);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn a_writable_journal_parks_nothing() {
        let dir = std::env::temp_dir().join(format!("journal-ok-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let store = Store::from_dir(&dir);
        let pump = JournalPump {
            store: store.clone(),
            state: AppState::new(AppConfig::from_defaults()),
            shutdown: Shutdown::new(),
        };
        pump.write(&info("happy path")).await;
        assert!(store.load_dead_letters().await.unwrap().is_empty());
        assert_eq!(store.load_events().await.unwrap().len(), 1);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}

//! Repository layer — every SQL statement in the codebase lives here.
//!
//! Conventions:
//! * Runtime-checked queries (`sqlx::query`), never `query!` macros: the
//!   build does not need a live database.
//! * Writes are upserts or guarded inserts so retries after ambiguous
//!   failures cannot duplicate state.
//! * Every call goes through [`Database::timed`] (timeout + metering).
//! * Money/quantities are `double precision` mirroring the app's f64 model;
//!   the DB never performs money arithmetic.

use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::Row;

use crate::db::{Database, TimedDbError};
use crate::models::{
    BotModule, ExecutionMode, Position, PositionSide, PositionStatus, Trade, TradeSource, Venue,
};
use crate::oms::{ExecutionRecord, Order, OrderStatus};

type RepoResult<T> = Result<T, TimedDbError>;

fn ts(row: &PgRow, col: &str) -> Option<DateTime<Utc>> {
    row.try_get::<DateTime<Utc>, _>(col).ok()
}

// ---------------------------------------------------------------------------
// Orders
// ---------------------------------------------------------------------------

pub struct OrderRepo {
    db: Arc<Database>,
}

impl OrderRepo {
    pub fn new(db: Arc<Database>) -> Self {
        OrderRepo { db }
    }

    fn map(row: &PgRow) -> Order {
        let module_s: String = row.try_get("module").unwrap_or_default();
        let mode_s: String = row.try_get("mode").unwrap_or_default();
        let status_s: String = row.try_get("status").unwrap_or_default();
        Order {
            id: row.try_get("id").unwrap_or_default(),
            idempotency_key: row.try_get("idempotency_key").unwrap_or_default(),
            module: BotModule::from_str(&module_s).unwrap_or(BotModule::Sniper),
            side: row.try_get("side").unwrap_or_default(),
            symbol: row.try_get("symbol").unwrap_or_default(),
            venue: row.try_get("venue").unwrap_or_default(),
            mode: ExecutionMode::from_str(&mode_s).unwrap_or(ExecutionMode::Paper),
            status: OrderStatus::parse(&status_s).unwrap_or(OrderStatus::Unknown),
            qty: row.try_get("qty").unwrap_or(0.0),
            price: row.try_get("price").ok(),
            external_id: row.try_get("external_id").ok(),
            signature: row.try_get("signature").ok(),
            error: row.try_get("error").ok(),
            meta: row.try_get("meta").unwrap_or(serde_json::json!({})),
            created_at: ts(row, "created_at").unwrap_or_else(Utc::now),
            updated_at: ts(row, "updated_at").unwrap_or_else(Utc::now),
            submitted_at: ts(row, "submitted_at"),
            finished_at: ts(row, "finished_at"),
        }
    }

    /// Insert unless the idempotency key already exists.
    /// `Ok(true)` = inserted, `Ok(false)` = duplicate key (caller should
    /// fetch + reuse the existing order).
    pub async fn insert_if_absent(&self, o: &Order) -> RepoResult<bool> {
        // 0026: the idempotency arbiter is the tenant composite
        // (organization_id, idempotency_key) — the legacy plane binds
        // the deployment organization explicitly.
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let res = self
            .db
            .timed(
                "order_insert",
                sqlx::query(
                    r#"INSERT INTO orders
                        (organization_id, id, idempotency_key, module, side, symbol,
                         venue, mode, status, qty, price, external_id, signature,
                         error, meta, created_at, updated_at, submitted_at, finished_at)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
                       ON CONFLICT (organization_id, idempotency_key) DO NOTHING"#,
                )
                .bind(org)
                .bind(&o.id)
                .bind(&o.idempotency_key)
                .bind(o.module.as_str())
                .bind(&o.side)
                .bind(&o.symbol)
                .bind(&o.venue)
                .bind(o.mode.as_str())
                .bind(o.status.as_str())
                .bind(o.qty)
                .bind(o.price)
                .bind(&o.external_id)
                .bind(&o.signature)
                .bind(&o.error)
                .bind(&o.meta)
                .bind(o.created_at)
                .bind(o.updated_at)
                .bind(o.submitted_at)
                .bind(o.finished_at)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Full upsert used for mirror refresh + recovery writes.
    pub async fn upsert(&self, o: &Order) -> RepoResult<()> {
        // `orders.id` stays the GLOBAL app-assigned primary key; the
        // conflict leg is tenant-guarded so a cross-tenant id
        // collision can never mutate another tenant's order.
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        self.db
            .timed(
                "order_upsert",
                sqlx::query(
                    r#"INSERT INTO orders
                        (organization_id, id, idempotency_key, module, side, symbol,
                         venue, mode, status, qty, price, external_id, signature,
                         error, meta, created_at, updated_at, submitted_at, finished_at)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
                       ON CONFLICT (id) DO UPDATE SET
                         status = EXCLUDED.status,
                         qty = EXCLUDED.qty,
                         price = EXCLUDED.price,
                         external_id = COALESCE(EXCLUDED.external_id, orders.external_id),
                         signature = COALESCE(EXCLUDED.signature, orders.signature),
                         error = EXCLUDED.error,
                         meta = EXCLUDED.meta,
                         updated_at = EXCLUDED.updated_at,
                         submitted_at = COALESCE(EXCLUDED.submitted_at, orders.submitted_at),
                         finished_at = EXCLUDED.finished_at
                       WHERE orders.organization_id = $1"#,
                )
                .bind(org)
                .bind(&o.id)
                .bind(&o.idempotency_key)
                .bind(o.module.as_str())
                .bind(&o.side)
                .bind(&o.symbol)
                .bind(&o.venue)
                .bind(o.mode.as_str())
                .bind(o.status.as_str())
                .bind(o.qty)
                .bind(o.price)
                .bind(&o.external_id)
                .bind(&o.signature)
                .bind(&o.error)
                .bind(&o.meta)
                .bind(o.created_at)
                .bind(o.updated_at)
                .bind(o.submitted_at)
                .bind(o.finished_at)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Status transition + history row in one statement batch.
    pub async fn set_status(
        &self,
        o: &Order,
        from: OrderStatus,
        reason: Option<&str>,
    ) -> RepoResult<()> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let mut tx = self.db.pool().begin().await.map_err(TimedDbError::Error)?;
        sqlx::query(
            r#"UPDATE orders SET status = $3, updated_at = $4,
                     submitted_at = COALESCE(submitted_at, $5),
                     finished_at = $6, error = COALESCE($7, error)
               WHERE organization_id = $1 AND id = $2"#,
        )
        .bind(org)
        .bind(&o.id)
        .bind(o.status.as_str())
        .bind(o.updated_at)
        .bind(o.submitted_at)
        .bind(o.finished_at)
        .bind(if o.status == OrderStatus::Failed {
            o.error.clone()
        } else {
            None
        })
        .execute(&mut *tx)
        .await
        .map_err(TimedDbError::Error)?;
        sqlx::query(
            r#"INSERT INTO order_status_history
                   (organization_id, order_id, from_status, to_status, reason)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind(org)
        .bind(&o.id)
        .bind(from.as_str())
        .bind(o.status.as_str())
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(TimedDbError::Error)?;
        tx.commit().await.map_err(TimedDbError::Error)?;
        Ok(())
    }

    pub async fn update_external(&self, o: &Order) -> RepoResult<()> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        self.db
            .timed(
                "order_external",
                sqlx::query(
                    r#"UPDATE orders SET external_id = COALESCE($3, external_id),
                              signature = COALESCE($4, signature), updated_at = $5
                        WHERE organization_id = $1 AND id = $2"#,
                )
                .bind(org)
                .bind(&o.id)
                .bind(&o.external_id)
                .bind(&o.signature)
                .bind(o.updated_at)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn get(&self, id: &str) -> RepoResult<Option<Order>> {
        let row = self
            .db
            .timed(
                "order_get",
                sqlx::query("SELECT * FROM orders WHERE organization_id = $1 AND id = $2")
                    .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                    .bind(id)
                    .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.as_ref().map(Self::map))
    }

    pub async fn get_by_key(&self, key: &str) -> RepoResult<Option<Order>> {
        let row = self
            .db
            .timed(
                "order_get_by_key",
                sqlx::query(
                    "SELECT * FROM orders WHERE organization_id = $1 AND idempotency_key = $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(key)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.as_ref().map(Self::map))
    }

    pub async fn get_by_signature(&self, sig: &str) -> RepoResult<Option<Order>> {
        let row = self
            .db
            .timed(
                "order_get_by_sig",
                sqlx::query(
                    "SELECT * FROM orders WHERE organization_id = $1 AND signature = $2 \
                     ORDER BY created_at DESC LIMIT 1",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(sig)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.as_ref().map(Self::map))
    }

    /// All orders in non-terminal states (recovery + reconciliation input).
    pub async fn list_incomplete(&self) -> RepoResult<Vec<Order>> {
        let rows = self
            .db
            .timed(
                "orders_incomplete",
                sqlx::query(
                    r#"SELECT * FROM orders
                        WHERE organization_id = $1
                          AND status NOT IN
                              ('filled','failed','cancelled','expired','reconciled')
                        ORDER BY created_at ASC, id ASC LIMIT 5000"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<Order>> {
        let rows = self
            .db
            .timed(
                "orders_recent",
                sqlx::query(
                    "SELECT * FROM orders WHERE organization_id = $1 \
                     ORDER BY created_at DESC LIMIT $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(limit.clamp(1, 1000))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    pub async fn append_execution(&self, rec: &ExecutionRecord) -> RepoResult<()> {
        self.db
            .timed(
                "execution_append",
                sqlx::query(
                    r#"INSERT INTO executions
                           (organization_id, order_id, ts, kind, endpoint, latency_ms, ok, detail)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8)"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(&rec.order_id)
                .bind(rec.ts)
                .bind(&rec.kind)
                .bind(&rec.endpoint)
                .bind(rec.latency_ms.map(|v| v as i64))
                .bind(rec.ok)
                .bind(&rec.detail)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Positions & trades
// ---------------------------------------------------------------------------

pub struct PositionRepo {
    db: Arc<Database>,
}

impl PositionRepo {
    pub fn new(db: Arc<Database>) -> Self {
        PositionRepo { db }
    }

    fn map(row: &PgRow) -> Position {
        let mut p = Position::new(
            row.try_get("id").unwrap_or_default(),
            TradeSource::parse(&row.try_get::<String, _>("source").unwrap_or_default())
                .unwrap_or(TradeSource::Manual),
            Venue::parse(&row.try_get::<String, _>("venue").unwrap_or_default())
                .unwrap_or(Venue::Paper),
            ExecutionMode::from_str(&row.try_get::<String, _>("mode").unwrap_or_default())
                .unwrap_or(ExecutionMode::Paper),
            row.try_get("symbol").unwrap_or_default(),
            row.try_get("symbol_display").unwrap_or_default(),
            row.try_get("quote_symbol").unwrap_or_default(),
        );
        p.status = PositionStatus::parse(&row.try_get::<String, _>("status").unwrap_or_default())
            .unwrap_or(PositionStatus::Open);
        p.qty = row.try_get("qty").unwrap_or(0.0);
        p.avg_entry = row.try_get("avg_entry").unwrap_or(0.0);
        p.cost_basis = row.try_get("cost_basis").unwrap_or(0.0);
        p.realized_quote = row.try_get("realized_quote").unwrap_or(0.0);
        p.realized_pnl_quote = row.try_get("realized_pnl_quote").ok().flatten();
        p.realized_at = row.try_get("realized_at").ok().flatten();
        p.last_mark = row.try_get("last_mark").unwrap_or(0.0);
        p.stop_loss = row.try_get("stop_loss").ok().flatten();
        p.take_profit = row.try_get("take_profit").ok().flatten();
        p.trailing_stop = row.try_get("trailing_stop").ok().flatten();
        p.trailing_high_water = row.try_get("trailing_high_water").ok().flatten();
        p.max_hold_secs = row.try_get("max_hold_secs").ok().flatten();
        p.entry_signature = row.try_get("entry_signature").ok().flatten();
        p.exit_signature = row.try_get("exit_signature").ok().flatten();
        p.entry_latency_ms = row
            .try_get::<Option<i64>, _>("entry_latency_ms")
            .ok()
            .flatten()
            .map(|v| v.max(0) as u64);
        p.copied_wallet = row.try_get("copied_wallet").ok().flatten();
        p.market_id = row.try_get("market_id").ok().flatten();
        p.outcome = row.try_get("outcome").ok().flatten();
        p.reason_closed = row.try_get("reason_closed").ok().flatten();
        if let Some(t) = ts(row, "opened_at") {
            p.opened_at = t;
        }
        if let Some(t) = ts(row, "updated_at") {
            p.updated_at = t;
        }
        p.closed_at = ts(row, "closed_at");
        p
    }

    /// Upsert the full position row (open, closing or terminal).
    pub async fn upsert(&self, p: &Position) -> RepoResult<()> {
        // `positions.id` stays the GLOBAL app-assigned primary key; the
        // conflict leg is tenant-guarded (same shape as the tenant
        // data plane's TenantPositionWrite::upsert).
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let result = self
            .db
            .timed(
                "position_upsert",
                sqlx::query(
                    r#"INSERT INTO positions
                        (organization_id, id, source, venue, mode, status, symbol,
                         symbol_display, quote_symbol, qty, avg_entry, cost_basis,
                         realized_quote, realized_pnl_quote, realized_at, last_mark, stop_loss, take_profit,
                         trailing_stop, trailing_high_water, max_hold_secs,
                         entry_signature, exit_signature, entry_latency_ms,
                         copied_wallet, market_id, outcome, reason_closed,
                         opened_at, updated_at, closed_at)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,
                               $18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31)
                       ON CONFLICT (id) DO UPDATE SET
                         status = EXCLUDED.status, qty = EXCLUDED.qty,
                         avg_entry = EXCLUDED.avg_entry, cost_basis = EXCLUDED.cost_basis,
                         realized_quote = EXCLUDED.realized_quote,
                         realized_pnl_quote = EXCLUDED.realized_pnl_quote,
                         realized_at = EXCLUDED.realized_at,
                         last_mark = EXCLUDED.last_mark, stop_loss = EXCLUDED.stop_loss,
                         take_profit = EXCLUDED.take_profit,
                         trailing_stop = EXCLUDED.trailing_stop,
                         trailing_high_water = EXCLUDED.trailing_high_water,
                         max_hold_secs = EXCLUDED.max_hold_secs,
                         exit_signature = EXCLUDED.exit_signature,
                         reason_closed = EXCLUDED.reason_closed,
                         updated_at = EXCLUDED.updated_at,
                         closed_at = EXCLUDED.closed_at
                       AND positions.organization_id = $1
                       AND positions.source = EXCLUDED.source
                       AND positions.venue = EXCLUDED.venue
                       AND positions.mode = EXCLUDED.mode
                       AND positions.symbol = EXCLUDED.symbol
                       AND positions.entry_signature IS NOT DISTINCT FROM EXCLUDED.entry_signature
                       AND positions.copied_wallet IS NOT DISTINCT FROM EXCLUDED.copied_wallet
                       AND positions.market_id IS NOT DISTINCT FROM EXCLUDED.market_id
                       AND positions.outcome IS NOT DISTINCT FROM EXCLUDED.outcome"#,
                )
                .bind(org)
                .bind(&p.id)
                .bind(p.source.as_str())
                .bind(p.venue.as_str())
                .bind(p.mode.as_str())
                .bind(p.status.as_str())
                .bind(&p.symbol)
                .bind(&p.symbol_display)
                .bind(&p.quote_symbol)
                .bind(p.qty)
                .bind(p.avg_entry)
                .bind(p.cost_basis)
                .bind(p.realized_quote)
                .bind(p.realized_pnl_quote)
                .bind(p.realized_at)
                .bind(p.last_mark)
                .bind(p.stop_loss)
                .bind(p.take_profit)
                .bind(p.trailing_stop)
                .bind(p.trailing_high_water)
                .bind(p.max_hold_secs)
                .bind(&p.entry_signature)
                .bind(&p.exit_signature)
                .bind(p.entry_latency_ms.map(|v| v as i64))
                .bind(&p.copied_wallet)
                .bind(&p.market_id)
                .bind(&p.outcome)
                .bind(&p.reason_closed)
                .bind(p.opened_at)
                .bind(p.updated_at)
                .bind(p.closed_at)
                .execute(self.db.pool()),
            )
            .await?;
        if crate::db::identity_collision_guard::classify_fenced_upsert(result.rows_affected())
            != crate::db::identity_collision_guard::UpsertOutcome::Accepted
        {
            return Err(TimedDbError::Conflict(
                crate::db::identity_collision_guard::POSITION_IDENTITY_CONFLICT_LABEL,
            ));
        }
        Ok(())
    }

    /// All live positions (open or closing) — restart recovery and book
    /// sync require the complete set, not an arbitrary prefix. This loads
    /// all matching rows into memory and can be expensive for large books.
    pub async fn list_open(&self) -> RepoResult<Vec<Position>> {
        let rows = self
            .db
            .timed(
                "positions_open",
                sqlx::query(
                    r#"SELECT * FROM positions
                        WHERE organization_id = $1 AND status IN ('open','closing')
                        ORDER BY opened_at ASC, id ASC"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    pub async fn get(&self, id: &str) -> RepoResult<Option<Position>> {
        let row = self
            .db
            .timed(
                "position_get",
                sqlx::query("SELECT * FROM positions WHERE organization_id = $1 AND id = $2")
                    .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                    .bind(id)
                    .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.as_ref().map(Self::map))
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<Position>> {
        let rows = self
            .db
            .timed(
                "positions_recent",
                sqlx::query(
                    "SELECT * FROM positions WHERE organization_id = $1 \
                     ORDER BY updated_at DESC LIMIT $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(limit.clamp(1, 1000))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }
}

pub struct TradeRepo {
    db: Arc<Database>,
}

impl TradeRepo {
    pub fn new(db: Arc<Database>) -> Self {
        TradeRepo { db }
    }

    /// Append a fill. Exact same-id retries succeed; different payloads or
    /// tenants return a conflict instead of silently discarding a fill.
    /// An exact retry performs a no-op UPDATE and can fire update triggers.
    pub async fn append(&self, t: &Trade) -> RepoResult<()> {
        let result = self.db
            .timed(
                "trade_append",
                sqlx::query(
                    r#"INSERT INTO trades
                        (organization_id, id, ts, source, venue, mode, side, symbol,
                         symbol_display, amount_in, amount_out, quote_symbol, price,
                         fee, slippage_bps, signature, position_id, note, latency_ms)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
                       ON CONFLICT (id) DO UPDATE SET id = trades.id
                       WHERE ROW(trades.organization_id, trades.ts, trades.source, trades.venue,
                                 trades.mode, trades.side, trades.symbol, trades.symbol_display,
                                 trades.amount_in, trades.amount_out, trades.quote_symbol,
                                 trades.price, trades.fee, trades.slippage_bps, trades.signature,
                                 trades.position_id, trades.note, trades.latency_ms)
                         IS NOT DISTINCT FROM
                             ROW(EXCLUDED.organization_id, EXCLUDED.ts, EXCLUDED.source, EXCLUDED.venue,
                                 EXCLUDED.mode, EXCLUDED.side, EXCLUDED.symbol, EXCLUDED.symbol_display,
                                 EXCLUDED.amount_in, EXCLUDED.amount_out, EXCLUDED.quote_symbol,
                                 EXCLUDED.price, EXCLUDED.fee, EXCLUDED.slippage_bps, EXCLUDED.signature,
                                 EXCLUDED.position_id, EXCLUDED.note, EXCLUDED.latency_ms)"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(&t.id)
                .bind(t.ts)
                .bind(t.source.as_str())
                .bind(t.venue.as_str())
                .bind(t.mode.as_str())
                .bind(t.side.as_str())
                .bind(&t.symbol)
                .bind(&t.symbol_display)
                .bind(t.amount_in)
                .bind(t.amount_out)
                .bind(&t.quote_symbol)
                .bind(t.price)
                .bind(t.fee)
                .bind(t.slippage_bps as i64)
                .bind(&t.signature)
                .bind(&t.position_id)
                .bind(&t.note)
                .bind(t.latency_ms.map(|v| v as i64))
                .execute(self.db.pool()),
            )
            .await?;
        if result.rows_affected() != 1 {
            return Err(TimedDbError::Conflict("trade_id"));
        }
        Ok(())
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<Trade>> {
        let rows = self
            .db
            .timed(
                "trades_recent",
                sqlx::query(
                    "SELECT * FROM trades WHERE organization_id = $1 ORDER BY ts DESC LIMIT $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(limit.clamp(1, 1000))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    /// Chronological fill history of one position — the authoritative
    /// execution data PnL reconstruction replays (Prompt 2 §K).
    pub async fn list_for_position(&self, position_id: &str) -> RepoResult<Vec<Trade>> {
        let rows = self
            .db
            .timed(
                "trades_for_position",
                sqlx::query(
                    "SELECT * FROM trades WHERE organization_id = $1 AND position_id = $2 \
                     ORDER BY ts ASC",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(position_id)
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    fn map(row: &PgRow) -> Trade {
        Trade {
            id: row.try_get("id").unwrap_or_default(),
            ts: ts(row, "ts").unwrap_or_else(Utc::now),
            source: TradeSource::parse(&row.try_get::<String, _>("source").unwrap_or_default())
                .unwrap_or(TradeSource::Manual),
            venue: Venue::parse(&row.try_get::<String, _>("venue").unwrap_or_default())
                .unwrap_or(Venue::Paper),
            mode: ExecutionMode::from_str(&row.try_get::<String, _>("mode").unwrap_or_default())
                .unwrap_or(ExecutionMode::Paper),
            side: PositionSide::parse(&row.try_get::<String, _>("side").unwrap_or_default())
                .unwrap_or(PositionSide::Long),
            symbol: row.try_get("symbol").unwrap_or_default(),
            symbol_display: row.try_get("symbol_display").unwrap_or_default(),
            amount_in: row.try_get("amount_in").unwrap_or(0.0),
            amount_out: row.try_get("amount_out").unwrap_or(0.0),
            quote_symbol: row.try_get("quote_symbol").unwrap_or_default(),
            price: row.try_get("price").unwrap_or(0.0),
            fee: row.try_get("fee").unwrap_or(0.0),
            slippage_bps: row
                .try_get::<Option<i64>, _>("slippage_bps")
                .ok()
                .flatten()
                .unwrap_or(0)
                .max(0) as u64,
            signature: row.try_get("signature").ok().flatten(),
            position_id: row.try_get("position_id").ok().flatten(),
            note: row.try_get("note").ok().flatten(),
            latency_ms: row
                .try_get::<Option<i64>, _>("latency_ms")
                .ok()
                .flatten()
                .map(|v| v.max(0) as u64),
        }
    }
}

// ---------------------------------------------------------------------------
// Dedup (restart-safe) + idempotency
// ---------------------------------------------------------------------------

pub struct DedupRepo {
    db: Arc<Database>,
}

impl DedupRepo {
    pub fn new(db: Arc<Database>) -> Self {
        DedupRepo { db }
    }

    /// Atomic first-arrival check. `Ok(true)` = this call is the FIRST for
    /// (namespace, key) — the caller may act. `Ok(false)` = already seen.
    ///
    /// The TTL is enforced HERE, not deferred to `cleanup_expired`. A row whose
    /// `expires_at` has passed is reclaimed by the same statement, so the dedup
    /// window is the window the caller asked for. Previously the expiry was
    /// advisory: `ON CONFLICT … DO NOTHING` made an expired row a permanent
    /// duplicate until the hourly leased cleanup happened to delete it, so a
    /// 60-second window behaved like "up to an hour". `expires_at IS NULL`
    /// still means no expiry (a zero TTL) — the one indefinite case.
    pub async fn mark(&self, ns: &str, key: &str, ttl: std::time::Duration) -> RepoResult<bool> {
        let expires = if ttl.is_zero() {
            None
        } else {
            Some(Utc::now() + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::days(7)))
        };
        // 0027: dedup identity is (organization_id, namespace, key) —
        // the same namespace+key can be marked by another tenant
        // independently; this tenant's mark is invisible to theirs.
        let res = self
            .db
            .timed(
                "dedup_mark",
                sqlx::query(
                    r#"INSERT INTO dedup_keys (organization_id, namespace, key, expires_at)
                       VALUES ($1, $2, $3, $4)
                       ON CONFLICT (organization_id, namespace, key) DO UPDATE
                          SET expires_at = EXCLUDED.expires_at,
                              first_seen_at = now()
                        WHERE dedup_keys.expires_at IS NOT NULL
                          AND dedup_keys.expires_at <= now()"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(ns)
                .bind(key)
                .bind(expires)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Remove a key (used when a transaction provably did not land and the
    /// operation may legitimately be retried).
    pub async fn forget(&self, ns: &str, key: &str) -> RepoResult<()> {
        self.db
            .timed(
                "dedup_forget",
                sqlx::query(
                    "DELETE FROM dedup_keys \
                     WHERE organization_id = $1 AND namespace = $2 AND key = $3",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(ns)
                .bind(key)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Is `(namespace, key)` still inside its dedup window?
    ///
    /// Expired rows are physically present until cleanup runs, so the read must
    /// filter on the window itself; otherwise the answer depends on when the
    /// hourly housekeeping last happened to run.
    pub async fn exists(&self, ns: &str, key: &str) -> RepoResult<bool> {
        let row = self
            .db
            .timed(
                "dedup_exists",
                sqlx::query(
                    "SELECT 1 AS one FROM dedup_keys \
                     WHERE organization_id = $1 AND namespace = $2 AND key = $3 \
                       AND (expires_at IS NULL OR expires_at > now())",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(ns)
                .bind(key)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Retention: drop expired keys. Returns rows deleted.
    pub async fn cleanup_expired(&self) -> RepoResult<u64> {
        let res = self
            .db
            .timed(
                "dedup_cleanup",
                sqlx::query(
                    "DELETE FROM dedup_keys \
                     WHERE organization_id = $1 \
                       AND expires_at IS NOT NULL AND expires_at < now()",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

pub struct IdempotencyRepo {
    db: Arc<Database>,
}

impl IdempotencyRepo {
    pub fn new(db: Arc<Database>) -> Self {
        IdempotencyRepo { db }
    }

    /// Reserve (scope, key). `Ok(true)` = newly reserved (proceed);
    /// `Ok(false)` = already consumed (duplicate).
    pub async fn try_consume(&self, scope: &str, key: &str) -> RepoResult<bool> {
        let res = self
            .db
            .timed(
                "idem_consume",
                sqlx::query(
                    r#"INSERT INTO idempotency_keys (organization_id, scope, key, consumed_at)
                       VALUES ($1, $2, $3, now())
                       ON CONFLICT (organization_id, scope, key) DO NOTHING"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(scope)
                .bind(key)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn record_response(
        &self,
        scope: &str,
        key: &str,
        resp: &serde_json::Value,
    ) -> RepoResult<()> {
        self.db
            .timed(
                "idem_response",
                sqlx::query(
                    "UPDATE idempotency_keys SET response = $4 \
                     WHERE organization_id = $1 AND scope = $2 AND key = $3",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(scope)
                .bind(key)
                .bind(resp)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn cleanup_older_than(&self, age: chrono::Duration) -> RepoResult<u64> {
        let cutoff = Utc::now() - age;
        let res = self
            .db
            .timed(
                "idem_cleanup",
                sqlx::query(
                    "DELETE FROM idempotency_keys WHERE organization_id = $1 AND created_at < $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(cutoff)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

// ---------------------------------------------------------------------------
// Transactions (on-chain bookkeeping)
// ---------------------------------------------------------------------------

pub struct TransactionRepo {
    db: Arc<Database>,
}

impl TransactionRepo {
    pub fn new(db: Arc<Database>) -> Self {
        TransactionRepo { db }
    }

    /// Insert-if-absent; a repeat submit of the same signature is a no-op.
    /// Persist one money-moving execution attempt. `chain` is `solana` or
    /// `polymarket`; `signer`/`venue`/`attempts` carry the attribution the
    /// reconciliation engine and operators need (§E). Idempotent: re-recording
    /// the same signature never overwrites existing state.
    /// Current persisted status of one transaction claim (`submitted`,
    /// `confirmed`, `finalized`, `failed`, `not_found`) — the LOCAL side of
    /// the execution reconciliation matrix.
    pub async fn get_status(&self, signature: &str) -> RepoResult<Option<String>> {
        let row: Option<(String,)> = self
            .db
            .timed(
                "tx_get_status",
                sqlx::query_as(
                    "SELECT status FROM transactions \
                     WHERE organization_id = $1 AND signature = $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(signature)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn record_submitted(
        &self,
        chain: &str,
        signature: &str,
        order_id: Option<&str>,
        signer: Option<&str>,
        venue: Option<&str>,
        attempts: i32,
    ) -> RepoResult<bool> {
        // The blockchain signature stays the GLOBAL primary key (one
        // transaction on chain = one row, whoever submitted it); the
        // row is ATTRIBUTED to the deployment organization so tenant
        // accounting stays exact. Cross-replica `attempts` MAX + COALESCE
        // semantics below are unchanged (0006).
        // Cross-replica truth for `attempts`: while the row is still
        // 'submitted', a re-recording replica MAXES the broadcast-attempt
        // count and fills in attribution it has but the row lacks (COALESCE
        // never overwrites existing values). Once the row reached a terminal
        // status the WHERE guard makes the conflict a no-op — durable history
        // is immutable (§Y). `xmax = 0` distinguishes a fresh INSERT from an
        // UPDATE-or-nothing, so the return value stays "first recording".
        let row: Option<(bool,)> = self
            .db
            .timed(
                "tx_submitted",
                sqlx::query_as(
                    r#"INSERT INTO transactions
                           (signature, organization_id, chain, order_id, status,
                            signer, venue, attempts)
                       VALUES ($1, $2, $3, $4, 'submitted', $5, $6, $7)
                       ON CONFLICT (signature) DO UPDATE
                           SET attempts = GREATEST(transactions.attempts, EXCLUDED.attempts),
                               order_id = COALESCE(transactions.order_id, EXCLUDED.order_id),
                               signer   = COALESCE(transactions.signer,   EXCLUDED.signer),
                               venue    = COALESCE(transactions.venue,    EXCLUDED.venue)
                         WHERE transactions.status = 'submitted'
                       RETURNING (xmax = 0)"#,
                )
                .bind(signature)
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(chain)
                .bind(order_id)
                .bind(signer)
                .bind(venue)
                .bind(attempts)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.map(|r| r.0).unwrap_or(false))
    }

    /// The order attributed to one signature (0006 attribution), if known.
    /// Used by the startup gate to map `transaction` claims to symbols.
    pub async fn get_order_id(&self, signature: &str) -> RepoResult<Option<String>> {
        let row: Option<(Option<String>,)> = self
            .db
            .timed(
                "tx_get_order_id",
                sqlx::query_as(
                    "SELECT order_id FROM transactions \
                     WHERE organization_id = $1 AND signature = $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(signature)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.and_then(|r| r.0))
    }

    /// Broadcast-attempt count persisted for one signature (cross-replica max).
    pub async fn get_attempts(&self, signature: &str) -> RepoResult<Option<i32>> {
        let row: Option<(i32,)> = self
            .db
            .timed(
                "tx_get_attempts",
                sqlx::query_as(
                    "SELECT attempts FROM transactions \
                     WHERE organization_id = $1 AND signature = $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(signature)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn set_status(
        &self,
        signature: &str,
        status: &str,
        slot: Option<i64>,
        error: Option<&str>,
    ) -> RepoResult<()> {
        let landed = matches!(status, "confirmed" | "finalized");
        self.db
            .timed(
                "tx_status",
                sqlx::query(
                    r#"UPDATE transactions SET status = $3, landed = $4,
                              slot = COALESCE($5, slot), error = $6,
                              confirmed_at = CASE WHEN $4 AND confirmed_at IS NULL
                                                  THEN now() ELSE confirmed_at END
                        WHERE organization_id = $1 AND signature = $2"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(signature)
                .bind(status)
                .bind(landed)
                .bind(slot)
                .bind(error)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Transactions whose final state was never observed and that were
    /// submitted before `cutoff` (a confirmation could have landed by now).
    pub async fn list_unresolved_before(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> RepoResult<Vec<(String, Option<String>)>> {
        let rows = self
            .db
            .timed(
                "tx_unresolved",
                sqlx::query(
                    r#"SELECT signature, order_id FROM transactions
                        WHERE organization_id = $1
                          AND status IN ('submitted','confirmed')
                          AND submitted_at < $2
                        ORDER BY submitted_at ASC LIMIT $3"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(cutoff)
                .bind(limit.clamp(1, 1000))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.try_get::<String, _>("signature").unwrap_or_default(),
                    r.try_get("order_id").ok(),
                )
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Execution intents (write-ahead journal — crash point C)
// ---------------------------------------------------------------------------

/// One pre-broadcast intent row (§I crash point C: durable evidence that a
/// money-moving transaction was ABOUT to leave the process).
#[derive(Debug, Clone, serde::Serialize)]
pub struct IntentRecord {
    pub intent_id: String,
    pub module: String,
    pub symbol: String,
    pub wallet: String,
    pub side: String,
    /// Human-readable quantity (string keeps token decimals out of the schema).
    pub qty: String,
    /// pending | submitted | abandoned
    pub status: String,
    pub signature: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub struct IntentRepo {
    db: Arc<Database>,
}

impl IntentRepo {
    pub fn new(db: Arc<Database>) -> Self {
        IntentRepo { db }
    }

    /// Journal an intent BEFORE broadcast. Idempotent on `intent_id`
    /// (ON CONFLICT DO NOTHING): a retry of the same intent never rewrites
    /// the original timestamp — age is what makes an orphan ambiguous.
    pub async fn record(&self, rec: &IntentRecord) -> RepoResult<()> {
        self.db
            .timed(
                "intent_record",
                sqlx::query(
                    r#"INSERT INTO execution_intents
                           (organization_id, intent_id, module, symbol, wallet, side, qty)
                       VALUES ($1, $2, $3, $4, $5, $6, $7)
                       ON CONFLICT (organization_id, intent_id) DO NOTHING"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(&rec.intent_id)
                .bind(&rec.module)
                .bind(&rec.symbol)
                .bind(&rec.wallet)
                .bind(&rec.side)
                .bind(&rec.qty)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Fail-checked pre-broadcast journal write (KNOWN-LIMITATIONS #34).
    ///
    /// Unlike the legacy [`Self::record`] `ON CONFLICT DO NOTHING`, this reads
    /// any existing row `FOR UPDATE` and compares its FULL economic payload
    /// with the incoming attempt:
    ///
    /// * no row → insert and return `IntentAdmission::Insert`;
    /// * identical payload → preserve the original row, return
    ///   `IntentAdmission::AcceptIdempotentReplay`;
    /// * same ID with different module/symbol/wallet/side/qty → refuse with
    ///   `TimedDbError::Conflict("intent payload")` BEFORE the caller can poll
    ///   the money-moving future. Only field names are logged, never values.
    ///
    /// The row lock serializes a concurrent insert of the same intent ID, so
    /// two replicas cannot both pass the read and then race on the insert.
    pub async fn record_checked(
        &self,
        rec: &IntentRecord,
    ) -> RepoResult<super::intent_replay::IntentAdmission> {
        use super::intent_replay::{
            admit_intent, IntentAdmission, IntentPayload, SQL_INSERT_INTENT,
            SQL_SELECT_INTENT_FOR_UPDATE,
        };

        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let mut transaction = self.db.pool().begin().await.map_err(TimedDbError::Error)?;
        let existing = self
            .db
            .timed(
                "intent_replay_select",
                sqlx::query(SQL_SELECT_INTENT_FOR_UPDATE)
                    .bind(org)
                    .bind(&rec.intent_id)
                    .fetch_optional(&mut *transaction),
            )
            .await?;
        let existing_payload = match existing {
            Some(row) => Some(IntentPayload::new(
                row.try_get::<String, _>("module")
                    .map_err(TimedDbError::Error)?,
                row.try_get::<String, _>("symbol")
                    .map_err(TimedDbError::Error)?,
                row.try_get::<String, _>("wallet")
                    .map_err(TimedDbError::Error)?,
                row.try_get::<String, _>("side")
                    .map_err(TimedDbError::Error)?,
                row.try_get::<String, _>("qty")
                    .map_err(TimedDbError::Error)?,
            )),
            None => None,
        };
        let incoming =
            IntentPayload::new(&rec.module, &rec.symbol, &rec.wallet, &rec.side, &rec.qty);
        let admission = admit_intent(existing_payload.as_ref(), &incoming).map_err(|conflict| {
            tracing::error!(
                intent_id = %rec.intent_id,
                differing_fields = ?conflict.differing_fields,
                "intent ID reused with a different economic payload; refusing before broadcast"
            );
            TimedDbError::Conflict("intent payload")
        })?;
        if admission == IntentAdmission::Insert {
            self.db
                .timed(
                    "intent_record_checked",
                    sqlx::query(SQL_INSERT_INTENT)
                        .bind(org)
                        .bind(&rec.intent_id)
                        .bind(&rec.module)
                        .bind(&rec.symbol)
                        .bind(&rec.wallet)
                        .bind(&rec.side)
                        .bind(&rec.qty)
                        .execute(&mut *transaction),
                )
                .await?;
        }
        transaction.commit().await.map_err(TimedDbError::Error)?;
        Ok(admission)
    }

    /// The broadcast produced `signature`: the intent is no longer ambiguous.
    /// Only pending intents transition (terminal rows are immutable).
    pub async fn link(&self, intent_id: &str, signature: &str) -> RepoResult<()> {
        self.db
            .timed(
                "intent_link",
                sqlx::query(
                    r#"UPDATE execution_intents
                          SET status = 'submitted', signature = $3, updated_at = now()
                        WHERE organization_id = $1 AND intent_id = $2
                          AND status = 'pending'"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(intent_id)
                .bind(signature)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// The attempt provably never broadcast (terminal error, no signature).
    pub async fn abandon(&self, intent_id: &str) -> RepoResult<()> {
        self.db
            .timed(
                "intent_abandon",
                sqlx::query(
                    r#"UPDATE execution_intents
                          SET status = 'abandoned', updated_at = now()
                        WHERE organization_id = $1 AND intent_id = $2
                          AND status = 'pending'"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(intent_id)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn get(&self, intent_id: &str) -> RepoResult<Option<IntentRecord>> {
        let row = self
            .db
            .timed(
                "intent_get",
                sqlx::query(
                    "SELECT * FROM execution_intents \
                     WHERE organization_id = $1 AND intent_id = $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(intent_id)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.as_ref().map(Self::map))
    }

    /// Pending intents older than `cutoff`: orphans whose outcome is unknown
    /// (crash between record and link/abandon). Ordered oldest first.
    pub async fn list_orphaned(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> RepoResult<Vec<IntentRecord>> {
        let rows = self
            .db
            .timed(
                "intent_orphans",
                sqlx::query(
                    r#"SELECT * FROM execution_intents
                        WHERE organization_id = $1
                          AND status = 'pending' AND created_at < $2
                        ORDER BY created_at ASC LIMIT $3"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(cutoff)
                .bind(limit.clamp(1, 1000))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    fn map(row: &PgRow) -> IntentRecord {
        IntentRecord {
            intent_id: row.try_get("intent_id").unwrap_or_default(),
            module: row.try_get("module").unwrap_or_default(),
            symbol: row.try_get("symbol").unwrap_or_default(),
            wallet: row.try_get("wallet").unwrap_or_default(),
            side: row.try_get("side").unwrap_or_default(),
            qty: row.try_get("qty").unwrap_or_default(),
            status: row.try_get("status").unwrap_or_default(),
            signature: row.try_get("signature").ok().flatten(),
            created_at: ts(row, "created_at").unwrap_or_else(Utc::now),
        }
    }
}

// ---------------------------------------------------------------------------
// Audit trail (append-only, hash-chained)
// ---------------------------------------------------------------------------

/// One audit row as stored (and as returned by the read APIs).
#[derive(Debug, Clone, serde::Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: DateTime<Utc>,
    pub actor: String,
    pub action: String,
    pub target: Option<String>,
    pub outcome: String,
    pub detail: serde_json::Value,
    pub prev_hash: String,
    pub hash: String,
}

pub struct AuditRepo {
    db: Arc<Database>,
}

impl AuditRepo {
    pub fn new(db: Arc<Database>) -> Self {
        AuditRepo { db }
    }

    /// Genesis value for the first chain link.
    pub const GENESIS: &'static str = "genesis";

    /// Compute the chain hash over the canonical row content.
    pub fn chain_hash(
        prev: &str,
        ts: &DateTime<Utc>,
        actor: &str,
        action: &str,
        target: Option<&str>,
        outcome: &str,
        detail: &serde_json::Value,
    ) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(prev.as_bytes());
        h.update(b"|");
        h.update(ts.to_rfc3339().as_bytes());
        h.update(b"|");
        h.update(actor.as_bytes());
        h.update(b"|");
        h.update(action.as_bytes());
        h.update(b"|");
        h.update(target.unwrap_or("").as_bytes());
        h.update(b"|");
        h.update(outcome.as_bytes());
        h.update(b"|");
        // serde_json's default serialization is deterministic for a given
        // Value (map keys sorted by the serde_json feature "preserve_order"
        // OFF — the default — so BTreeMap ordering applies).
        h.update(detail.to_string().as_bytes());
        hex::encode(h.finalize())
    }

    /// Append with the hash chain computed inside a transaction serialized
    /// by a Postgres transaction-scoped advisory lock — a row lock on the
    /// head entry is NOT sufficient under READ COMMITTED (see the comment
    /// inside `append` and the `audit_chain_survives_concurrent_appends`
    /// regression test).
    pub async fn append(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        outcome: &str,
        detail: &serde_json::Value,
    ) -> RepoResult<AuditEntry> {
        let ts = Utc::now();
        let mut tx = self.db.pool().begin().await.map_err(TimedDbError::Error)?;
        // Serialize chain appends across ALL connections, processes and
        // replicas with a transaction-scoped advisory lock (held until
        // commit). A `FOR UPDATE` on the current head row is NOT sufficient:
        // under READ COMMITTED a blocked writer's snapshot never sees the
        // row the winner inserted after the scan started (EvalPlanQual only
        // rechecks the locked row itself), so the loser would append from a
        // stale head and fork the chain. Regression-tested by
        // `audit_chain_survives_concurrent_appends` in db_integration.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('audit_events_chain'))")
            .execute(&mut *tx)
            .await
            .map_err(TimedDbError::Error)?;
        let head: Option<String> =
            sqlx::query("SELECT hash FROM audit_events ORDER BY id DESC LIMIT 1")
                .fetch_optional(&mut *tx)
                .await
                .map_err(TimedDbError::Error)?
                .and_then(|r| r.try_get("hash").ok());
        let prev_hash = head.unwrap_or_else(|| Self::GENESIS.to_string());
        // Canonicalize the timestamp to MICROSECONDS before hashing: the
        // timestamptz column truncates to µs, so hashing a ns-precision
        // `Utc::now()` would make the stored row unverifiable on clocks with
        // ns granularity (verify recomputes from the truncated value).
        let ts = chrono::DateTime::from_timestamp_micros(ts.timestamp_micros()).unwrap_or(ts);
        let hash = Self::chain_hash(&prev_hash, &ts, actor, action, target, outcome, detail);
        let row = sqlx::query(
            r#"INSERT INTO audit_events (ts, actor, action, target, outcome, detail, prev_hash, hash)
               VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
               RETURNING id"#,
        )
        .bind(ts)
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(outcome)
        .bind(detail)
        .bind(&prev_hash)
        .bind(&hash)
        .fetch_one(&mut *tx)
        .await
        .map_err(TimedDbError::Error)?;
        let id: i64 = row.try_get("id").map_err(TimedDbError::Error)?;
        tx.commit().await.map_err(TimedDbError::Error)?;
        Ok(AuditEntry {
            id,
            ts,
            actor: actor.to_string(),
            action: action.to_string(),
            target: target.map(str::to_string),
            outcome: outcome.to_string(),
            detail: detail.clone(),
            prev_hash,
            hash,
        })
    }

    /// Total rows in the durable log.
    pub async fn count(&self) -> RepoResult<i64> {
        let row = self
            .db
            .timed(
                "audit_count",
                sqlx::query("SELECT COUNT(*) AS n FROM audit_events").fetch_one(self.db.pool()),
            )
            .await?;
        Ok(row.try_get::<i64, _>("n").unwrap_or(0))
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<AuditEntry>> {
        let rows = self
            .db
            .timed(
                "audit_list",
                sqlx::query("SELECT * FROM audit_events ORDER BY id DESC LIMIT $1")
                    .bind(limit.clamp(1, 1000))
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows.iter().map(Self::map).collect())
    }

    /// Walk the whole chain from genesis, recomputing every hash.
    /// Returns `Ok(None)` when intact, or `Ok(Some(broken_at_id))` when a
    /// link does not match (tamper evidence).
    pub async fn verify_chain(&self) -> RepoResult<Option<i64>> {
        let rows = self
            .db
            .timed(
                "audit_verify",
                sqlx::query("SELECT * FROM audit_events ORDER BY id ASC LIMIT 100000")
                    .fetch_all(self.db.pool()),
            )
            .await?;
        let mut prev = Self::GENESIS.to_string();
        for row in &rows {
            let entry = Self::map(row);
            if entry.prev_hash != prev {
                return Ok(Some(entry.id));
            }
            let recomputed = Self::chain_hash(
                &entry.prev_hash,
                &entry.ts,
                &entry.actor,
                &entry.action,
                entry.target.as_deref(),
                &entry.outcome,
                &entry.detail,
            );
            if recomputed != entry.hash {
                return Ok(Some(entry.id));
            }
            prev = entry.hash.clone();
        }
        Ok(None)
    }

    fn map(row: &PgRow) -> AuditEntry {
        AuditEntry {
            id: row.try_get("id").unwrap_or(0),
            ts: ts(row, "ts").unwrap_or_else(Utc::now),
            actor: row.try_get("actor").unwrap_or_default(),
            action: row.try_get("action").unwrap_or_default(),
            target: row.try_get("target").ok().flatten(),
            outcome: row.try_get("outcome").unwrap_or_default(),
            detail: row.try_get("detail").unwrap_or(serde_json::json!({})),
            prev_hash: row.try_get("prev_hash").unwrap_or_default(),
            hash: row.try_get("hash").unwrap_or_default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Risk events, system events, config versions
// ---------------------------------------------------------------------------

pub struct RiskEventRepo {
    db: Arc<Database>,
}

impl RiskEventRepo {
    pub fn new(db: Arc<Database>) -> Self {
        RiskEventRepo { db }
    }

    pub async fn append(
        &self,
        module: &str,
        kind: &str,
        symbol: Option<&str>,
        reason: &str,
        snapshot: &serde_json::Value,
    ) -> RepoResult<()> {
        self.db
            .timed(
                "risk_event_append",
                sqlx::query(
                    r#"INSERT INTO risk_events (module, kind, symbol, reason, snapshot)
                       VALUES ($1,$2,$3,$4,$5)"#,
                )
                .bind(module)
                .bind(kind)
                .bind(symbol)
                .bind(reason)
                .bind(snapshot)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<serde_json::Value>> {
        let rows = self
            .db
            .timed(
                "risk_events_list",
                sqlx::query("SELECT * FROM risk_events ORDER BY id DESC LIMIT $1")
                    .bind(limit.clamp(1, 1000))
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.try_get::<i64, _>("id").unwrap_or(0),
                    "ts": ts(r, "ts").map(|t| t.to_rfc3339()).unwrap_or_default(),
                    "module": r.try_get::<String, _>("module").unwrap_or_default(),
                    "kind": r.try_get::<String, _>("kind").unwrap_or_default(),
                    "symbol": r.try_get::<Option<String>, _>("symbol").ok().flatten(),
                    "reason": r.try_get::<String, _>("reason").unwrap_or_default(),
                    "snapshot": r.try_get::<serde_json::Value, _>("snapshot").unwrap_or(serde_json::json!({})),
                })
            })
            .collect())
    }
}

pub struct SystemEventRepo {
    db: Arc<Database>,
}

impl SystemEventRepo {
    pub fn new(db: Arc<Database>) -> Self {
        SystemEventRepo { db }
    }

    /// Append one structured incident row. `severity` must satisfy the
    /// table CHECK (debug/info/warn/error/fatal).
    pub async fn append(
        &self,
        kind: &str,
        module: Option<&str>,
        severity: &str,
        message: &str,
        payload: &serde_json::Value,
    ) -> RepoResult<()> {
        self.db
            .timed(
                "system_event_append",
                sqlx::query(
                    r#"INSERT INTO system_events (kind, module, severity, message, payload)
                       VALUES ($1,$2,$3,$4,$5)"#,
                )
                .bind(kind)
                .bind(module)
                .bind(severity)
                .bind(message.chars().take(2000).collect::<String>())
                .bind(payload)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<serde_json::Value>> {
        let rows = self
            .db
            .timed(
                "system_events_list",
                sqlx::query("SELECT * FROM system_events ORDER BY id DESC LIMIT $1")
                    .bind(limit.clamp(1, 500))
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.try_get::<i64, _>("id").unwrap_or(0),
                    "ts": ts(r, "ts").map(|t| t.to_rfc3339()).unwrap_or_default(),
                    "kind": r.try_get::<String, _>("kind").unwrap_or_default(),
                    "module": r.try_get::<Option<String>, _>("module").ok().flatten(),
                    "severity": r.try_get::<String, _>("severity").unwrap_or_default(),
                    "message": r.try_get::<String, _>("message").unwrap_or_default(),
                    "payload": r.try_get::<serde_json::Value, _>("payload").unwrap_or(serde_json::json!({})),
                })
            })
            .collect())
    }

    /// Retention: delete events older than `age`.
    pub async fn delete_older_than(&self, age: chrono::Duration) -> RepoResult<u64> {
        let cutoff = Utc::now() - age;
        let res = self
            .db
            .timed(
                "system_events_cleanup",
                sqlx::query("DELETE FROM system_events WHERE ts < $1")
                    .bind(cutoff)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }
}

pub struct ConfigVersionRepo {
    db: Arc<Database>,
}

impl ConfigVersionRepo {
    pub fn new(db: Arc<Database>) -> Self {
        ConfigVersionRepo { db }
    }

    /// Record a config snapshot if this exact sha256 is not already the
    /// head. `Ok(true)` = newly recorded.
    pub async fn record(
        &self,
        sha256: &str,
        snapshot: &serde_json::Value,
        source: &str,
        note: Option<&str>,
    ) -> RepoResult<bool> {
        let head: Option<String> = self
            .db
            .timed(
                "config_head",
                sqlx::query("SELECT sha256 FROM config_versions ORDER BY version DESC LIMIT 1")
                    .fetch_optional(self.db.pool()),
            )
            .await?
            .and_then(|r| r.try_get("sha256").ok());
        if head.as_deref() == Some(sha256) {
            return Ok(false);
        }
        let res = self
            .db
            .timed(
                "config_record",
                sqlx::query(
                    r#"INSERT INTO config_versions (source, sha256, snapshot, note)
                       VALUES ($1,$2,$3,$4)"#,
                )
                .bind(source)
                .bind(sha256)
                .bind(snapshot)
                .bind(note)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn list_recent(&self, limit: i64) -> RepoResult<Vec<serde_json::Value>> {
        let rows = self
            .db
            .timed(
                "config_list",
                sqlx::query("SELECT * FROM config_versions ORDER BY version DESC LIMIT $1")
                    .bind(limit.clamp(1, 100))
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "version": r.try_get::<i64, _>("version").unwrap_or(0),
                    "sha256": r.try_get::<String, _>("sha256").unwrap_or_default(),
                    "source": r.try_get::<String, _>("source").unwrap_or_default(),
                    "note": r.try_get::<Option<String>, _>("note").ok().flatten(),
                    "applied_at": ts(r, "applied_at").map(|t| t.to_rfc3339()).unwrap_or_default(),
                })
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// API key administration (hashes only — plaintext never reaches the DB)
// ---------------------------------------------------------------------------

/// One stored API principal.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ApiKeyRow {
    pub id: String,
    pub key_hash: String,
    pub label: String,
    pub role: String,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

pub struct ApiKeyRepo {
    db: Arc<Database>,
}

impl ApiKeyRepo {
    pub fn new(db: Arc<Database>) -> Self {
        ApiKeyRepo { db }
    }

    /// Insert a new key hash. `Ok(false)` when the hash already exists.
    pub async fn insert(&self, key_hash: &str, label: &str, role: &str) -> RepoResult<bool> {
        let id = uuid::Uuid::new_v4();
        let res = self
            .db
            .timed(
                "apikey_insert",
                sqlx::query(
                    r#"INSERT INTO api_keys (id, key_hash, label, role)
                       VALUES ($1,$2,$3,$4)
                       ON CONFLICT (key_hash) DO NOTHING"#,
                )
                .bind(id)
                .bind(key_hash)
                .bind(label)
                .bind(role)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn set_enabled(&self, key_hash: &str, enabled: bool) -> RepoResult<()> {
        self.db
            .timed(
                "apikey_enable",
                sqlx::query("UPDATE api_keys SET enabled = $2 WHERE key_hash = $1")
                    .bind(key_hash)
                    .bind(enabled)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn touch_last_used(&self, key_hash: &str) -> RepoResult<()> {
        // Best-effort, throttled by the caller (once per minute per key is
        // plenty); failures are irrelevant to authorization.
        self.db
            .timed(
                "apikey_touch",
                sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE key_hash = $1")
                    .bind(key_hash)
                    .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn list(&self) -> RepoResult<Vec<ApiKeyRow>> {
        let rows = self
            .db
            .timed(
                "apikey_list",
                sqlx::query("SELECT * FROM api_keys ORDER BY created_at ASC")
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| ApiKeyRow {
                id: r
                    .try_get::<uuid::Uuid, _>("id")
                    .map(|u| u.to_string())
                    .unwrap_or_default(),
                key_hash: r.try_get("key_hash").unwrap_or_default(),
                label: r.try_get("label").unwrap_or_default(),
                role: r.try_get("role").unwrap_or_default(),
                enabled: r.try_get("enabled").unwrap_or(true),
                created_at: ts(r, "created_at").unwrap_or_else(Utc::now),
                last_used_at: ts(r, "last_used_at"),
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Wallet registry
// ---------------------------------------------------------------------------

pub struct WalletRepo {
    db: Arc<Database>,
}

impl WalletRepo {
    pub fn new(db: Arc<Database>) -> Self {
        WalletRepo { db }
    }

    /// Register (or re-label) a managed address. Addresses are public keys —
    /// no secret material ever reaches this table.
    pub async fn upsert(
        &self,
        label: &str,
        chain: &str,
        address: &str,
        kind: &str,
    ) -> RepoResult<()> {
        let id = uuid::Uuid::new_v4();
        self.db
            .timed(
                "wallet_upsert",
                sqlx::query(
                    r#"INSERT INTO wallets (id, label, chain, address, kind)
                       VALUES ($1,$2,$3,$4,$5)
                       ON CONFLICT (address) DO UPDATE SET
                         label = EXCLUDED.label, kind = EXCLUDED.kind"#,
                )
                .bind(id)
                .bind(label)
                .bind(chain)
                .bind(address)
                .bind(kind)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn list(&self) -> RepoResult<Vec<serde_json::Value>> {
        let rows = self
            .db
            .timed(
                "wallet_list",
                sqlx::query("SELECT * FROM wallets ORDER BY created_at ASC")
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "label": r.try_get::<String, _>("label").unwrap_or_default(),
                    "chain": r.try_get::<String, _>("chain").unwrap_or_default(),
                    "address": r.try_get::<String, _>("address").unwrap_or_default(),
                    "kind": r.try_get::<String, _>("kind").unwrap_or_default(),
                    "created_at": ts(r, "created_at").map(|t| t.to_rfc3339()).unwrap_or_default(),
                })
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Reconciliation queue + worker checkpoints
// ---------------------------------------------------------------------------

/// One due reconciliation item claimed by a worker.
#[derive(Debug, Clone)]
pub struct ReconItem {
    pub kind: String,
    pub subject: String,
    pub attempts: i32,
    pub max_attempts: i32,
}

pub struct ReconRepo {
    db: Arc<Database>,
}

impl ReconRepo {
    pub fn new(db: Arc<Database>) -> Self {
        ReconRepo { db }
    }

    /// Enqueue (or refresh the due time of) a subject needing verification.
    /// Unresolved (pending / in_progress / failed) claim counts per kind —
    /// used by the startup reconciliation gate, `/api/status`, the metrics
    /// sampler and Telegram. Low cardinality: kinds are a fixed set.
    /// `active_only = true` counts pending/in_progress claims (the startup
    /// gate + module-blocking input); `false` also includes claims parked in
    /// `failed` for operators (status surfaces).
    /// The individual unresolved claims as `(kind, subject)` pairs, ordered
    /// for deterministic output. `active_only` = pending/in_progress (what
    /// the startup gate acts on); otherwise every non-resolved row (incl.
    /// parked `failed`). The per-symbol gate uses this to attribute claims
    /// to symbols instead of disabling whole modules (§H).
    pub async fn list_unresolved_items(
        &self,
        active_only: bool,
        limit: i64,
    ) -> RepoResult<Vec<(String, String)>> {
        let sql = if active_only {
            r#"SELECT kind, subject FROM reconciliation_state
                WHERE organization_id = $1
                  AND status IN ('pending', 'in_progress')
                ORDER BY kind, subject LIMIT $2"#
        } else {
            r#"SELECT kind, subject FROM reconciliation_state
                WHERE organization_id = $1
                  AND status <> 'resolved'
                ORDER BY kind, subject LIMIT $2"#
        };
        let rows = self
            .db
            .timed(
                "recon_unresolved_items",
                sqlx::query(sql)
                    .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                    .bind(limit.clamp(1, 5000))
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.try_get::<String, _>("kind").unwrap_or_default(),
                    r.try_get::<String, _>("subject").unwrap_or_default(),
                )
            })
            .collect())
    }

    pub async fn unresolved_counts(&self, active_only: bool) -> RepoResult<Vec<(String, i64)>> {
        let sql = if active_only {
            r#"SELECT kind, COUNT(*)::bigint
                 FROM reconciliation_state
                WHERE organization_id = $1
                  AND status IN ('pending', 'in_progress')
                GROUP BY kind"#
        } else {
            r#"SELECT kind, COUNT(*)::bigint
                 FROM reconciliation_state
                WHERE organization_id = $1
                  AND status <> 'resolved'
                GROUP BY kind"#
        };
        let rows: Vec<(String, i64)> = self
            .db
            .timed(
                "recon_unresolved_counts",
                sqlx::query_as(sql)
                    .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                    .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows)
    }

    /// Re-arm a RESOLVED claim for periodic re-verification (live position
    /// truth is re-checked on a schedule). Parked (`failed`) claims are left
    /// alone — they belong to the operator queue — and active claims keep
    /// their backoff.
    pub async fn reopen_resolved(&self, kind: &str, subject: &str) -> RepoResult<bool> {
        let res = self
            .db
            .timed(
                "recon_reopen",
                sqlx::query(
                    r#"UPDATE reconciliation_state
                          SET status = 'pending', attempts = 0, last_error = NULL,
                              next_attempt_at = now(), updated_at = now()
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3
                          AND status = 'resolved'"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// True while a claim is actively unresolved (pending/in_progress).
    /// Position reconciliation uses this to detect in-flight executions
    /// before judging a balance divergence.
    pub async fn is_active(&self, kind: &str, subject: &str) -> RepoResult<bool> {
        let row: Option<(i64,)> = self
            .db
            .timed(
                "recon_is_active",
                sqlx::query_as(
                    r#"SELECT 1::bigint FROM reconciliation_state
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3
                          AND status IN ('pending', 'in_progress')"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    pub async fn enqueue(&self, kind: &str, subject: &str) -> RepoResult<()> {
        self.db
            .timed(
                "recon_enqueue",
                sqlx::query(
                    r#"INSERT INTO reconciliation_state (organization_id, subject, kind)
                       VALUES ($1, $2, $3)
                       ON CONFLICT (organization_id, kind, subject) DO UPDATE SET
                         status = CASE WHEN reconciliation_state.status = 'resolved'
                                       THEN 'resolved' ELSE 'pending' END,
                         next_attempt_at = LEAST(reconciliation_state.next_attempt_at, now())"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(subject)
                .bind(kind)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Atomically claim up to `limit` due items (SKIP LOCKED keeps multiple
    /// workers safe).
    pub async fn claim_due(&self, limit: i64) -> RepoResult<Vec<ReconItem>> {
        let rows = self
            .db
            .timed(
                "recon_claim",
                sqlx::query(
                    r#"UPDATE reconciliation_state SET
                          status = 'in_progress', attempts = attempts + 1, updated_at = now(),
                          next_attempt_at = now() + interval '60 seconds'
                       WHERE (organization_id, kind, subject) IN (
                           SELECT organization_id, kind, subject FROM reconciliation_state
                            WHERE organization_id = $1
                              AND status IN ('pending','in_progress')
                              AND next_attempt_at <= now()
                              AND attempts < max_attempts
                            ORDER BY next_attempt_at ASC
                            LIMIT $2
                            FOR UPDATE SKIP LOCKED)
                       RETURNING kind, subject, attempts, max_attempts"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(limit.clamp(1, 200))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| ReconItem {
                kind: r.try_get("kind").unwrap_or_default(),
                subject: r.try_get("subject").unwrap_or_default(),
                attempts: r.try_get("attempts").unwrap_or(0),
                max_attempts: r.try_get("max_attempts").unwrap_or(10),
            })
            .collect())
    }

    pub async fn resolve(&self, kind: &str, subject: &str) -> RepoResult<()> {
        self.db
            .timed(
                "recon_resolve",
                sqlx::query(
                    r#"UPDATE reconciliation_state
                          SET status = 'resolved', last_error = NULL, updated_at = now()
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Failure with exponential backoff (30s * 2^attempts, capped at 1h).
    /// Exhausted items land in `failed` for operator attention.
    pub async fn fail(&self, kind: &str, subject: &str, err: &str) -> RepoResult<()> {
        self.db
            .timed(
                "recon_fail",
                sqlx::query(
                    r#"UPDATE reconciliation_state SET
                          last_error = $4,
                          status = CASE WHEN attempts >= max_attempts THEN 'failed'
                                        ELSE 'pending' END,
                          next_attempt_at = now() + make_interval(
                              secs => LEAST(30 * POWER(2, attempts), 3600)::bigint),
                          updated_at = now()
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .bind(err.chars().take(500).collect::<String>())
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Make an exhausted claim VISIBLE to the operator.
    ///
    /// `claim_due` refuses to hand out a claim whose `attempts` reached
    /// `max_attempts`, which is correct — but if nothing moves such a row out of
    /// `in_progress` it is invisible to the operator queue forever: it is not
    /// due (never claimed again) and it is not `failed` (never listed). That
    /// happens when a worker dies between claiming and recording, or when the
    /// recording write fails and `fail()` is never reached. This sweep parks
    /// those rows in `failed` with a reason that says exactly that.
    ///
    /// Returns how many rows were parked.
    pub async fn park_exhausted_in_progress(&self) -> RepoResult<u64> {
        let res = self
            .db
            .timed(
                "recon_park_exhausted",
                sqlx::query(
                    r#"UPDATE reconciliation_state SET
                          status = 'failed',
                          last_error = COALESCE(last_error,
                              'claim exhausted its attempts without a recorded outcome'),
                          updated_at = now()
                        WHERE organization_id = $1
                          AND status = 'in_progress'
                          AND attempts >= max_attempts"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(res.rows_affected())
    }

    /// Park a subject permanently (operator queue) without burning the
    /// remaining attempts one by one.
    pub async fn give_up(&self, kind: &str, subject: &str, reason: &str) -> RepoResult<()> {
        self.db
            .timed(
                "recon_give_up",
                sqlx::query(
                    r#"UPDATE reconciliation_state SET
                          status = 'failed', last_error = $4,
                          attempts = max_attempts, updated_at = now()
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .bind(reason.chars().take(500).collect::<String>())
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Return an unprocessed claim to `pending` without consuming an
    /// attempt (used when the worker stops mid-batch).
    pub async fn release(&self, kind: &str, subject: &str) -> RepoResult<()> {
        self.db
            .timed(
                "recon_release",
                sqlx::query(
                    r#"UPDATE reconciliation_state SET
                          status = 'pending',
                          attempts = GREATEST(attempts - 1, 0),
                          next_attempt_at = now(), updated_at = now()
                        WHERE organization_id = $1 AND kind = $2 AND subject = $3
                          AND status = 'in_progress'"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(kind)
                .bind(subject)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Items permanently stuck in `failed` (operator queue).
    pub async fn list_failed(&self, limit: i64) -> RepoResult<Vec<serde_json::Value>> {
        let rows = self
            .db
            .timed(
                "recon_failed",
                sqlx::query(
                    "SELECT * FROM reconciliation_state \
                     WHERE organization_id = $1 AND status = 'failed' \
                     ORDER BY updated_at DESC LIMIT $2",
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(limit.clamp(1, 500))
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "kind": r.try_get::<String, _>("kind").unwrap_or_default(),
                    "subject": r.try_get::<String, _>("subject").unwrap_or_default(),
                    "attempts": r.try_get::<i32, _>("attempts").unwrap_or(0),
                    "last_error": r.try_get::<Option<String>, _>("last_error").ok().flatten(),
                    "updated_at": ts(r, "updated_at").map(|t| t.to_rfc3339()).unwrap_or_default(),
                })
            })
            .collect())
    }
}

pub struct CheckpointRepo {
    db: Arc<Database>,
}

impl CheckpointRepo {
    pub fn new(db: Arc<Database>) -> Self {
        CheckpointRepo { db }
    }

    pub async fn save(&self, worker: &str, position: &serde_json::Value) -> RepoResult<()> {
        self.db
            .timed(
                "checkpoint_save",
                sqlx::query(
                    r#"INSERT INTO recovery_checkpoints (worker, position, updated_at)
                       VALUES ($1,$2,now())
                       ON CONFLICT (worker) DO UPDATE SET
                         position = EXCLUDED.position, updated_at = now()"#,
                )
                .bind(worker)
                .bind(position)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    pub async fn load(&self, worker: &str) -> RepoResult<Option<serde_json::Value>> {
        let row = self
            .db
            .timed(
                "checkpoint_load",
                sqlx::query("SELECT position FROM recovery_checkpoints WHERE worker = $1")
                    .bind(worker)
                    .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.and_then(|r| r.try_get("position").ok()))
    }
}

// ---------------------------------------------------------------------------
// Balance snapshots
// ---------------------------------------------------------------------------

pub struct BalanceRepo {
    db: Arc<Database>,
}

impl BalanceRepo {
    pub fn new(db: Arc<Database>) -> Self {
        BalanceRepo { db }
    }

    pub async fn append(
        &self,
        chain: &str,
        address: &str,
        asset: &str,
        amount: f64,
        usd_value: Option<f64>,
        source: &str,
    ) -> RepoResult<()> {
        self.db
            .timed(
                "balance_append",
                sqlx::query(
                    r#"INSERT INTO balance_snapshots
                           (organization_id, chain, address, asset, amount, usd_value, source)
                       VALUES ($1,$2,$3,$4,$5,$6,$7)"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .bind(chain)
                .bind(address)
                .bind(asset)
                .bind(amount)
                .bind(usd_value)
                .bind(source)
                .execute(self.db.pool()),
            )
            .await?;
        Ok(())
    }

    /// Latest snapshot per (address, asset) — reconciler expectation input.
    pub async fn latest_per_asset(&self) -> RepoResult<Vec<(String, String, f64)>> {
        let rows = self
            .db
            .timed(
                "balance_latest",
                sqlx::query(
                    r#"SELECT DISTINCT ON (address, asset) address, asset, amount
                         FROM balance_snapshots
                        WHERE organization_id = $1
                        ORDER BY address, asset, ts DESC"#,
                )
                .bind(crate::db::deployment_org::deployment_org_uuid(&self.db).await?)
                .fetch_all(self.db.pool()),
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.try_get::<String, _>("address").unwrap_or_default(),
                    r.try_get::<String, _>("asset").unwrap_or_default(),
                    r.try_get::<f64, _>("amount").unwrap_or(0.0),
                )
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Durable pre-broadcast broadcast reservations (0079)
// ---------------------------------------------------------------------------

/// One page of lapsed broadcast reservations (gap #78).
#[derive(Debug, Clone, PartialEq)]
pub struct LapsedReservationPage {
    /// `(trade_key, owner_id, claim_epoch)`, newest lapse first.
    pub items: Vec<(String, String, i64)>,
    /// True when a further page exists past this one.
    pub has_more: bool,
    /// Lapsed reservations in this cursor window, INCLUDING this page.
    pub total_remaining: i64,
    /// Continuation `(lease_until, trade_key)` of the last row in this page.
    pub next_cursor: Option<(chrono::DateTime<chrono::Utc>, String)>,
}

/// Result of one reservation attempt. `fresh == false` means another owner
/// (possibly a stale, still-live one) holds the trade key: the caller MUST
/// refuse to broadcast. `owner` + `epoch` are the fencing identity every
/// later completion must present.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BroadcastReservation {
    pub trade_key: String,
    pub owner: String,
    pub epoch: i64,
    pub fresh: bool,
}

/// One page of ambiguous broadcast reservations (operator sweep input).
#[derive(Debug, Clone)]
pub struct AmbiguousReservationPage {
    pub items: Vec<BroadcastReservationRow>,
    /// Another page exists; `next_cursor` continues the walk.
    pub has_more: bool,
    /// Rows matching the filter, across the whole deployment.
    pub total_remaining: i64,
    /// Keyset cursor `(lease_until, trade_key)` of the last row of this page.
    pub next_cursor: Option<(chrono::DateTime<chrono::Utc>, String)>,
}

/// One reservation row as an operator sees it (`BroadcastReservationRepo::
/// ambiguous`). Carries the fencing identity (`owner` + `epoch`) that a
/// resolution must name, so a decision can never land on a claim that changed
/// hands after it was read.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BroadcastReservationRow {
    pub trade_key: String,
    pub intent_id: String,
    pub module: String,
    pub symbol: String,
    pub side: String,
    pub owner_id: String,
    pub claim_epoch: i64,
    pub status: String,
    pub signature: Option<String>,
    pub lease_until: chrono::DateTime<chrono::Utc>,
    pub takeover_count: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// True when the lease is over (the attempt is ambiguous, not in flight).
    pub lease_lapsed: bool,
    /// Seconds since the lease expired (0 while still held).
    pub lapsed_secs: i64,
}

impl BroadcastReservationRow {
    /// Stable label for logs/audit: never carries a secret.
    pub fn describe(&self) -> String {
        format!(
            "{} status={} owner={} epoch={} lapsed={}s",
            self.trade_key, self.status, self.owner_id, self.claim_epoch, self.lapsed_secs
        )
    }
}

/// The operator's explicit decision on one ambiguous pre-broadcast claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BroadcastAmbiguity {
    /// The attempt provably never broadcast: release the trade key so a retry
    /// may send (the safe direction — an unsent trade is simply retried).
    Abandon,
    /// The transaction is established on chain with this signature: record it
    /// as the claim's outcome instead of rebuilding it from book state.
    LinkUnder(String),
}

impl BroadcastReservation {
    /// Stable label for logs/audit: never carries a secret.
    pub fn describe(&self) -> String {
        format!(
            "{} owner={} epoch={} fresh={}",
            self.trade_key, self.owner, self.epoch, self.fresh
        )
    }
}

/// Durable, leased ownership of one LOGICAL trade across replicas and
/// restarts. Unlike the write-ahead intent journal (which only records that
/// an attempt exists), losing this claim means "do not broadcast".
pub struct BroadcastReservationRepo {
    db: Arc<Database>,
}

impl BroadcastReservationRepo {
    pub fn new(db: Arc<Database>) -> Self {
        BroadcastReservationRepo { db }
    }

    /// Try to claim `trade_key` for `owner`. Atomic: a single INSERT with
    /// `ON CONFLICT DO NOTHING`, plus a guarded takeover UPDATE that only
    /// succeeds when the existing row is live but its lease has lapsed. A
    /// returned `fresh == false` is the caller's stop signal.
    ///
    /// `lease_secs` must be greater than zero; the lease bounds how long an
    /// owner may hold the claim without heartbeating, and every takeover
    /// bumps `claim_epoch` so the previous owner is fenced out.
    pub async fn reserve(
        &self,
        trade_key: &str,
        owner: &str,
        rec: &IntentRecord,
        lease_secs: i64,
    ) -> RepoResult<BroadcastReservation> {
        crate::recovery::reservation_fence_guard::validate_reservation_inputs(trade_key, owner, 1)
            .map_err(|_| TimedDbError::Conflict("broadcast_reservation_inputs"))?;
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let lease = lease_secs.clamp(1, 86_400);
        let row: Option<(String, i64, bool)> = self
            .db
            .timed(
                "broadcast_reservation_claim",
                sqlx::query_as(
                    r#"-- One atomic claim: insert wins or nothing happens.
                       WITH inserted AS (
                           INSERT INTO intent_broadcast_reservations
                               (organization_id, trade_key, intent_id, module,
                                symbol, side, owner_id, lease_until)
                           VALUES ($1, $2, $3, $4, $5, $6, $7,
                                   now() + make_interval(secs => $8))
                           ON CONFLICT (organization_id, trade_key) DO NOTHING
                           RETURNING owner_id, claim_epoch, true AS fresh
                       ),
                       -- Take a claim over ONLY when it is genuinely free:
                       -- (a) a live lease whose owner went silent past its
                       -- expiry, or (b) a claim an owner provably abandoned
                       -- (its attempt never broadcast). A LINKED claim — a
                       -- trade that did land — is never revived.
                       taken AS (
                           UPDATE intent_broadcast_reservations
                              SET owner_id = $7,
                                  claim_epoch = claim_epoch + 1,
                                  takeover_count = takeover_count + 1,
                                  intent_id = $3,
                                  lease_until = now() + make_interval(secs => $8),
                                  status = 'reserved',
                                  signature = NULL,
                                  updated_at = now()
                            WHERE organization_id = $1 AND trade_key = $2
                              AND NOT EXISTS (SELECT 1 FROM inserted)
                              AND (status = 'abandoned'
                                   OR (status = 'reserved' AND lease_until < now()))
                            RETURNING owner_id, claim_epoch, true AS fresh
                       )
                       SELECT * FROM inserted
                       UNION ALL
                       SELECT * FROM taken"#,
                )
                .bind(org)
                .bind(trade_key)
                .bind(&rec.intent_id)
                .bind(&rec.module)
                .bind(&rec.symbol)
                .bind(&rec.side)
                .bind(owner)
                .bind(lease)
                .fetch_optional(self.db.pool()),
            )
            .await?;

        if let Some((owner, epoch, fresh)) = row {
            crate::recovery::reservation_fence_guard::classify_claim_verdict(
                trade_key, &owner, epoch, fresh,
            )
            .map_err(|_| TimedDbError::Conflict("broadcast_reservation_fence"))?;
            return Ok(BroadcastReservation {
                trade_key: trade_key.to_string(),
                owner,
                epoch,
                fresh,
            });
        }
        // Lost the claim: report the CURRENT holder so logs name the blocker.
        let current: Option<(String, i64)> = self
            .db
            .timed(
                "broadcast_reservation_holder",
                sqlx::query_as(
                    "SELECT owner_id, claim_epoch FROM intent_broadcast_reservations \
                     WHERE organization_id = $1 AND trade_key = $2",
                )
                .bind(org)
                .bind(trade_key)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        let (owner, epoch) = current.unwrap_or_else(|| ("unknown".into(), 0));
        Ok(BroadcastReservation {
            trade_key: trade_key.to_string(),
            owner,
            epoch,
            fresh: false,
        })
    }

    /// Extend the lease only while this owner's epoch is still current.
    /// Returns false when the caller was fenced out (lease taken over).
    pub async fn heartbeat(
        &self,
        trade_key: &str,
        owner: &str,
        epoch: i64,
        lease_secs: i64,
    ) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = self
            .db
            .timed(
                "broadcast_reservation_heartbeat",
                sqlx::query_as(
                    r#"UPDATE intent_broadcast_reservations
                          SET lease_until = now() + make_interval(secs => $4),
                              updated_at = now()
                        WHERE organization_id = $1 AND trade_key = $2
                          AND owner_id = $3 AND claim_epoch = $5
                          AND status = 'reserved'
                        RETURNING claim_epoch"#,
                )
                .bind(org)
                .bind(trade_key)
                .bind(owner)
                .bind(lease_secs.clamp(1, 86_400))
                .bind(epoch)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Terminal success: the attempt produced `signature`. Only the current
    /// owner's epoch may complete the claim. Returns false when fenced out or
    /// when the reservation was already terminal (idempotent no-op).
    pub async fn complete(
        &self,
        trade_key: &str,
        signature: &str,
        owner: &str,
        epoch: i64,
    ) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = self
            .db
            .timed(
                "broadcast_reservation_complete",
                sqlx::query_as(
                    r#"UPDATE intent_broadcast_reservations
                          SET status = 'linked', signature = $4, updated_at = now()
                        WHERE organization_id = $1 AND trade_key = $2
                          AND owner_id = $3 AND claim_epoch = $5
                          AND status = 'reserved'
                        RETURNING claim_epoch"#,
                )
                .bind(org)
                .bind(trade_key)
                .bind(owner)
                .bind(signature)
                .bind(epoch)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Terminal failure: the attempt provably never broadcast. The trade key
    /// becomes free for a retry. Same fencing rule as [`Self::complete`].
    pub async fn abandon(&self, trade_key: &str, owner: &str, epoch: i64) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = self
            .db
            .timed(
                "broadcast_reservation_abandon",
                sqlx::query_as(
                    r#"UPDATE intent_broadcast_reservations
                          SET status = 'abandoned', updated_at = now()
                        WHERE organization_id = $1 AND trade_key = $2
                          AND owner_id = $3 AND claim_epoch = $4
                          AND status = 'reserved'
                        RETURNING claim_epoch"#,
                )
                .bind(org)
                .bind(trade_key)
                .bind(owner)
                .bind(epoch)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Close the LIVE reservation this owner created for `intent_id`. Used by
    /// the production sink after the broadcast, where only the journal intent
    /// id is available (the logical trade key is not re-derived). Returns
    /// false when the caller was fenced out or the claim is already terminal.
    pub async fn complete_by_intent(
        &self,
        intent_id: &str,
        owner: &str,
        signature: &str,
    ) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = self
            .db
            .timed(
                "broadcast_reservation_complete_by_intent",
                sqlx::query_as(
                    r#"UPDATE intent_broadcast_reservations
                          SET status = 'linked', signature = $3, updated_at = now()
                        WHERE organization_id = $1 AND intent_id = $2
                          AND owner_id = $4 AND status = 'reserved'
                        RETURNING claim_epoch"#,
                )
                .bind(org)
                .bind(intent_id)
                .bind(signature)
                .bind(owner)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Free the live reservation for `intent_id` after a provably-never-sent
    /// attempt. Same fencing rule as [`Self::complete_by_intent`].
    pub async fn abandon_by_intent(&self, intent_id: &str, owner: &str) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = self
            .db
            .timed(
                "broadcast_reservation_abandon_by_intent",
                sqlx::query_as(
                    r#"UPDATE intent_broadcast_reservations
                          SET status = 'abandoned', updated_at = now()
                        WHERE organization_id = $1 AND intent_id = $2
                          AND owner_id = $3 AND status = 'reserved'
                        RETURNING claim_epoch"#,
                )
                .bind(org)
                .bind(intent_id)
                .bind(owner)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Current reservation row, if any (`status` is one of reserved/linked/
    /// abandoned). Used by operator surfaces and tests.
    pub async fn get(&self, trade_key: &str) -> RepoResult<Option<(String, i64, String)>> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(String, i64, String)> = self
            .db
            .timed(
                "broadcast_reservation_get",
                sqlx::query_as(
                    "SELECT owner_id, claim_epoch, status \
                       FROM intent_broadcast_reservations \
                      WHERE organization_id = $1 AND trade_key = $2",
                )
                .bind(org)
                .bind(trade_key)
                .fetch_optional(self.db.pool()),
            )
            .await?;
        Ok(row)
    }

    /// Operator-visible detail of every claim that needs a human decision:
    /// `reserved` rows whose lease lapsed (the owner never linked or
    /// abandoned) and `linked` rows that carry no signature (a completion
    /// without proof of broadcast). Read-only.
    /// Claims an operator must decide on, for ONE page (gap #78 follow-up).
    ///
    /// This is the read behind the operator sweep, so it carries the same two
    /// obligations as every other recovery read in this repository:
    ///
    /// * **newest first.** It ordered `lease_until ASC` — oldest lapse first —
    ///   so a deployment with more ambiguous claims than the page size showed
    ///   the operator only its oldest, already-stale history and never the
    ///   claim that had just lapsed. That is exactly the starvation
    ///   `lapsed_page` was fixed to remove for its own readers; the sweep kept
    ///   the old order.
    /// * **say when it truncated.** The bare `LIMIT` gave no signal, so 100
    ///   claims out of 5,000 was indistinguishable from "this is everything".
    ///   `has_more` / `total_remaining` / `next_cursor` are returned so a caller
    ///   can walk the rest and an operator can see that a walk is needed.
    pub async fn ambiguous_page(
        &self,
        limit: i64,
        cursor: Option<(chrono::DateTime<chrono::Utc>, String)>,
    ) -> RepoResult<AmbiguousReservationPage> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let page_size = limit.clamp(1, 1000);
        let (cursor_at, cursor_key) = match cursor {
            Some((at, key)) => (Some(at), Some(key)),
            None => (None, None),
        };
        let rows: Vec<BroadcastReservationRow> = self
            .db
            .timed(
                "broadcast_reservation_ambiguous_page",
                sqlx::query_as(
                    r#"SELECT trade_key, intent_id, module, symbol, side, owner_id,
                              claim_epoch, status, signature, lease_until,
                              takeover_count, created_at, updated_at,
                              lease_until < now() AS lease_lapsed,
                              EXTRACT(EPOCH FROM (now() - lease_until))::bigint AS lapsed_secs
                         FROM intent_broadcast_reservations
                        WHERE organization_id = $1
                          AND ((status = 'reserved' AND lease_until < now())
                               OR (status = 'linked' AND signature IS NULL))
                          AND ($2::timestamptz IS NULL
                               OR lease_until < $2
                               OR (lease_until = $2 AND trade_key < $3))
                        ORDER BY lease_until DESC, trade_key DESC
                        LIMIT $4"#,
                )
                .bind(org)
                .bind(cursor_at)
                .bind(cursor_key)
                .bind(page_size + 1)
                .fetch_all(self.db.pool()),
            )
            .await?;
        let total_remaining: i64 = self
            .db
            .timed(
                "broadcast_reservation_ambiguous_remaining",
                sqlx::query_scalar(
                    "SELECT count(*) FROM intent_broadcast_reservations \
                      WHERE organization_id = $1 \
                        AND ((status = 'reserved' AND lease_until < now()) \
                             OR (status = 'linked' AND signature IS NULL))",
                )
                .bind(org)
                .fetch_one(self.db.pool()),
            )
            .await
            .unwrap_or(0);
        let mut items = rows;
        let has_more = items.len() as i64 > page_size;
        if has_more {
            items.truncate(page_size as usize);
        }
        let next_cursor = items.last().map(|r| (r.lease_until, r.trade_key.clone()));
        Ok(AmbiguousReservationPage {
            items,
            has_more,
            total_remaining,
            next_cursor,
        })
    }

    /// First page of [`Self::ambiguous_page`], with the truncation logged. Kept
    /// for existing callers; a caller that needs the whole set must walk
    /// `ambiguous_page`.
    pub async fn ambiguous(&self, limit: i64) -> RepoResult<Vec<BroadcastReservationRow>> {
        let page = self.ambiguous_page(limit, None).await?;
        if page.has_more {
            tracing::warn!(
                returned = page.items.len(),
                remaining = page.total_remaining,
                "ambiguous broadcast reservations TRUNCATED: walk ambiguous_page for the rest"
            );
        }
        Ok(page.items)
    }

    /// Explicit operator decision on one ambiguous claim. `abandon` releases
    /// the trade key so a retry may broadcast again; `link` records an
    /// externally established signature. Both are CAS writes on the OWNER plus
    /// `claim_epoch` the operator names, so a sweep can never mutate a claim
    /// that changed hands after it was read. Returns false when the row no
    /// longer matches (already terminal, taken over, or a different epoch).
    pub async fn resolve_ambiguous(
        &self,
        trade_key: &str,
        expected_owner: &str,
        expected_epoch: i64,
        decision: BroadcastAmbiguity,
    ) -> RepoResult<bool> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let row: Option<(i64,)> = match decision {
            BroadcastAmbiguity::Abandon => {
                self.db
                    .timed(
                        "broadcast_reservation_resolve_abandon",
                        sqlx::query_as(
                            r#"UPDATE intent_broadcast_reservations
                              SET status = 'abandoned', updated_at = now()
                            WHERE organization_id = $1 AND trade_key = $2
                              AND owner_id = $3 AND claim_epoch = $4
                              AND status = 'reserved' AND lease_until < now()
                            RETURNING claim_epoch"#,
                        )
                        .bind(org)
                        .bind(trade_key)
                        .bind(expected_owner)
                        .bind(expected_epoch)
                        .fetch_optional(self.db.pool()),
                    )
                    .await?
            }
            BroadcastAmbiguity::LinkUnder(signature) => {
                self.db
                    .timed(
                        "broadcast_reservation_resolve_link",
                        sqlx::query_as(
                            r#"UPDATE intent_broadcast_reservations
                              SET status = 'linked', signature = $5, updated_at = now()
                            WHERE organization_id = $1 AND trade_key = $2
                              AND owner_id = $3 AND claim_epoch = $4
                              AND ((status = 'reserved' AND lease_until < now())
                                   OR (status = 'linked' AND signature IS NULL))
                            RETURNING claim_epoch"#,
                        )
                        .bind(org)
                        .bind(trade_key)
                        .bind(expected_owner)
                        .bind(expected_epoch)
                        .bind(signature)
                        .fetch_optional(self.db.pool()),
                    )
                    .await?
            }
        };
        Ok(row.is_some())
    }

    /// One PAGE of reserved-but-lease-lapsed claims: ambiguous attempts whose
    /// owner never linked or abandoned them (crash between send and link).
    ///
    /// The operator view is answered by the DATABASE clock: a caller's own
    /// `now()` is not consulted, so a skewed operator host cannot declare a
    /// live reservation lapsed (or miss a lapsed one).
    ///
    /// Ordering is NEWEST LAPSE FIRST and the walk is a `(lease_until,
    /// trade_key)` DESC keyset: an oldest-first `LIMIT` filled every page with
    /// the same ancient rows, so a freshly lapsed — and therefore most
    /// actionable — ambiguous attempt could never appear in the operator view
    /// at all (gap #78). `has_more`/`total_remaining` make the cap visible.
    pub async fn lapsed_page(
        &self,
        limit: i64,
        cursor: Option<(chrono::DateTime<chrono::Utc>, String)>,
    ) -> RepoResult<LapsedReservationPage> {
        let org = crate::db::deployment_org::deployment_org_uuid(&self.db).await?;
        let page_size = limit.clamp(1, 1000);
        let (cursor_at, cursor_key) = match cursor {
            Some((at, key)) => (Some(at), Some(key)),
            None => (None, None),
        };
        let rows: Vec<(String, String, i64, chrono::DateTime<chrono::Utc>)> = self
            .db
            .timed(
                "broadcast_reservation_lapsed_page",
                sqlx::query_as(
                    "SELECT trade_key, owner_id, claim_epoch, lease_until \
                       FROM intent_broadcast_reservations \
                      WHERE organization_id = $1 AND status = 'reserved' \
                        AND lease_until <= now() \
                        AND ($2::timestamptz IS NULL
                             OR lease_until < $2
                             OR (lease_until = $2 AND trade_key < $3)) \
                      ORDER BY lease_until DESC, trade_key DESC LIMIT $4",
                )
                .bind(org)
                .bind(cursor_at)
                .bind(cursor_key.clone())
                .bind(page_size + 1)
                .fetch_all(self.db.pool()),
            )
            .await?;
        let has_more = rows.len() as i64 > page_size;
        let rows: Vec<(String, String, i64, chrono::DateTime<chrono::Utc>)> =
            rows.into_iter().take(page_size as usize).collect();
        let total_remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM intent_broadcast_reservations \
              WHERE organization_id = $1 AND status = 'reserved' \
                AND lease_until <= now() \
                AND ($2::timestamptz IS NULL
                     OR lease_until < $2
                     OR (lease_until = $2 AND trade_key < $3))",
        )
        .bind(org)
        .bind(cursor_at)
        .bind(cursor_key)
        .fetch_one(self.db.pool())
        .await
        .unwrap_or(0);
        let next_cursor = rows.last().map(|(k, _, _, at)| (*at, k.clone()));
        Ok(LapsedReservationPage {
            items: rows
                .into_iter()
                .map(|(k, owner, epoch, _)| (k, owner, epoch))
                .collect(),
            has_more,
            total_remaining,
            next_cursor,
        })
    }

    /// The FIRST PAGE of [`Self::lapsed_page`] (newest lapse first). A truncated
    /// view is logged, never silent.
    pub async fn list_lapsed(&self, limit: i64) -> RepoResult<Vec<(String, String, i64)>> {
        let page = self.lapsed_page(limit, None).await?;
        if page.has_more {
            tracing::warn!(
                returned = page.items.len(),
                remaining = page.total_remaining,
                "lapsed broadcast reservations TRUNCATED: walk lapsed_page for the rest"
            );
        }
        Ok(page.items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chain hash is deterministic and sensitive to every field.
    #[test]
    fn audit_chain_hash_is_deterministic_and_field_sensitive() {
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let detail = serde_json::json!({"k": 1});
        let h1 = AuditRepo::chain_hash(
            "prev",
            &ts,
            "actor",
            "action",
            Some("t"),
            "success",
            &detail,
        );
        let h2 = AuditRepo::chain_hash(
            "prev",
            &ts,
            "actor",
            "action",
            Some("t"),
            "success",
            &detail,
        );
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64, "sha256 hex");
        // Every field changes the hash.
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "PREV",
                &ts,
                "actor",
                "action",
                Some("t"),
                "success",
                &detail
            )
        );
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "prev",
                &ts,
                "actor2",
                "action",
                Some("t"),
                "success",
                &detail
            )
        );
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "prev",
                &ts,
                "actor",
                "action2",
                Some("t"),
                "success",
                &detail
            )
        );
        assert_ne!(
            h1,
            AuditRepo::chain_hash("prev", &ts, "actor", "action", None, "success", &detail)
        );
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "prev",
                &ts,
                "actor",
                "action",
                Some("t"),
                "failure",
                &detail
            )
        );
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "prev",
                &ts,
                "actor",
                "action",
                Some("t"),
                "success",
                &serde_json::json!({"k": 2})
            )
        );
        let ts2 = DateTime::from_timestamp(1_700_000_001, 0).unwrap();
        assert_ne!(
            h1,
            AuditRepo::chain_hash(
                "prev",
                &ts2,
                "actor",
                "action",
                Some("t"),
                "success",
                &detail
            )
        );
    }

    /// Order row mapping tolerates garbage columns (defensive defaults) so a
    /// partially-written row can never panic the recovery path.
    #[test]
    fn order_status_parsing_defaults_to_unknown() {
        assert_eq!(OrderStatus::parse("bogus"), None);
        assert!(OrderStatus::parse("filled").unwrap().is_terminal());
        assert!(!OrderStatus::parse("submitted").unwrap().is_terminal());
    }
}

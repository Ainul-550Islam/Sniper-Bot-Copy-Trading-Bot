//! Cold-restart reconstruction of a tenant copy executor's operational book
//! (batch 31).
//!
//! Batches 29 and 30 made the restart path work WHEN the operational book still
//! held the mirrored position: the projection re-seeds the mirror signature from
//! `state.position(id)`, and the link journal that names the position is durable
//! in PostgreSQL. But the operational book itself (`AppState`) is in-process
//! memory. After a REAL process restart it is empty, and nothing rebuilt it:
//!
//! * `state.position(id)` answered `None`, so the batch-29 signature re-seed
//!   claimed nothing and the executor's own entry fills stayed unattributed;
//! * worse, the engine's exit path resolves a leader sell through
//!   `state.find_open(BotModule::Copy, mint)`. With an empty book that is `None`,
//!   so the pipeline refuses the sell with `NoPositionToExit` — the tenant keeps
//!   holding a mirrored token it can no longer manage, even though its own
//!   durable `positions` row says it is open.
//!
//! This module closes that gap for the tenant path: before the factory attaches
//! the journal and the sink, it restores THIS tenant's own open COPY positions
//! from the durable tenant rows into the operational state.
//!
//! # Why not `PositionRepo::list_open` / `persist::restore`
//!
//! Those are the DEPLOYMENT-scoped legacy path: they bind
//! `deployment_organization_id()`, so using them for a tenant would load the
//! deployment organization's book into a tenant's state. The read here is
//! `TenantPositionRead::list_open`, scoped to the acting organization and
//! org-asserted by the repository.
//!
//! # Fail-closed rules
//!
//! * only `source == "copy"` rows are restored — a tenant's sniper or manual
//!   positions are not this executor's book;
//! * a row already present in the operational state is NEVER overwritten: a live
//!   in-process record is fresher than its projection, and clobbering it would
//!   undo a concurrent fill;
//! * an unknown source/venue/mode/status label, a non-finite figure or a
//!   negative latency refuses THAT ROW (logged + metered) rather than guessing a
//!   default — a wrong `source`/`status` in a live book is worse than a missing
//!   one;
//! * a failed read restores nothing and returns 0: the executor then behaves
//!   exactly as it did before this batch, instead of acting on a partial answer.

use std::sync::Arc;

use bot_core::db::Database;
use bot_core::models::{ExecutionMode, Position, PositionStatus, TradeSource, Venue};
use bot_core::obs::metrics;
use bot_core::state::Shared;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::positions::{model::TenantPosition, TenantPositionRead};
use bot_core::trading_repository::query_scope::TradingQueryScope;
use tracing::{info, warn};

/// Rebuild one core [`Position`] from the acting tenant's durable row.
///
/// Refuses (rather than defaults) anything that would put a wrong identity or a
/// poisoned figure into a live operational book.
pub fn tenant_position_to_core(row: &TenantPosition) -> Result<Position, &'static str> {
    let source = TradeSource::parse(&row.source).ok_or("unknown position source")?;
    let venue = Venue::parse(&row.venue).ok_or("unknown position venue")?;
    let mode = row
        .mode
        .parse::<ExecutionMode>()
        .map_err(|_| "unknown position mode")?;
    let status = PositionStatus::parse(&row.status).ok_or("unknown position status")?;
    if [
        row.qty,
        row.avg_entry,
        row.cost_basis,
        row.realized_quote,
        row.last_mark,
    ]
    .iter()
    .any(|value| !value.is_finite())
        || row
            .realized_pnl_quote
            .is_some_and(|value| !value.is_finite())
    {
        return Err("non-finite position figure");
    }
    let entry_latency_ms = match row.entry_latency_ms {
        Some(value) => Some(u64::try_from(value).map_err(|_| "negative entry latency")?),
        None => None,
    };
    let mut position = Position::new(
        row.id.clone(),
        source,
        venue,
        mode,
        row.symbol.clone(),
        row.symbol_display.clone(),
        row.quote_symbol.clone(),
    );
    position.status = status;
    position.qty = row.qty;
    position.avg_entry = row.avg_entry;
    position.cost_basis = row.cost_basis;
    position.realized_quote = row.realized_quote;
    position.realized_pnl_quote = row.realized_pnl_quote;
    position.realized_at = row.realized_at;
    position.last_mark = row.last_mark;
    position.stop_loss = row.stop_loss;
    position.take_profit = row.take_profit;
    position.trailing_stop = row.trailing_stop;
    position.trailing_high_water = row.trailing_high_water;
    position.max_hold_secs = row.max_hold_secs;
    position.entry_signature = row.entry_signature.clone();
    position.exit_signature = row.exit_signature.clone();
    position.entry_latency_ms = entry_latency_ms;
    position.copied_wallet = row.copied_wallet.clone();
    position.market_id = row.market_id.clone();
    position.outcome = row.outcome.clone();
    position.reason_closed = row.reason_closed.clone();
    position.opened_at = row.opened_at;
    position.updated_at = row.updated_at;
    position.closed_at = row.closed_at;
    // `version` is the IN-PROCESS optimistic-concurrency token, never a column:
    // a restored record starts a fresh local lineage.
    position.version = 0;
    Ok(position)
}

/// Restore the acting tenant's own open COPY positions into `state`.
///
/// Returns how many positions were inserted. Never overwrites a position the
/// process already holds, never restores another organization's row, and never
/// fails the caller: an unavailable backend simply restores nothing.
pub async fn restore_tenant_copy_book(
    db: &Arc<Database>,
    state: &Shared,
    organization: OrganizationId,
) -> usize {
    let scope = TradingQueryScope::new(organization);
    let rows = match TenantPositionRead::new(Arc::clone(db))
        .list_open(&scope)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            warn!(%organization, %error, "tenant copy book restore failed — starting from the in-process book");
            meter("read");
            return 0;
        }
    };
    let mut restore = Vec::new();
    for row in rows {
        if row.source != TradeSource::Copy.as_str() {
            continue;
        }
        // A live in-process record is fresher than its durable projection.
        if state.position(&row.id).await.is_some() {
            continue;
        }
        match tenant_position_to_core(&row) {
            Ok(position) => restore.push(position),
            Err(reason) => {
                warn!(position = %row.id, reason, "tenant copy position row refused during restore");
                meter("row");
            }
        }
    }
    if restore.is_empty() {
        return 0;
    }
    let inserted = state.restore_positions(restore).await;
    if inserted > 0 {
        info!(
            %organization,
            restored = inserted,
            "tenant copy book restored from durable positions"
        );
    }
    inserted
}

fn meter(op: &str) {
    metrics::global()
        .counter(
            "copy_book_restore_errors_total",
            "Tenant copy cold-restart book restores that failed or refused a row.",
            &[("op", op)],
        )
        .inc();
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn row() -> TenantPosition {
        let now = Utc::now();
        TenantPosition {
            organization_id: OrganizationId::from(uuid::Uuid::new_v4()),
            id: "pos-cold-1".into(),
            source: "copy".into(),
            venue: "pump.fun".into(),
            mode: "paper".into(),
            status: "open".into(),
            symbol: "MintCold".into(),
            symbol_display: "COLD".into(),
            quote_symbol: "SOL".into(),
            qty: 12.5,
            avg_entry: 0.004,
            cost_basis: 0.05,
            realized_quote: 0.0,
            realized_pnl_quote: Some(0.0),
            realized_at: None,
            last_mark: 0.004,
            stop_loss: None,
            take_profit: None,
            trailing_stop: None,
            trailing_high_water: None,
            max_hold_secs: None,
            entry_signature: Some("mirror-entry-sig".into()),
            exit_signature: None,
            entry_latency_ms: Some(42),
            copied_wallet: Some("Leader111".into()),
            market_id: None,
            outcome: None,
            reason_closed: None,
            opened_at: now,
            updated_at: now,
            closed_at: None,
        }
    }

    #[test]
    fn a_copy_row_restores_its_identity_figures_and_mirror_signature() {
        let row = row();
        let position = tenant_position_to_core(&row).expect("copy row restores");
        assert_eq!(position.id, row.id);
        assert_eq!(position.source, TradeSource::Copy);
        assert_eq!(position.status, PositionStatus::Open);
        assert_eq!(position.symbol, row.symbol);
        assert_eq!(position.copied_wallet.as_deref(), Some("Leader111"));
        assert_eq!(
            position.entry_signature.as_deref(),
            Some("mirror-entry-sig"),
            "the mirror signature the batch-29 re-seed needs survives the restore"
        );
        assert!((position.qty - 12.5).abs() < f64::EPSILON);
        assert!((position.cost_basis - 0.05).abs() < f64::EPSILON);
        assert_eq!(position.entry_latency_ms, Some(42));
        assert_eq!(
            position.version, 0,
            "a restored record starts a fresh local lineage"
        );
    }

    #[test]
    fn an_unknown_identity_label_is_refused_not_defaulted() {
        let mut r = row();
        r.source = "not-a-source".into();
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.venue = "not-a-venue".into();
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.mode = "not-a-mode".into();
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.status = "not-a-status".into();
        assert!(tenant_position_to_core(&r).is_err());
    }

    #[test]
    fn a_poisoned_figure_or_negative_latency_is_refused() {
        let mut r = row();
        r.qty = f64::NAN;
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.cost_basis = f64::INFINITY;
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.realized_pnl_quote = Some(f64::NAN);
        assert!(tenant_position_to_core(&r).is_err());

        let mut r = row();
        r.entry_latency_ms = Some(-1);
        assert!(tenant_position_to_core(&r).is_err());
    }
}

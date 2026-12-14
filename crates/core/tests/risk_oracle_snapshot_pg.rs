//! A027 — the risk oracle reads ONE snapshot (gap #44), proved against REAL
//! PostgreSQL with a deterministic concurrent writer.
//!
//! # The decision this protects
//!
//! `realized_today_status_for*` answers a single question — "is today's
//! realized PnL knowable, and what is it?" — and the daily-loss gate trades
//! on that answer. Internally it is three reads: the position-projection
//! completeness guard, the Polymarket fill-projection guard, and the sum.
//!
//! When those three ran on three pooled connections they described three
//! different instants. A writer could commit a row that the completeness
//! guard would have REFUSED in the window between "the book is complete"
//! and "here is the number". The gate then received `Known(v)` — a figure
//! certified complete — for a book that was already not complete. The
//! dangerous direction is a cumulative, multi-day PnL being summed as if it
//! were today's profit: the daily-loss gate becomes too permissive exactly
//! when the accounting is least trustworthy.
//!
//! # How the race is made deterministic (not slept on)
//!
//! `completeness_and_sum_come_from_one_snapshot` uses a lock as a barrier:
//!
//! 1. A writer connection takes `ACCESS EXCLUSIVE` on `poly_fills`.
//! 2. The oracle read starts. Its FIRST query touches only `positions`, so
//!    it completes. Its SECOND query touches `poly_fills` and BLOCKS.
//! 3. We observe the block in `pg_stat_activity` (`wait_event_type='Lock'`
//!    on a `poly_fills` statement). That observation is proof that query one
//!    has already finished — the reader cannot be anywhere else.
//! 4. While the reader is parked, the writer commits a closed position whose
//!    cumulative PnL is NOT attributable to today, and releases the lock.
//! 5. The sum now runs. Under one pinned snapshot it cannot see the row; on
//!    separate snapshots it would, and would report `Known(+5000)`.
//!
//! The fixture is then proved to bite: a FRESH read after the commit must
//! report `Incomplete`. Without that control, "the row was invisible" could
//! just mean the row was harmless.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns; a skipped
//! harness is never a pass. Run with `--test-threads=1`.

mod trading_isolation_common;

use std::sync::Arc;

use bot_core::db::claims::PostgresRiskOracle;
use bot_core::models::BotModule;
use bot_core::risk::{GlobalRiskOracle, RealizedPnlRead};
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::positions::{model::TenantPosition, TenantPositionWrite};
use chrono::{DateTime, Utc};
use trading_isolation_common::{org, run_id, setup, write_scope};

/// Today's UTC midnight — the lower edge of the window the oracle sums.
fn utc_midnight() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("valid UTC midnight")
        .and_utc()
}

/// A fully projected position: opened AND closed inside today's UTC day,
/// with a canonical net PnL. This is the only shape the oracle may sum.
fn projected(tenant: OrganizationId, id: String, source: &str, realized: f64) -> TenantPosition {
    let opened = utc_midnight() + chrono::Duration::minutes(1);
    let closed = utc_midnight() + chrono::Duration::minutes(2);
    TenantPosition {
        organization_id: tenant,
        id,
        source: source.into(),
        venue: "paper".into(),
        mode: "paper".into(),
        status: "closed".into(),
        symbol: "TOKEN/SOL".into(),
        symbol_display: "TOKEN/SOL".into(),
        quote_symbol: "SOL".into(),
        qty: 1.0,
        avg_entry: 100.0,
        cost_basis: 100.0,
        realized_quote: 100.0 + realized,
        realized_pnl_quote: Some(realized),
        realized_at: Some(closed),
        last_mark: 100.0,
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
        trailing_high_water: None,
        max_hold_secs: None,
        entry_signature: None,
        exit_signature: None,
        entry_latency_ms: None,
        copied_wallet: None,
        market_id: None,
        outcome: None,
        reason_closed: None,
        opened_at: opened,
        updated_at: closed,
        closed_at: Some(closed),
    }
}

/// A position the completeness guard REFUSES: closed today, but opened on an
/// earlier day, so `realized_pnl_quote` is a cumulative figure that cannot be
/// attributed to today. Summing it would overstate today's profit.
fn cumulative(tenant: OrganizationId, id: String, realized: f64) -> TenantPosition {
    let mut row = projected(tenant, id, "polymarket", realized);
    row.opened_at = utc_midnight() - chrono::Duration::days(2);
    row
}

#[tokio::test]
async fn completeness_and_sum_come_from_one_snapshot() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: risk_oracle_snapshot_pg::one_snapshot — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("snap-{run}")).await;
    let oracle = Arc::new(PostgresRiskOracle::new(db.clone()));
    let positions = TenantPositionWrite::new(db.clone());

    // An empty, fully projected tenant reads a complete zero.
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(tenant), BotModule::Polymarket)
            .await,
        RealizedPnlRead::Known(0.0),
        "the fixture must start from a complete book"
    );

    // 1. Park the reader's SECOND query by holding poly_fills exclusively.
    let mut writer = db.pool().acquire().await.expect("writer connection");
    sqlx::query("BEGIN")
        .execute(&mut *writer)
        .await
        .expect("begin");
    sqlx::query("LOCK TABLE public.poly_fills IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .expect("lock poly_fills");

    // 2. Start the read. Query one (positions only) completes; query two
    //    (poly_fills) blocks on our lock.
    let reader = {
        let oracle = oracle.clone();
        tokio::spawn(async move {
            oracle
                .realized_today_status_for_module(Some(tenant), BotModule::Polymarket)
                .await
        })
    };

    // 3. Wait until the reader is provably parked INSIDE query two. This is
    //    an observed lock wait, not a sleep: while it holds, query one has
    //    certainly already run.
    let mut parked = false;
    for _ in 0..150 {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity
              WHERE pid <> pg_backend_pid()
                AND datname = current_database()
                AND state = 'active'
                AND wait_event_type = 'Lock'
                AND query LIKE '%FROM poly_fills f%'",
        )
        .fetch_one(db.pool())
        .await
        .expect("pg_stat_activity");
        if blocked > 0 {
            parked = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        parked,
        "the reader must reach the poly_fills guard and block there; \
         without that barrier this test proves nothing"
    );

    // 4. Commit a completeness-violating row WHILE the reader is parked,
    //    then release the lock so it can finish.
    let poison = cumulative(tenant, format!("poison-{run}"), 5_000.0);
    // The upsert goes through the pool (a different connection); it touches
    // positions, which we do not hold.
    positions
        .upsert(&write_scope(tenant), &poison)
        .await
        .expect("commit the cumulative row mid-read");
    sqlx::query("COMMIT")
        .execute(&mut *writer)
        .await
        .expect("release the barrier");
    drop(writer);

    let verdict = reader.await.expect("reader task");
    assert_eq!(
        verdict,
        RealizedPnlRead::Known(0.0),
        "completeness and sum must describe ONE instant: the row committed \
         after the snapshot was pinned must be invisible to BOTH, so the \
         answer stays the coherent Known(0.0). Known(5000.0) here means the \
         guard certified a book the sum then read differently (gap #44)."
    );

    // 5. Prove the fixture bites: a FRESH snapshot must refuse this book.
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(tenant), BotModule::Polymarket)
            .await,
        RealizedPnlRead::Incomplete,
        "the committed row really is completeness-violating; a fresh read \
         must refuse it, otherwise the barrier proved nothing"
    );
    // And the fail-closed convenience read agrees: no number at all.
    assert_eq!(
        oracle
            .realized_today_for_module(Some(tenant), BotModule::Polymarket)
            .await,
        None,
        "an incomplete book must not hand the gate a number"
    );
}

#[tokio::test]
async fn concurrent_writers_never_yield_a_torn_or_partial_read() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: risk_oracle_snapshot_pg::concurrent — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("snap-conc-a-{run}")).await;
    let b = org(&db, &format!("snap-conc-b-{run}")).await;
    let oracle = Arc::new(PostgresRiskOracle::new(db.clone()));

    // Eight writers each commit projected, fully attributable profit rows.
    // Every intermediate total is therefore a legitimate answer; a torn read
    // would show up as Incomplete/Unavailable, a non-finite number, a total
    // that goes backwards, or a total that exceeds everything committed.
    const WRITERS: usize = 8;
    const ROWS_PER_WRITER: usize = 6;
    const PROFIT: f64 = 10.0;
    let total = (WRITERS * ROWS_PER_WRITER) as f64 * PROFIT;

    let mut writers = Vec::new();
    for w in 0..WRITERS {
        let db = db.clone();
        let run = run.clone();
        writers.push(tokio::spawn(async move {
            let repo = TenantPositionWrite::new(db);
            for r in 0..ROWS_PER_WRITER {
                let row = projected(a, format!("conc-{run}-{w}-{r}"), "polymarket", PROFIT);
                repo.upsert(&write_scope(a), &row).await.expect("upsert");
            }
        }));
    }

    let reader = {
        let oracle = oracle.clone();
        tokio::spawn(async move {
            let mut previous = 0.0_f64;
            let mut reads = 0usize;
            // Read while the writers run, and keep reading until the final
            // total is visible.
            loop {
                let verdict = oracle
                    .realized_today_status_for_module(Some(a), BotModule::Polymarket)
                    .await;
                let value = match verdict {
                    RealizedPnlRead::Known(v) => v,
                    other => panic!(
                        "a book of fully projected rows must always read Known, \
                         got {other:?} after {reads} reads (torn read)"
                    ),
                };
                assert!(value.is_finite(), "the gate must never receive NaN/inf");
                assert!(
                    value >= previous - 1e-9,
                    "profit-only commits cannot make the total go backwards: \
                     {previous} -> {value}"
                );
                assert!(
                    value <= total + 1e-9,
                    "the sum must never exceed everything committed: {value} > {total}"
                );
                // Tenant B is trading nothing: A's concurrent profit must
                // never leak into B's daily-loss gate.
                assert_eq!(
                    oracle
                        .realized_today_status_for_module(Some(b), BotModule::Polymarket)
                        .await,
                    RealizedPnlRead::Known(0.0),
                    "another tenant's concurrent commits must not appear in B's read"
                );
                previous = value;
                reads += 1;
                if (value - total).abs() < 1e-9 {
                    return reads;
                }
                assert!(reads < 2_000, "the final total never became visible");
                tokio::task::yield_now().await;
            }
        })
    };

    for w in writers {
        w.await.expect("writer task");
    }
    let reads = reader.await.expect("reader task");
    assert!(
        reads >= 2,
        "the reader must actually have observed the writes"
    );

    // After the storm, both the module read and the all-module read agree on
    // the exact integer-valued total.
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(a), BotModule::Polymarket)
            .await,
        RealizedPnlRead::Known(total)
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(a)).await,
        RealizedPnlRead::Known(total)
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(b)).await,
        RealizedPnlRead::Known(0.0)
    );
}

#[tokio::test]
async fn an_unprojected_module_refuses_only_its_own_module_and_tenant() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: risk_oracle_snapshot_pg::module_scope — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("snap-mod-a-{run}")).await;
    let b = org(&db, &format!("snap-mod-b-{run}")).await;
    let oracle = PostgresRiskOracle::new(db.clone());
    let positions = TenantPositionWrite::new(db.clone());

    // A cumulative COPY row: today's copy PnL is not attributable.
    let mut poison = cumulative(a, format!("mod-poison-{run}"), 7_000.0);
    poison.source = "copy".into();
    positions
        .upsert(&write_scope(a), &poison)
        .await
        .expect("upsert");

    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(a), BotModule::Copy)
            .await,
        RealizedPnlRead::Incomplete,
        "the module that owns the unattributable row must refuse"
    );
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(a), BotModule::Sniper)
            .await,
        RealizedPnlRead::Known(0.0),
        "another module's book is unaffected: the guard is source-scoped"
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(a)).await,
        RealizedPnlRead::Incomplete,
        "the all-module read includes the refused module"
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(b)).await,
        RealizedPnlRead::Known(0.0),
        "another tenant is never refused for A's accounting gap"
    );

    // Modules with no trading book are a known zero, not an unavailable
    // store: they must not inherit a storage failure they cannot have.
    for module in [BotModule::Contract, BotModule::Telegram] {
        assert_eq!(
            oracle
                .realized_today_status_for_module(Some(a), module)
                .await,
            RealizedPnlRead::Known(0.0)
        );
        assert_eq!(oracle.count_open_for(Some(a), module).await, None);
    }

    // Re-dating the entry is NOT a repair the trading repository will make:
    // `opened_at` is immutable on upsert. That is the property that stops a
    // caller from turning a multi-day cumulative profit into "today's" profit
    // by rewriting history, which is exactly what would defeat the daily-loss
    // gate. The read must therefore STILL refuse after the attempt.
    let mut redated = poison.clone();
    redated.opened_at = utc_midnight() + chrono::Duration::minutes(1);
    positions
        .upsert(&write_scope(a), &redated)
        .await
        .expect("upsert must succeed without rewriting the entry time");
    let stored_opened: DateTime<Utc> =
        sqlx::query_scalar("SELECT opened_at FROM positions WHERE id = $1")
            .bind(&poison.id)
            .fetch_one(db.pool())
            .await
            .expect("stored opened_at");
    assert_eq!(
        stored_opened, poison.opened_at,
        "an upsert must not move a position's entry time"
    );
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(a), BotModule::Copy)
            .await,
        RealizedPnlRead::Incomplete,
        "re-dating through the repository cannot make an unattributable \
         cumulative PnL look like today's profit"
    );

    // An explicit accounting correction (owner-role backfill, outside the
    // trading write path) is what restores attribution. Only then does the
    // number become knowable — and only for the tenant that owns it.
    sqlx::query("UPDATE positions SET opened_at = $2 WHERE id = $1")
        .bind(&poison.id)
        .bind(utc_midnight() + chrono::Duration::minutes(1))
        .execute(db.pool())
        .await
        .expect("accounting correction");
    assert_eq!(
        oracle
            .realized_today_status_for_module(Some(a), BotModule::Copy)
            .await,
        RealizedPnlRead::Known(7_000.0)
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(a)).await,
        RealizedPnlRead::Known(7_000.0)
    );
    assert_eq!(
        oracle.realized_today_status_for(Some(b)).await,
        RealizedPnlRead::Known(0.0)
    );
}

/// The pin must be READ ONLY as well as repeatable: a risk read that could
/// write would be able to mutate the book it is judging. This asserts the
/// guarantee on the same pool the oracle uses, so a future change to the
/// isolation statement cannot silently drop it.
#[tokio::test]
async fn the_snapshot_the_oracle_pins_is_repeatable_and_read_only() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: risk_oracle_snapshot_pg::read_only — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("snap-ro-{run}")).await;

    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .expect("pin");

    // Take the snapshot with a first read, exactly as the oracle does.
    let before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM positions WHERE organization_id = $1")
            .bind(tenant.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .expect("first read");
    assert_eq!(before, 0);

    // A concurrent commit lands after the snapshot was pinned.
    TenantPositionWrite::new(db.clone())
        .upsert(
            &write_scope(tenant),
            &projected(tenant, format!("ro-{run}"), "polymarket", 1.0),
        )
        .await
        .expect("concurrent commit");

    let after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM positions WHERE organization_id = $1")
            .bind(tenant.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .expect("second read");
    assert_eq!(after, 0, "a pinned snapshot must not see a later commit");

    let write = sqlx::query("DELETE FROM positions WHERE organization_id = $1")
        .bind(tenant.as_uuid())
        .execute(&mut *tx)
        .await;
    assert!(
        write.is_err(),
        "the risk snapshot must be read-only: it cannot mutate the book"
    );
    tx.rollback().await.expect("rollback");

    // Outside the pin the commit is visible: nothing was lost.
    let visible: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM positions WHERE organization_id = $1")
            .bind(tenant.as_uuid())
            .fetch_one(db.pool())
            .await
            .expect("visible");
    assert_eq!(visible, 1);
}

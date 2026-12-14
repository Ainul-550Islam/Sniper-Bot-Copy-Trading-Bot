//! A026 — realized platform revenue ledger, proved against REAL PostgreSQL.
//!
//! # What this harness exists to prove
//!
//! `platform_fee_projections` records what was ASSESSED at intent time.
//! `platform_revenue_ledger` (migration 0081) records what was EARNED against
//! a proven fact. The unit tests in `trading_repository::platform_revenue`
//! prove the validation arithmetic; they cannot prove the four things that
//! only a real database can:
//!
//! 1. **Idempotent replay.** The business key is `(organization, intent,
//!    surface)`. Eight simultaneous identical posts must produce ONE row: one
//!    `Inserted` and seven `IdenticalReplay`. A retry after a timeout must
//!    never double-count revenue.
//! 2. **Payload conflict.** A replay that changes ANY immutable fact (amount,
//!    rate, reference, asset, mode, evidence, wallet, trade, position, time)
//!    is a `Conflict`, never an overwrite. The table revokes UPDATE/DELETE
//!    from `bot_app`, so a silent restatement is impossible even by hand.
//! 3. **RLS.** Under `bot_app` the ledger is visible only for the
//!    transaction-local `app.org_id`; a foreign INSERT is refused by WITH
//!    CHECK; UPDATE and DELETE are refused by privilege.
//! 4. **Integer micros.** Totals are summed as `numeric` and parsed into
//!    `i128`, so a large ledger cannot overflow an `i64` accumulator, and the
//!    per-tenant/per-mode/per-asset grouping cannot leak another tenant.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. A skipped
//! harness is never reported as a pass. Run with `--test-threads=1`: the
//! suite shares one database and uses run-unique keys.

mod trading_isolation_common;

use bot_core::billing::platform_fee::FeeSurface;
use bot_core::models::ExecutionMode;
use bot_core::tenant::OrganizationId;
use bot_core::trading_repository::platform_revenue::{
    RealizedRevenue, RevenueEvidence, RevenuePostOutcome, TenantRevenueLedger,
};
use bot_core::trading_repository::RepositoryError;
use chrono::{DateTime, TimeZone, Utc};
use trading_isolation_common::{org, read_scope, run_id, setup, write_scope};

/// A proven live fill: 0.01 SOL fee on 1 SOL notional at 100 bps.
fn revenue(org: OrganizationId, intent: &str, occurred_at: DateTime<Utc>) -> RealizedRevenue {
    RealizedRevenue {
        organization_id: org,
        intent_id: intent.into(),
        surface: FeeSurface::Copy,
        mode: ExecutionMode::Live,
        evidence: RevenueEvidence::ConfirmedFill,
        reference_id: format!("sig-{intent}"),
        asset: "SOL".into(),
        fee_micros: 10_000,
        notional_micros: 1_000_000,
        fee_bps: 100,
        wallet: Some("TenantWallet1111111111111111111111111111111".into()),
        trade_id: Some(format!("trade-{intent}")),
        position_id: Some(format!("pos-{intent}")),
        occurred_at,
    }
}

/// A fixed microsecond-precision instant. Postgres `timestamptz` stores
/// microseconds, so a venue fact is represented exactly.
fn micros_instant() -> DateTime<Utc> {
    Utc.timestamp_opt(1_764_000_000, 123_456_000).unwrap()
}

/// The closed conflict label, without depending on `RepositoryError: PartialEq`.
fn is_conflict<T>(result: Result<T, RepositoryError>) -> bool {
    matches!(result, Err(RepositoryError::Conflict("platform_revenue")))
}

#[tokio::test]
async fn identical_replay_is_idempotent_and_a_changed_fact_conflicts() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::replay — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-a-{run}")).await;
    let b = org(&db, &format!("rev-b-{run}")).await;
    let ledger = TenantRevenueLedger::new(db.clone());
    let intent = format!("int-{run}");
    let row = revenue(a, &intent, micros_instant());

    assert_eq!(
        ledger
            .post(&write_scope(a), &row)
            .await
            .expect("first post"),
        RevenuePostOutcome::Inserted
    );
    assert_eq!(
        ledger
            .post(&write_scope(a), &row)
            .await
            .expect("identical replay"),
        RevenuePostOutcome::IdenticalReplay
    );

    // Every immutable fact is part of the identity. Changing one is a
    // conflict, never a restatement of history.
    let mut changed = row.clone();
    changed.fee_micros += 1;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.notional_micros += 1;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.fee_bps = 50;
    changed.fee_micros = 5_000;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.reference_id = "sig-someone-else".into();
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.asset = "USDC".into();
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.mode = ExecutionMode::Simulate;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.evidence = RevenueEvidence::RealizedSettlement;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.wallet = None;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.trade_id = None;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.position_id = None;
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    let mut changed = row.clone();
    changed.occurred_at = micros_instant() + chrono::Duration::seconds(1);
    assert!(is_conflict(ledger.post(&write_scope(a), &changed).await));

    // The write scope is the authority: a row naming another tenant is
    // refused before any SQL runs.
    let mut foreign = row.clone();
    foreign.organization_id = b;
    assert!(matches!(
        ledger.post(&write_scope(a), &foreign).await,
        Err(RepositoryError::TenantMismatch)
    ));

    // The SAME intent under a DIFFERENT organization is a different fact.
    let mut other = row.clone();
    other.organization_id = b;
    assert_eq!(
        ledger
            .post(&write_scope(b), &other)
            .await
            .expect("other tenant owns its own intent namespace"),
        RevenuePostOutcome::Inserted
    );

    // Exactly two rows exist for this intent: one per tenant, never more.
    let (count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM public.platform_revenue_ledger WHERE intent_id = $1")
            .bind(&intent)
            .fetch_one(db.pool())
            .await
            .expect("count");
    assert_eq!(
        count, 2,
        "one realized fee per (organization, intent, surface)"
    );

    // A different surface under the same intent is a separate realized fee.
    let mut surface = row.clone();
    surface.surface = FeeSurface::Sniper;
    assert_eq!(
        ledger
            .post(&write_scope(a), &surface)
            .await
            .expect("second surface"),
        RevenuePostOutcome::Inserted
    );
}

#[tokio::test]
async fn a_nanosecond_fact_replays_identically_after_the_database_round_trip() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::nanos — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-nanos-{run}")).await;
    let ledger = TenantRevenueLedger::new(db.clone());
    // A caller-supplied instant with sub-microsecond precision. Postgres
    // cannot store the extra digits, so the replay comparison must not
    // depend on them: otherwise a retry of the SAME proven fact would be
    // reported as a conflict and the revenue would look disputed.
    let row = revenue(
        a,
        &format!("int-nanos-{run}"),
        Utc.timestamp_opt(1_764_000_001, 123_456_789).unwrap(),
    );
    assert_eq!(
        ledger
            .post(&write_scope(a), &row)
            .await
            .expect("first post"),
        RevenuePostOutcome::Inserted
    );
    assert_eq!(
        ledger
            .post(&write_scope(a), &row)
            .await
            .expect("the same fact must replay, not conflict"),
        RevenuePostOutcome::IdenticalReplay
    );
}

#[tokio::test]
async fn eight_simultaneous_identical_posts_insert_exactly_one_row() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::concurrent — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-conc-{run}")).await;
    let intent = format!("int-conc-{run}");
    let row = revenue(a, &intent, micros_instant());

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let db = db.clone();
        let row = row.clone();
        tasks.push(tokio::spawn(async move {
            TenantRevenueLedger::new(db)
                .post(&write_scope(a), &row)
                .await
                .expect("concurrent post")
        }));
    }
    let mut inserted = 0;
    let mut replayed = 0;
    for task in tasks {
        match task.await.expect("task") {
            RevenuePostOutcome::Inserted => inserted += 1,
            RevenuePostOutcome::IdenticalReplay => replayed += 1,
        }
    }
    assert_eq!((inserted, replayed), (1, 7), "one insert, seven replays");

    let (count, total): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(fee_micros), 0)::bigint
           FROM public.platform_revenue_ledger
          WHERE organization_id = $1 AND intent_id = $2",
    )
    .bind(a.as_uuid())
    .bind(&intent)
    .fetch_one(db.pool())
    .await
    .expect("count/total");
    assert_eq!(count, 1);
    assert_eq!(total, 10_000, "revenue is counted once, not eight times");
}

#[tokio::test]
async fn rls_hides_other_tenants_and_the_app_role_cannot_restate_history() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::rls — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-rls-a-{run}")).await;
    let b = org(&db, &format!("rev-rls-b-{run}")).await;
    let ledger = TenantRevenueLedger::new(db.clone());
    let intent = format!("int-rls-{run}");
    let row_a = revenue(a, &intent, micros_instant());
    let mut row_b = row_a.clone();
    row_b.organization_id = b;
    ledger.post(&write_scope(a), &row_a).await.expect("post a");
    ledger.post(&write_scope(b), &row_b).await.expect("post b");

    // The application role sees ONLY its transaction-local tenant.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SET LOCAL ROLE bot_app")
        .execute(&mut *tx)
        .await
        .expect("set role");
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .expect("set org");
    let (visible,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM public.platform_revenue_ledger WHERE intent_id = $1")
            .bind(&intent)
            .fetch_one(&mut *tx)
            .await
            .expect("visible count");
    assert_eq!(
        visible, 1,
        "bot_app must not see the other tenant's revenue"
    );
    let (org_seen,): (uuid::Uuid,) = sqlx::query_as(
        "SELECT DISTINCT organization_id FROM public.platform_revenue_ledger WHERE intent_id = $1",
    )
    .bind(&intent)
    .fetch_one(&mut *tx)
    .await
    .expect("org seen");
    assert_eq!(org_seen, a.as_uuid());
    tx.rollback().await.expect("rollback");

    // WITH CHECK: an INSERT naming another tenant is refused.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SET LOCAL ROLE bot_app")
        .execute(&mut *tx)
        .await
        .expect("set role");
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .expect("set org");
    let refused = sqlx::query(
        "INSERT INTO public.platform_revenue_ledger
             (organization_id, intent_id, surface, mode, evidence_kind, reference_id, asset,
              fee_micros, notional_micros, fee_bps, occurred_at)
         VALUES ($1, $2, 'copy', 'live', 'confirmed_fill', 'sig-x', 'SOL', 1, 100, 1, now())",
    )
    .bind(b.as_uuid())
    .bind(format!("int-rls-foreign-{run}"))
    .execute(&mut *tx)
    .await;
    assert!(
        refused.is_err(),
        "a foreign INSERT must be refused by WITH CHECK"
    );
    tx.rollback().await.expect("rollback");

    // UPDATE is revoked: history cannot be restated by the application role.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SET LOCAL ROLE bot_app")
        .execute(&mut *tx)
        .await
        .expect("set role");
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .expect("set org");
    let updated = sqlx::query(
        "UPDATE public.platform_revenue_ledger SET fee_micros = 1 WHERE intent_id = $1",
    )
    .bind(&intent)
    .execute(&mut *tx)
    .await;
    assert!(
        updated.is_err(),
        "bot_app must not be able to UPDATE revenue"
    );
    tx.rollback().await.expect("rollback");

    // DELETE is revoked too.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("SET LOCAL ROLE bot_app")
        .execute(&mut *tx)
        .await
        .expect("set role");
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .expect("set org");
    let deleted = sqlx::query("DELETE FROM public.platform_revenue_ledger WHERE intent_id = $1")
        .bind(&intent)
        .execute(&mut *tx)
        .await;
    assert!(
        deleted.is_err(),
        "bot_app must not be able to DELETE revenue"
    );
    tx.rollback().await.expect("rollback");

    // The owner still sees both rows: nothing was lost by the refusals.
    let (count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM public.platform_revenue_ledger WHERE intent_id = $1")
            .bind(&intent)
            .fetch_one(db.pool())
            .await
            .expect("count");
    assert_eq!(count, 2);
}

#[tokio::test]
async fn totals_are_integer_micros_grouped_by_surface_mode_and_tenant() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::totals — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-tot-a-{run}")).await;
    let b = org(&db, &format!("rev-tot-b-{run}")).await;
    let ledger = TenantRevenueLedger::new(db.clone());

    // Two copy rows, one sniper row, one paper row, one USDC row for A.
    for (index, surface) in [FeeSurface::Copy, FeeSurface::Copy, FeeSurface::Sniper]
        .into_iter()
        .enumerate()
    {
        let mut row = revenue(a, &format!("int-tot-{run}-{index}"), micros_instant());
        row.surface = surface;
        ledger
            .post(&write_scope(a), &row)
            .await
            .expect("post live SOL");
    }
    let mut paper = revenue(a, &format!("int-tot-paper-{run}"), micros_instant());
    paper.mode = ExecutionMode::Paper;
    paper.evidence = RevenueEvidence::PaperModel;
    ledger
        .post(&write_scope(a), &paper)
        .await
        .expect("post paper");
    let mut usdc = revenue(a, &format!("int-tot-usdc-{run}"), micros_instant());
    usdc.asset = "USDC".into();
    ledger
        .post(&write_scope(a), &usdc)
        .await
        .expect("post USDC");

    // A large row proves the accumulator is wider than i64: two rows whose
    // sum exceeds i64::MAX must still total exactly.
    for index in 0..2 {
        let mut big = revenue(a, &format!("int-tot-big-{run}-{index}"), micros_instant());
        big.fee_micros = i64::MAX / 2;
        big.notional_micros = i64::MAX;
        big.fee_bps = 500;
        ledger.post(&write_scope(a), &big).await.expect("post big");
    }

    let totals = ledger
        .totals_by_surface(&read_scope(a), ExecutionMode::Live, "SOL")
        .await
        .expect("totals");
    let copy = totals
        .iter()
        .find(|t| t.surface == FeeSurface::Copy)
        .expect("copy surface");
    let sniper = totals
        .iter()
        .find(|t| t.surface == FeeSurface::Sniper)
        .expect("sniper surface");
    assert_eq!(copy.rows, 4, "two small copy rows plus two large ones");
    assert_eq!(
        copy.fee_micros,
        20_000_i128 + 2 * (i128::from(i64::MAX) / 2),
        "the sum must not overflow an i64 accumulator"
    );
    assert!(
        copy.fee_micros > i128::from(i64::MAX),
        "the fixture must actually exceed i64 to prove the width"
    );
    assert_eq!(sniper.rows, 1);
    assert_eq!(sniper.fee_micros, 10_000);

    // Paper is a separate mode: it can never be read as live money.
    let paper_totals = ledger
        .totals_by_surface(&read_scope(a), ExecutionMode::Paper, "SOL")
        .await
        .expect("paper totals");
    assert_eq!(paper_totals.len(), 1);
    assert_eq!(paper_totals[0].rows, 1);
    assert_eq!(paper_totals[0].fee_micros, 10_000);

    // Another asset is a separate total.
    let usdc_totals = ledger
        .totals_by_surface(&read_scope(a), ExecutionMode::Live, "USDC")
        .await
        .expect("usdc totals");
    assert_eq!(usdc_totals.len(), 1);
    assert_eq!(usdc_totals[0].rows, 1);

    // Tenant B has no revenue: A's book is never summed into B's view.
    let b_totals = ledger
        .totals_by_surface(&read_scope(b), ExecutionMode::Live, "SOL")
        .await
        .expect("b totals");
    assert!(
        b_totals.is_empty(),
        "another tenant's revenue must not appear"
    );

    // The export page is tenant-bound, newest first, and bounded.
    let page = ledger
        .list(&read_scope(a), Some(ExecutionMode::Live), 3)
        .await
        .expect("list");
    assert_eq!(page.len(), 3);
    assert!(page
        .iter()
        .all(|r| r.organization_id == a && r.mode == ExecutionMode::Live));
    for pair in page.windows(2) {
        assert!(pair[0].occurred_at >= pair[1].occurred_at, "newest first");
    }
    let b_page = ledger
        .list(&read_scope(b), None, 100)
        .await
        .expect("b list");
    assert!(b_page.is_empty());
}

#[tokio::test]
async fn unproven_or_impossible_revenue_is_refused_before_it_can_be_summed() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: platform_revenue_ledger_pg::validation — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("rev-val-{run}")).await;
    let ledger = TenantRevenueLedger::new(db.clone());
    let base = revenue(a, &format!("int-val-{run}"), micros_instant());

    let label = |result: Result<RevenuePostOutcome, RepositoryError>| match result {
        Err(RepositoryError::Validation(label)) => label,
        other => panic!("expected a validation refusal, got {other:?}"),
    };

    // Live money needs live proof.
    let mut row = base.clone();
    row.evidence = RevenueEvidence::PaperModel;
    assert_eq!(
        label(ledger.post(&write_scope(a), &row).await),
        "live_revenue_needs_proof"
    );

    // Paper cannot claim a confirmed fill or a realized settlement.
    for evidence in [
        RevenueEvidence::ConfirmedFill,
        RevenueEvidence::RealizedSettlement,
    ] {
        let mut row = base.clone();
        row.mode = ExecutionMode::Paper;
        row.evidence = evidence;
        assert_eq!(
            label(ledger.post(&write_scope(a), &row).await),
            "paper_revenue_evidence"
        );
    }

    let mut row = base.clone();
    row.intent_id = "   ".into();
    assert_eq!(label(ledger.post(&write_scope(a), &row).await), "intent_id");

    let mut row = base.clone();
    row.reference_id = String::new();
    assert_eq!(
        label(ledger.post(&write_scope(a), &row).await),
        "reference_id"
    );

    let mut row = base.clone();
    row.asset = "  ".into();
    assert_eq!(label(ledger.post(&write_scope(a), &row).await), "asset");

    let mut row = base.clone();
    row.fee_micros = -1;
    assert_eq!(
        label(ledger.post(&write_scope(a), &row).await),
        "revenue_amount"
    );

    let mut row = base.clone();
    row.fee_bps = 501;
    assert_eq!(label(ledger.post(&write_scope(a), &row).await), "fee_bps");

    let mut row = base.clone();
    row.fee_bps = 0;
    assert_eq!(label(ledger.post(&write_scope(a), &row).await), "fee_bps");

    let mut row = base.clone();
    row.fee_micros = row.notional_micros + 1;
    assert_eq!(
        label(ledger.post(&write_scope(a), &row).await),
        "fee_exceeds_notional"
    );

    // A zero limit is a validation error, never "no rows".
    assert!(matches!(
        ledger.list(&read_scope(a), None, 0).await,
        Err(RepositoryError::Validation("limit"))
    ));
    assert!(matches!(
        ledger
            .totals_by_surface(&read_scope(a), ExecutionMode::Live, "   ")
            .await,
        Err(RepositoryError::Validation("asset"))
    ));

    // Nothing refused above reached the table.
    let (count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM public.platform_revenue_ledger WHERE organization_id = $1",
    )
    .bind(a.as_uuid())
    .fetch_one(db.pool())
    .await
    .expect("count");
    assert_eq!(count, 0, "a refused fact must never be posted");

    // The SQL CHECK is the second line of defence: even a hand-written
    // live+paper_model row is refused by the database itself.
    let refused = sqlx::query(
        "INSERT INTO public.platform_revenue_ledger
             (organization_id, intent_id, surface, mode, evidence_kind, reference_id, asset,
              fee_micros, notional_micros, fee_bps, occurred_at)
         VALUES ($1, $2, 'copy', 'live', 'paper_model', 'sig-x', 'SOL', 1, 100, 1, now())",
    )
    .bind(a.as_uuid())
    .bind(format!("int-val-check-{run}"))
    .execute(db.pool())
    .await;
    assert!(
        refused.is_err(),
        "the CHECK must refuse live revenue backed by a paper model"
    );
}

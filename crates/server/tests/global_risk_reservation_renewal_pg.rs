//! A029 — durable entry reservations: expiry, cross-replica visibility and
//! kill-switch fail-closed, proved against REAL PostgreSQL.
//!
//! # Why the durable store is the subject
//!
//! An accepted entry consumes aggregate risk capacity BEFORE any position or
//! fill projection exists. In one process that is an in-memory reservation.
//! Across replicas it must be a row: two workers that both read "one slot
//! free" must not both accept. `DbRiskStore` (this crate) is the only
//! implementation that shares reservations, so the proof belongs here, next
//! to the store — a core-only harness could exercise nothing but the
//! in-memory book and would prove nothing about the cluster.
//!
//! # What is proved
//!
//! 1. **Persisted before admission is released.** The reservation is a real
//!    row, readable by an independent connection, keyed by
//!    `(deployment org, reservation_id)`.
//! 2. **Cross-replica capacity.** A SECOND engine over the same database sees
//!    the first replica's in-flight entry and refuses the entry that would
//!    exceed the cap. This is the whole point of the durable book.
//! 3. **Expiry is the crash-recovery path.** A live holder keeps its slot
//!    through the renewal RPC (`RiskStore::renew_entry_reservation`, a CAS
//!    UPDATE that only extends a lease that has NOT already expired — proved
//!    in this suite's renewal tests). A reservation that outlives its TTL
//!    without renewing must stop consuming capacity, and the read purges it.
//!    A crashed worker therefore cannot hold a slot hostage forever, and a
//!    live one cannot keep a slot it never confirmed.
//! 4. **Explicit release.** Completion releases the row immediately; a second
//!    release is harmless.
//! 5. **Tenant isolation.** Tenant A's in-flight entry never consumes tenant
//!    B's capacity, and the durable row carries the tenant id.
//! 6. **Fail-closed kill switch.** An unreadable journal refuses entries; an
//!    operator stop survives a restart; and a stop whose durable STATE write
//!    FAILS latches the same refusal instead of reporting success that a
//!    restart would silently undo.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. Run with
//! `--test-threads=1`. This is repository/durable-store proof against one
//! database: it is not multi-process or live-venue evidence.

use std::sync::Arc;

use bot_core::accounting::ledger::GlobalLedger;
use bot_core::config::{DatabaseConfig, GlobalRiskConfig};
use bot_core::db::Database;
use bot_core::events::EventBus;
use bot_core::global_risk::decision::GlobalRejectReason;
use bot_core::global_risk::engine::{DecisionContext, GlobalRiskEngine};
use bot_core::global_risk::kill_switch::{KillScope, SwitchOutcome};
use bot_core::global_risk::store::{MemoryRiskStore, RiskEntryReservation, RiskStore};
use bot_core::models::{BotModule, ExecutionMode, Venue};
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use sniper_suite::accounting::DbRiskStore;

async fn setup() -> Option<Arc<Database>> {
    let url = std::env::var("POSTGRES_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Database::connect(&cfg, &url)
        .await
        .expect("configured database must connect");
    db.migrate().await.expect("migrations must apply");
    Some(Arc::new(db))
}

fn run_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

async fn org(db: &Database, slug: &str) -> OrganizationId {
    let id = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, slug, name, status) VALUES ($1, $2, $3, 'active')")
        .bind(id)
        .bind(slug)
        .bind(format!("Org {slug}"))
        .execute(db.pool())
        .await
        .expect("insert organization");
    OrganizationId::from(id)
}

/// One open-position cap, no reference conversion needed: the capacity under
/// test is a COUNT, so the decision cannot be influenced by marks or rates.
fn capped_config(slots: usize, ttl_secs: u64) -> GlobalRiskConfig {
    GlobalRiskConfig {
        max_open_positions: slots,
        entry_reservation_ttl_secs: ttl_secs,
        ..Default::default()
    }
}

fn engine(config: GlobalRiskConfig, replica: &str) -> Arc<GlobalRiskEngine> {
    Arc::new(GlobalRiskEngine::new(
        config,
        Arc::new(GlobalLedger::new(EventBus::default(), replica)),
        EventBus::default(),
        replica,
    ))
}

fn request(asset: &str) -> bot_core::global_risk::decision::GlobalRiskRequest {
    bot_core::global_risk::decision::GlobalRiskRequest {
        module: BotModule::Sniper,
        venue: Venue::PumpFun,
        wallet: "wallet-a".into(),
        strategy: "sniper".into(),
        asset: asset.into(),
        quote_asset: "USDC".into(),
        requested_quote: 1.0,
        mode: ExecutionMode::Paper,
    }
}

/// Wait until the cluster admission lease is free.
///
/// `PgEntryAdmissionGuard::drop` releases the lease on a SPAWNED task, so the
/// release lands shortly after the decision returns rather than inside it.
/// Tests therefore wait for the documented release instead of resetting the
/// row: a reset would hide a lease that is never given back. If the release
/// never lands the wait fails loudly, which is the behaviour we want to know
/// about — a stuck lease costs every other replica 30s of refused entries.
async fn wait_for_admission_free(db: &Database) {
    let org = bot_core::db::deployment_org::deployment_org_uuid(db)
        .await
        .expect("deployment org");
    for _ in 0..200 {
        let held: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM public.global_risk_entry_admission_locks
              WHERE organization_id = $1 AND holder_id IS NOT NULL AND lease_until > now()",
        )
        .bind(org)
        .fetch_one(db.pool())
        .await
        .expect("admission lock");
        if held == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the admission lease was never released after the decision returned");
}

/// Bring the durable kill-switch plane back to a known-empty state.
///
/// `restore()` restores KILL SWITCHES (not reservations) and returns how many
/// rows it read, and the plane is deployment-wide. A `release()` clears the
/// flag but keeps the row, so a previous run of this suite — or another suite
/// that engaged an operator stop — would otherwise be counted here and the
/// assertion "a fresh engine restores nothing" would be a statement about
/// whatever ran before, not about this test.
///
/// The harness owns this disposable database's deployment plane and runs with
/// `--test-threads=1`; each test creates its own tenant. Clearing the plane is
/// what makes the assertion meaningful, not a way to dodge it: the tests that
/// NEED a persisted stop engage one themselves and prove it survives a restart.
async fn reset_switch_plane(db: &Database) {
    let org = bot_core::db::deployment_org::deployment_org_uuid(db)
        .await
        .expect("deployment org");
    sqlx::query("DELETE FROM public.kill_switches WHERE organization_id = $1")
        .bind(org)
        .execute(db.pool())
        .await
        .expect("reset the durable kill-switch plane");
}

/// Count the durable reservation rows for one reservation id, on an
/// INDEPENDENT connection from the store's pool.
async fn durable_rows(db: &Database, reservation_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(reservation_id)
    .fetch_one(db.pool())
    .await
    .expect("count reservations")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_entry_is_durable_and_consumes_capacity_on_another_replica() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::cross_replica — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-{run}")).await;
    wait_for_admission_free(&db).await;
    reset_switch_plane(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));
    assert!(
        store.has_distributed_entry_reservations(),
        "the durable store must advertise shared reservations"
    );

    // Replica one accepts the only slot. The COUNT cap is enforced on the
    // deployment plane: the tenant plane deliberately fails closed on
    // aggregate caps (proved separately below), so it cannot carry this proof.
    let first = engine(capped_config(1, 300), &format!("r1-{run}"));
    first.attach_store(store.clone()).await;
    assert_eq!(first.restore().await, 0);
    let (accepted, reservation) = first
        .decide_with_reservation(
            &request(&format!("MINT-{run}")),
            &DecisionContext::default(),
        )
        .await;
    assert!(accepted.accepted(), "first entry: {}", accepted.detail);
    let reservation = reservation.expect("an accepted entry holds a reservation");
    let id = reservation.id().expect("reservation id").to_string();
    wait_for_admission_free(&db).await;

    // The row exists BEFORE admission is released, on another connection.
    assert_eq!(
        durable_rows(&db, &id).await,
        1,
        "the reservation must be durable before the entry is handed to the executor"
    );
    let stored_tenant: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT tenant_id FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(&id)
    .fetch_one(db.pool())
    .await
    .expect("tenant id");
    assert_eq!(
        stored_tenant, None,
        "a deployment-plane reservation is not attributed to a tenant"
    );

    // Replica two — a different engine, same database — must see it.
    let second = engine(capped_config(1, 300), &format!("r2-{run}"));
    second.attach_store(store.clone()).await;
    assert_eq!(second.restore().await, 0);
    let active = store
        .active_entry_reservations()
        .await
        .expect("durable reservations readable");
    assert!(
        active.iter().any(|r| r.reservation_id == id),
        "the second replica must be able to read the first replica's in-flight entry"
    );
    let (refused, none) = second
        .decide_with_reservation(
            &request(&format!("OTHER-{run}")),
            &DecisionContext::default(),
        )
        .await;
    wait_for_admission_free(&db).await;
    assert!(
        !refused.accepted(),
        "the cap is one slot and it is already reserved: {}",
        refused.detail
    );
    assert!(none.is_none(), "a refused entry holds no reservation");

    // Explicit completion releases the durable row immediately.
    reservation.release().await;
    assert_eq!(durable_rows(&db, &id).await, 0, "completion frees the slot");

    // Now the second replica can take the slot.
    let (now_ok, held) = second
        .decide_with_reservation(
            &request(&format!("OTHER-{run}")),
            &DecisionContext::default(),
        )
        .await;
    wait_for_admission_free(&db).await;
    assert!(now_ok.accepted(), "after release: {}", now_ok.detail);
    let held = held.expect("reservation");
    let second_id = held.id().expect("id").to_string();
    assert_eq!(durable_rows(&db, &second_id).await, 1);
    // Releasing twice is harmless (the completion path may race a drop).
    held.release().await;
    assert_eq!(durable_rows(&db, &second_id).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_reservation_stops_consuming_capacity_and_is_purged() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: global_risk_reservation_renewal_pg::expiry — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-exp-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));

    // A crashed worker: it wrote a reservation with the SHORTEST legal TTL and
    // then died without releasing it. Nothing renews it — expiry is the only
    // recovery path, so the slot must come back on its own.
    let crashed = engine(capped_config(1, 1), &format!("crashed-{run}"));
    crashed.attach_store(store.clone()).await;
    crashed.restore().await;
    let (accepted, reservation) = crashed
        .decide_with_reservation(&request(&format!("EXP-{run}")), &DecisionContext::default())
        .await;
    assert!(accepted.accepted(), "{}", accepted.detail);
    let reservation = reservation.expect("reservation");
    let id = reservation.id().expect("id").to_string();
    assert_eq!(durable_rows(&db, &id).await, 1);
    wait_for_admission_free(&db).await;

    // The TTL is honoured in the durable row, not just in memory.
    let ttl: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (expires_at - created_at))::float8
           FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(&id)
    .fetch_one(db.pool())
    .await
    .expect("ttl");
    // `expires_at` is computed app-side (`Utc::now() + ttl`) while `created_at`
    // defaults to the database `now()` at INSERT, so the measured window is the
    // configured TTL minus the app→DB round-trip. A 0.01s tolerance flaked under
    // load (observed 0.966s for a 1.0s TTL). The sanity check only needs to show
    // the row carries ~the configured second, not a different order of magnitude;
    // the actual expiry behaviour is proved by the wait-loop below.
    assert!(
        (ttl - 1.0).abs() < 0.5,
        "the configured reservation window must be what the row carries, got {ttl}s"
    );

    // Forget the lease WITHOUT releasing it: this is the crash.
    std::mem::forget(reservation);

    // Wait past the expiry on the DATABASE clock, not the process clock.
    let mut expired = false;
    for _ in 0..100 {
        let remaining: f64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM (expires_at - now()))::float8
               FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
        )
        .bind(&id)
        .fetch_one(db.pool())
        .await
        .expect("remaining");
        if remaining <= 0.0 {
            expired = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(expired, "the reservation must actually expire");

    // The read purges expired rows, so a crash cannot hold capacity hostage.
    let active = store.active_entry_reservations().await.expect("readable");
    assert!(
        !active.iter().any(|r| r.reservation_id == id),
        "an expired reservation must not be reported as active"
    );
    assert_eq!(
        durable_rows(&db, &id).await,
        0,
        "the expired row must be purged, not merely filtered"
    );

    // A fresh replica gets the slot back.
    let survivor = engine(capped_config(1, 300), &format!("survivor-{run}"));
    survivor.attach_store(store.clone()).await;
    survivor.restore().await;
    let (ok, held) = survivor
        .decide_with_reservation(&request(&format!("EXP-{run}")), &DecisionContext::default())
        .await;
    wait_for_admission_free(&db).await;
    assert!(
        ok.accepted(),
        "capacity must return after the crashed attempt's lease expires: {}",
        ok.detail
    );
    held.expect("reservation").release().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenants_in_flight_entry_never_consumes_anothers_capacity() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::tenant_isolation — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let a = org(&db, &format!("res-iso-a-{run}")).await;
    let b = org(&db, &format!("res-iso-b-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));
    // The tenant plane has no aggregate cap configured: its reservation book
    // is what is under test, and an aggregate cap would (correctly) fail
    // closed before any reservation was made.
    let engine = engine(capped_config(0, 300), &format!("iso-{run}"));
    engine.attach_store(store.clone()).await;
    engine.restore().await;

    let (ok_a, held_a) = engine
        .decide_tenant_with_reservation(
            &request(&format!("ISO-{run}")),
            &DecisionContext::default(),
            a,
        )
        .await;
    assert!(ok_a.accepted(), "{}", ok_a.detail);
    let held_a = held_a.expect("reservation");
    wait_for_admission_free(&db).await;

    // Same asset, same wallet, same strategy — only the tenant differs.
    let (ok_b, held_b) = engine
        .decide_tenant_with_reservation(
            &request(&format!("ISO-{run}")),
            &DecisionContext::default(),
            b,
        )
        .await;
    assert!(
        ok_b.accepted(),
        "tenant B's entry is independent of A's in-flight entry: {}",
        ok_b.detail
    );
    let held_b = held_b.expect("reservation");
    wait_for_admission_free(&db).await;

    // Each durable row names its own tenant.
    for (held, tenant) in [(&held_a, a), (&held_b, b)] {
        let id = held.id().expect("id");
        let stored: Option<uuid::Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
        )
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("tenant id");
        assert_eq!(stored, Some(tenant.as_uuid()));
    }

    // Each tenant's usage counts only its own entry.
    let (count_a, _, dup_a) = engine.reserved_entry_usage(
        BotModule::Sniper,
        Some(a),
        "USDC",
        &format!("ISO-{run}"),
        None,
    );
    let (count_b, _, _) = engine.reserved_entry_usage(
        BotModule::Sniper,
        Some(b),
        "USDC",
        &format!("ISO-{run}"),
        None,
    );
    assert_eq!(count_a, 1);
    assert_eq!(count_b, 1);
    assert!(
        dup_a,
        "the tenant's own in-flight asset is a duplicate for it"
    );

    // A second in-flight entry for A is visible to A and only to A.
    let (ok_a2, held_a2) = engine
        .decide_tenant_with_reservation(
            &request(&format!("ISO2-{run}")),
            &DecisionContext::default(),
            a,
        )
        .await;
    assert!(ok_a2.accepted(), "{}", ok_a2.detail);
    let held_a2 = held_a2.expect("reservation");
    wait_for_admission_free(&db).await;
    let (count_a, _, _) = engine.reserved_entry_usage(
        BotModule::Sniper,
        Some(a),
        "USDC",
        &format!("ISO-{run}"),
        None,
    );
    let (count_b, _, dup_b) = engine.reserved_entry_usage(
        BotModule::Sniper,
        Some(b),
        "USDC",
        &format!("ISO2-{run}"),
        None,
    );
    assert_eq!(count_a, 2, "A sees both of its own in-flight entries");
    assert_eq!(count_b, 1, "B still sees only its own");
    assert!(
        !dup_b,
        "A's second asset must not look like a duplicate to B"
    );

    // The documented tenant boundary: an aggregate cap CANNOT be enforced
    // from tenant-scoped data yet, so the tenant plane refuses rather than
    // silently bypassing the operator's limit.
    let capped = self::engine(capped_config(1, 300), &format!("iso-capped-{run}"));
    capped.attach_store(store.clone()).await;
    capped.restore().await;
    let (refused, none) = capped
        .decide_tenant_with_reservation(
            &request(&format!("ISO3-{run}")),
            &DecisionContext::default(),
            a,
        )
        .await;
    assert!(
        !refused.accepted(),
        "a configured aggregate cap must fail closed on the tenant plane"
    );
    assert!(none.is_none());
    wait_for_admission_free(&db).await;

    held_a.release().await;
    held_b.release().await;
    held_a2.release().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unwritable_reservation_refuses_the_entry_instead_of_trading_unreserved() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: global_risk_reservation_renewal_pg::unwritable — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    let tenant = org(&db, &format!("res-nowrite-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));
    let engine = engine(capped_config(4, 300), &format!("nowrite-{run}"));
    engine.attach_store(store.clone()).await;
    engine.restore().await;

    // A store whose reservation INSERT cannot succeed: the CHECK on
    // requested_quote rejects a non-positive size. The engine must refuse the
    // entry rather than trade with capacity it never reserved.
    struct Unwritable(Arc<DbRiskStore>);
    #[async_trait::async_trait]
    impl RiskStore for Unwritable {
        async fn record_decision(
            &self,
            d: &bot_core::global_risk::decision::GlobalRiskDecision,
        ) -> bool {
            self.0.record_decision(d).await
        }
        async fn recent_decisions(
            &self,
            limit: usize,
        ) -> Option<Vec<bot_core::global_risk::decision::GlobalRiskDecision>> {
            self.0.recent_decisions(limit).await
        }
        async fn upsert_kill_switch(
            &self,
            s: &bot_core::global_risk::kill_switch::KillSwitchState,
        ) -> bool {
            self.0.upsert_kill_switch(s).await
        }
        async fn append_kill_switch_event(
            &self,
            e: &bot_core::global_risk::kill_switch::KillSwitchEvent,
        ) -> bool {
            self.0.append_kill_switch_event(e).await
        }
        async fn load_kill_switches(
            &self,
        ) -> Option<Vec<bot_core::global_risk::kill_switch::KillSwitchState>> {
            self.0.load_kill_switches().await
        }
        fn has_distributed_entry_reservations(&self) -> bool {
            true
        }
        async fn acquire_entry_admission(&self) -> Option<Box<dyn Send>> {
            self.0.acquire_entry_admission().await
        }
        async fn active_entry_reservations(&self) -> Option<Vec<RiskEntryReservation>> {
            self.0.active_entry_reservations().await
        }
        async fn create_entry_reservation(&self, _r: &RiskEntryReservation) -> bool {
            false
        }
    }
    engine
        .attach_store(Arc::new(Unwritable(store.clone())))
        .await;
    let (decision, reservation) = engine
        .decide_tenant_with_reservation(
            &request(&format!("NW-{run}")),
            &DecisionContext::default(),
            tenant,
        )
        .await;
    assert!(
        !decision.accepted(),
        "an entry whose reservation cannot be persisted must be refused: {}",
        decision.detail
    );
    assert_eq!(decision.reason, Some(GlobalRejectReason::InvalidPortfolio));
    assert!(reservation.is_none());
    wait_for_admission_free(&db).await;

    // The refusal is journaled durably, so the operator can see WHY.
    let recent = store.recent_decisions(8).await.expect("decisions readable");
    assert!(
        recent.iter().any(|d| d.decision_id == decision.decision_id),
        "the refusal must reach the durable decision journal"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_switch_whose_state_cannot_be_persisted_refuses_new_entries() {
    let Some(db) = setup().await else {
        eprintln!("NOT_RUN: global_risk_reservation_renewal_pg::switch_fail_closed — POSTGRES_URL missing");
        return;
    };
    let run = run_id();
    reset_switch_plane(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));

    // 1. A readable journal: entries flow, and an operator stop is durable.
    let first = engine(capped_config(0, 300), &format!("kill-1-{run}"));
    first.attach_store(store.clone()).await;
    assert_eq!(first.restore().await, 0);
    assert!(!first.switch_journal_degraded());
    assert!(first
        .decide(&request(&format!("K-{run}")), &DecisionContext::default())
        .await
        .accepted());
    assert_eq!(
        first
            .engage(KillScope::Strategy("sniper".into()), "incident", "op")
            .await,
        SwitchOutcome::Changed
    );

    // 2. The stop survives a restart: a NEW engine restores it.
    let second = engine(capped_config(0, 300), &format!("kill-2-{run}"));
    second.attach_store(store.clone()).await;
    assert!(
        second.restore().await >= 1,
        "the operator stop must restore"
    );
    assert!(!second.switch_journal_degraded());
    let refused = second
        .decide(&request(&format!("K-{run}")), &DecisionContext::default())
        .await;
    assert_eq!(refused.reason, Some(GlobalRejectReason::StrategyKillSwitch));
    assert_eq!(
        second
            .release(KillScope::Strategy("sniper".into()), "resolved", "op")
            .await,
        SwitchOutcome::Changed
    );

    // 3. The journal becomes unreadable: entries are refused, not assumed safe.
    let third = engine(capped_config(0, 300), &format!("kill-3-{run}"));
    let memory = Arc::new(MemoryRiskStore::default());
    third.attach_store(memory.clone()).await;
    memory.set_unavailable(true);
    third.restore().await;
    assert!(third.switch_journal_degraded());
    let refused = third
        .decide(&request(&format!("K-{run}")), &DecisionContext::default())
        .await;
    assert_eq!(
        refused.reason,
        Some(GlobalRejectReason::SwitchJournalUnavailable)
    );

    // 4. The write-side hole: the switch changes in memory but its durable
    //    STATE write FAILS. Reporting success would mean a restart comes back
    //    with the emergency stop missing. The engine must latch the same
    //    refusal, and a later successful restore must clear it.
    let fourth = engine(capped_config(0, 300), &format!("kill-4-{run}"));
    let writable = Arc::new(MemoryRiskStore::default());
    fourth.attach_store(writable.clone()).await;
    fourth.restore().await;
    assert!(!fourth.switch_journal_degraded());
    assert!(
        fourth
            .decide(&request(&format!("K-{run}")), &DecisionContext::default())
            .await
            .accepted(),
        "baseline: a healthy journal allows entries"
    );

    writable.set_unavailable(true);
    assert_eq!(
        fourth
            .engage(KillScope::Venue(Venue::Jupiter), "cannot persist", "op")
            .await,
        SwitchOutcome::Changed,
        "the in-process switch still changes"
    );
    assert!(
        fourth.switch_journal_degraded(),
        "a stop that could not be persisted must NOT be reported as durable safety"
    );
    // A different venue, unrelated to the failed scope, is refused too: the
    // durable state as a whole is unproven.
    let refused = fourth
        .decide(&request(&format!("K-{run}")), &DecisionContext::default())
        .await;
    assert_eq!(
        refused.reason,
        Some(GlobalRejectReason::SwitchJournalUnavailable),
        "entries must fail closed until the journal is proven again: {}",
        refused.detail
    );

    writable.set_unavailable(false);
    fourth.restore().await;
    assert!(!fourth.switch_journal_degraded());
    assert!(
        fourth
            .decide(&request(&format!("K-{run}")), &DecisionContext::default())
            .await
            .accepted(),
        "a proven journal clears the latch"
    );

    // Leave the deployment plane as this test found it. `release()` keeps the
    // row, so without this the NEXT run of the suite would restore a switch
    // this test created and fail its own clean-plane assertion.
    reset_switch_plane(&db).await;
}

/// A LIVE holder must not lose its capacity while the entry is still in flight.
///
/// The guard is alive here — nothing is forgotten, nothing is released. The
/// entry simply takes longer than the reservation window (`send_retries` up to
/// 5 × `confirm_timeout_ms` 60s reaches the 300s default TTL, and that timeout
/// has no upper bound). Without a renewal the row expires, the read PURGES it,
/// and a second replica is handed capacity that is still committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_holder_keeps_its_capacity_past_the_original_ttl() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::live_holder — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-live-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));

    let holder = engine(capped_config(1, 1), &format!("holder-{run}"));
    holder.attach_store(store.clone()).await;
    holder.restore().await;
    let (accepted, reservation) = holder
        .decide_with_reservation(
            &request(&format!("LIVE-{run}")),
            &DecisionContext::default(),
        )
        .await;
    assert!(accepted.accepted(), "{}", accepted.detail);
    let reservation = reservation.expect("reservation").with_heartbeat();
    let id = reservation.id().expect("id").to_string();
    wait_for_admission_free(&db).await;

    // The entry is still in flight: the guard stays alive and its heartbeat
    // keeps the lease current. Wait well past the ORIGINAL window on the
    // DATABASE clock — several renewal periods, not just one.
    let original: chrono::DateTime<Utc> = sqlx::query_scalar(
        "SELECT expires_at FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(&id)
    .fetch_one(db.pool())
    .await
    .expect("expiry");
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    let extended: chrono::DateTime<Utc> = sqlx::query_scalar(
        "SELECT expires_at FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(&id)
    .fetch_one(db.pool())
    .await
    .expect("expiry after renewal");
    assert!(
        extended > original,
        "the heartbeat must push the durable expiry forward: {original} -> {extended}"
    );

    let survivor = engine(capped_config(1, 300), &format!("other-{run}"));
    survivor.attach_store(store.clone()).await;
    survivor.restore().await;
    let (other, held) = survivor
        .decide_with_reservation(
            &request(&format!("OTHER-{run}")),
            &DecisionContext::default(),
        )
        .await;
    wait_for_admission_free(&db).await;
    assert!(
        !other.accepted(),
        "a live in-flight entry must still hold its slot past the original TTL; \
         the second replica was admitted and the cap is now over-committed"
    );
    assert!(held.is_none(), "a refused entry must not reserve");
    assert_eq!(durable_rows(&db, &id).await, 1, "the live row must survive");
    reservation.release().await;
}

/// A renewal that arrives AFTER the lease expired must fail, not resurrect it.
/// `active_entry_reservations` purges expired rows, so by then another replica
/// may already have been admitted against that capacity. Re-inserting the row
/// would double-commit the slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_renewal_never_resurrects_a_purged_lease() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::late_renewal — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-late-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));
    let dead = engine(capped_config(1, 1), &format!("late-{run}"));
    dead.attach_store(store.clone()).await;
    dead.restore().await;
    let (accepted, reservation) = dead
        .decide_with_reservation(
            &request(&format!("LATE-{run}")),
            &DecisionContext::default(),
        )
        .await;
    assert!(accepted.accepted(), "{}", accepted.detail);
    let reservation = reservation.expect("reservation");
    let id = reservation.id().expect("id").to_string();
    wait_for_admission_free(&db).await;

    // The holder dies without releasing and without renewing.
    std::mem::forget(reservation);
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let _ = store.active_entry_reservations().await.expect("readable");
    assert_eq!(durable_rows(&db, &id).await, 0, "the expired row is purged");

    // A straggler renewal for that dead lease.
    let renewed = store
        .renew_entry_reservation(&id, Utc::now() + chrono::Duration::seconds(300))
        .await;
    assert!(
        !renewed,
        "a renewal must not resurrect a lease that already expired"
    );
    assert_eq!(
        durable_rows(&db, &id).await,
        0,
        "the purged row must stay purged; re-inserting it would double-commit the slot"
    );
}

/// Losing the durable lease mid-flight must stop NEW admissions, and a later
/// successful renewal must clear that refusal. The in-flight entry itself is
/// not cancelled — its outcome is unknown — but the plane stops handing out
/// capacity it can no longer prove.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_renewal_refuses_new_entries_until_a_renewal_succeeds() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::lost_renewal — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-lost-{run}")).await;
    wait_for_admission_free(&db).await;
    let inner = Arc::new(DbRiskStore::new(db.clone()));

    struct FlakyRenew(Arc<DbRiskStore>, std::sync::atomic::AtomicBool);
    #[async_trait::async_trait]
    impl RiskStore for FlakyRenew {
        async fn record_decision(
            &self,
            d: &bot_core::global_risk::decision::GlobalRiskDecision,
        ) -> bool {
            self.0.record_decision(d).await
        }
        async fn recent_decisions(
            &self,
            limit: usize,
        ) -> Option<Vec<bot_core::global_risk::decision::GlobalRiskDecision>> {
            self.0.recent_decisions(limit).await
        }
        async fn upsert_kill_switch(
            &self,
            s: &bot_core::global_risk::kill_switch::KillSwitchState,
        ) -> bool {
            self.0.upsert_kill_switch(s).await
        }
        async fn append_kill_switch_event(
            &self,
            e: &bot_core::global_risk::kill_switch::KillSwitchEvent,
        ) -> bool {
            self.0.append_kill_switch_event(e).await
        }
        async fn load_kill_switches(
            &self,
        ) -> Option<Vec<bot_core::global_risk::kill_switch::KillSwitchState>> {
            self.0.load_kill_switches().await
        }
        fn has_distributed_entry_reservations(&self) -> bool {
            true
        }
        async fn acquire_entry_admission(&self) -> Option<Box<dyn Send>> {
            self.0.acquire_entry_admission().await
        }
        async fn active_entry_reservations(&self) -> Option<Vec<RiskEntryReservation>> {
            self.0.active_entry_reservations().await
        }
        async fn create_entry_reservation(&self, r: &RiskEntryReservation) -> bool {
            self.0.create_entry_reservation(r).await
        }
        async fn release_entry_reservation(&self, id: &str) {
            self.0.release_entry_reservation(id).await;
        }
        async fn renew_entry_reservation(
            &self,
            id: &str,
            expires_at: chrono::DateTime<Utc>,
        ) -> bool {
            if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                self.0.renew_entry_reservation(id, expires_at).await
            } else {
                false
            }
        }
    }

    let store = Arc::new(FlakyRenew(
        inner.clone(),
        std::sync::atomic::AtomicBool::new(false),
    ));
    let plane = engine(capped_config(4, 300), &format!("lost-{run}"));
    plane.attach_store(store.clone()).await;
    plane.restore().await;
    let (accepted, reservation) = plane
        .decide_with_reservation(
            &request(&format!("LOST-{run}")),
            &DecisionContext::default(),
        )
        .await;
    assert!(accepted.accepted(), "{}", accepted.detail);
    let reservation = reservation.expect("reservation");
    wait_for_admission_free(&db).await;
    assert!(!plane.reservation_renewal_degraded());

    // The renewal fails while the entry is still held.
    assert!(!reservation.renew().await, "the store refuses the renewal");
    assert!(
        plane.reservation_renewal_degraded(),
        "a lost lease must latch the refusal"
    );
    let (blocked, none) = plane
        .decide_with_reservation(
            &request(&format!("NEXT-{run}")),
            &DecisionContext::default(),
        )
        .await;
    wait_for_admission_free(&db).await;
    assert!(
        !blocked.accepted(),
        "new entries must be refused: {}",
        blocked.detail
    );
    assert_eq!(
        blocked.reason,
        Some(GlobalRejectReason::ReservationLeaseLost)
    );
    assert!(none.is_none());

    // The store recovers; the next renewal clears the latch.
    store.1.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(reservation.renew().await, "the renewal succeeds again");
    assert!(!plane.reservation_renewal_degraded());
    let (ok, held) = plane
        .decide_with_reservation(
            &request(&format!("AFTER-{run}")),
            &DecisionContext::default(),
        )
        .await;
    wait_for_admission_free(&db).await;
    assert!(ok.accepted(), "admission resumes: {}", ok.detail);
    held.expect("reservation").release().await;
    reservation.release().await;
}

/// The heartbeat must not outlive its entry. It holds a WEAK reference, so
/// dropping the guard ends the beating and releases the capacity — a forgotten
/// heartbeat cannot hold a slot hostage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_heartbeat_stops_when_the_entry_drops_its_guard() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::heartbeat_stop — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-hb-{run}")).await;
    wait_for_admission_free(&db).await;
    let store = Arc::new(DbRiskStore::new(db.clone()));
    let plane = engine(capped_config(1, 1), &format!("hb-{run}"));
    plane.attach_store(store.clone()).await;
    plane.restore().await;
    let (accepted, reservation) = plane
        .decide_with_reservation(&request(&format!("HB-{run}")), &DecisionContext::default())
        .await;
    assert!(accepted.accepted(), "{}", accepted.detail);
    let heartbeat = reservation.expect("reservation").with_heartbeat();
    let id = heartbeat.id().expect("id").to_string();
    wait_for_admission_free(&db).await;

    // Let it beat at least once so the expiry demonstrably moves.
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    let beating: chrono::DateTime<Utc> = sqlx::query_scalar(
        "SELECT expires_at FROM public.global_risk_entry_reservations WHERE reservation_id = $1",
    )
    .bind(&id)
    .fetch_one(db.pool())
    .await
    .expect("expiry");

    // The entry finishes: dropping the guard stops the heartbeat AND releases.
    drop(heartbeat);
    for _ in 0..100 {
        if durable_rows(&db, &id).await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        durable_rows(&db, &id).await,
        0,
        "dropping the guard must release the row"
    );

    // Nothing re-inserts or extends it afterwards.
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    assert_eq!(
        durable_rows(&db, &id).await,
        0,
        "the heartbeat must be dead, not still renewing (last expiry {beating})"
    );
    let survivor = engine(capped_config(1, 300), &format!("hb-next-{run}"));
    survivor.attach_store(store.clone()).await;
    survivor.restore().await;
    let (ok, held) = survivor
        .decide_with_reservation(&request(&format!("HB2-{run}")), &DecisionContext::default())
        .await;
    wait_for_admission_free(&db).await;
    assert!(ok.accepted(), "the slot is free again: {}", ok.detail);
    held.expect("reservation").release().await;
}

/// With several entries in flight, a HEALTHY renewal of one must not clear the
/// concern raised by another. The lost lease is tracked per reservation, so the
/// plane stays closed until that specific entry recovers or finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_healthy_renewal_does_not_clear_another_entrys_lost_lease() {
    let Some(db) = setup().await else {
        eprintln!(
            "NOT_RUN: global_risk_reservation_renewal_pg::per_reservation — POSTGRES_URL missing"
        );
        return;
    };
    let run = run_id();
    let _tenant = org(&db, &format!("res-per-{run}")).await;
    wait_for_admission_free(&db).await;
    let inner = Arc::new(DbRiskStore::new(db.clone()));

    /// Fails renewals for ONE named reservation, delegates every other call.
    struct OneBadRenew(Arc<DbRiskStore>, std::sync::Mutex<Option<String>>);
    #[async_trait::async_trait]
    impl RiskStore for OneBadRenew {
        async fn record_decision(
            &self,
            d: &bot_core::global_risk::decision::GlobalRiskDecision,
        ) -> bool {
            self.0.record_decision(d).await
        }
        async fn recent_decisions(
            &self,
            limit: usize,
        ) -> Option<Vec<bot_core::global_risk::decision::GlobalRiskDecision>> {
            self.0.recent_decisions(limit).await
        }
        async fn upsert_kill_switch(
            &self,
            s: &bot_core::global_risk::kill_switch::KillSwitchState,
        ) -> bool {
            self.0.upsert_kill_switch(s).await
        }
        async fn append_kill_switch_event(
            &self,
            e: &bot_core::global_risk::kill_switch::KillSwitchEvent,
        ) -> bool {
            self.0.append_kill_switch_event(e).await
        }
        async fn load_kill_switches(
            &self,
        ) -> Option<Vec<bot_core::global_risk::kill_switch::KillSwitchState>> {
            self.0.load_kill_switches().await
        }
        fn has_distributed_entry_reservations(&self) -> bool {
            true
        }
        async fn acquire_entry_admission(&self) -> Option<Box<dyn Send>> {
            self.0.acquire_entry_admission().await
        }
        async fn active_entry_reservations(&self) -> Option<Vec<RiskEntryReservation>> {
            self.0.active_entry_reservations().await
        }
        async fn create_entry_reservation(&self, r: &RiskEntryReservation) -> bool {
            self.0.create_entry_reservation(r).await
        }
        async fn release_entry_reservation(&self, id: &str) {
            self.0.release_entry_reservation(id).await;
        }
        async fn renew_entry_reservation(
            &self,
            id: &str,
            expires_at: chrono::DateTime<Utc>,
        ) -> bool {
            if self.1.lock().unwrap().as_deref() == Some(id) {
                false
            } else {
                self.0.renew_entry_reservation(id, expires_at).await
            }
        }
    }

    let store = Arc::new(OneBadRenew(inner.clone(), std::sync::Mutex::new(None)));
    let plane = engine(capped_config(8, 300), &format!("per-{run}"));
    plane.attach_store(store.clone()).await;
    plane.restore().await;

    let (a_ok, a) = plane
        .decide_with_reservation(&request(&format!("PA-{run}")), &DecisionContext::default())
        .await;
    assert!(a_ok.accepted(), "{}", a_ok.detail);
    let a = a.expect("reservation a");
    wait_for_admission_free(&db).await;
    let (b_ok, b) = plane
        .decide_with_reservation(&request(&format!("PB-{run}")), &DecisionContext::default())
        .await;
    assert!(b_ok.accepted(), "{}", b_ok.detail);
    let b = b.expect("reservation b");
    wait_for_admission_free(&db).await;

    // A's renewal fails; B's succeeds.
    *store.1.lock().unwrap() = Some(a.id().expect("id a").to_string());
    assert!(!a.renew().await);
    assert!(b.renew().await, "B is healthy");
    assert!(
        plane.reservation_renewal_degraded(),
        "B's healthy renewal must NOT clear A's lost lease"
    );
    let (blocked, none) = plane
        .decide_with_reservation(&request(&format!("PC-{run}")), &DecisionContext::default())
        .await;
    wait_for_admission_free(&db).await;
    assert!(!blocked.accepted(), "{}", blocked.detail);
    assert_eq!(
        blocked.reason,
        Some(GlobalRejectReason::ReservationLeaseLost)
    );
    assert!(none.is_none());

    // A recovers on its own; only then does admission resume.
    *store.1.lock().unwrap() = None;
    assert!(a.renew().await);
    assert!(!plane.reservation_renewal_degraded());
    let (ok, held) = plane
        .decide_with_reservation(&request(&format!("PD-{run}")), &DecisionContext::default())
        .await;
    wait_for_admission_free(&db).await;
    assert!(ok.accepted(), "{}", ok.detail);
    held.expect("reservation").release().await;
    a.release().await;
    b.release().await;
}

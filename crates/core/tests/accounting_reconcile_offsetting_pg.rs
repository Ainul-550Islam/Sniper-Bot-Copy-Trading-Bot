//! A028 — offsetting accounting mismatches, proved against REAL PostgreSQL.
//!
//! # What this harness exists to prove
//!
//! The reconciliation engine compares quantities per AGGREGATE scope
//! (wallet + strategy + quote asset). Two module positions inside ONE scope
//! whose errors are equal and opposite leave that total untouched: the scope
//! balances while both positions are wrong, and `quantity_mismatch` has
//! nothing to say. The engine now reports each offending position as
//! `offsetting_mismatch`.
//!
//! The unit tests in `accounting::reconcile::offsetting_tests` prove the
//! detection arithmetic. They cannot prove the two things that only a real
//! database can:
//!
//! 1. the finding actually LANDS in `accounting_recon_findings` — migration
//!    0015 declared a CHECK over eight kinds, so without migration 0089 the
//!    INSERT is rejected and the finding would live only in one replica's
//!    RAM while the ledger merely counted a journal error;
//! 2. the finding READS BACK with its kind, subject and numbers intact, and
//!    a second run does not journal a second row for the same identity.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. A skipped
//! harness is never reported as a pass.

use bot_core::accounting::{
    fill_event, AccountingFinding, AccountingFindingKind, Applied, BookPosition, Entry, EventSide,
    GlobalLedger, LedgerStore, StoredEvent,
};
use bot_core::config::DatabaseConfig;
use bot_core::db::{accounting::AccountingRepo, Database};
use bot_core::events::EventBus;
use bot_core::models::{BotModule, ExecutionMode, Position, TradeSource, Venue};
use bot_core::reconciliation::QuantityTolerance;
use std::sync::Arc;

/// `LedgerStore` backed by the real repository — the same adapter the
/// duplicate-readback harness uses, so a journal write here takes exactly
/// the production path (tenant org resolution, CHECK constraints, RLS).
struct PgStore(Arc<Database>);

#[async_trait::async_trait]
impl LedgerStore for PgStore {
    async fn record_event(&self, e: &StoredEvent, p: &Entry) -> Option<bool> {
        AccountingRepo::new(self.0.clone())
            .record_event(e, p)
            .await
            .ok()
    }
    async fn load_events(&self) -> Option<Vec<StoredEvent>> {
        AccountingRepo::new(self.0.clone()).load_events().await.ok()
    }
    async fn load_event(&self, id: &str) -> Option<Option<StoredEvent>> {
        AccountingRepo::new(self.0.clone())
            .load_event(id)
            .await
            .ok()
    }
    async fn upsert_position(&self, p: &BookPosition) -> bool {
        AccountingRepo::new(self.0.clone())
            .upsert_position(p)
            .await
            .is_ok()
    }
    async fn append_finding(&self, f: &AccountingFinding) -> bool {
        AccountingRepo::new(self.0.clone())
            .append_finding(f)
            .await
            .is_ok()
    }
    async fn recent_findings(&self, n: usize) -> Option<Vec<AccountingFinding>> {
        AccountingRepo::new(self.0.clone())
            .recent_findings(n as i64)
            .await
            .ok()
    }
}

/// Connect + migrate, or `None` when the harness must report NOT_RUN.
async fn connect(test: &str) -> Option<Arc<Database>> {
    let Ok(url) = std::env::var("POSTGRES_URL") else {
        eprintln!("NOT_RUN: {test} requires POSTGRES_URL");
        return None;
    };
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Arc::new(
        Database::connect(&cfg, &url)
            .await
            .expect("postgres connect"),
    );
    db.migrate().await.expect("migrations");
    Some(db)
}

/// One buy fill in a private wallet, attributed to `position_id`.
fn buy(
    wallet: &str,
    position_id: &str,
    reference: &str,
    qty: f64,
) -> bot_core::accounting::AccountingEvent {
    fill_event(
        BotModule::Sniper,
        Venue::PumpFun,
        wallet,
        "sniper",
        "MINT",
        "SOL",
        EventSide::Buy,
        qty,
        0.01,
        qty * 0.01,
        0.0,
        ExecutionMode::Paper,
        reference,
        None,
        Some(position_id.to_string()),
        chrono::Utc::now(),
        "",
    )
}

/// A module position as the sniper module would report it.
fn module_position(id: &str, qty: f64) -> Position {
    let mut p = Position::new(
        id.to_string(),
        TradeSource::Sniper,
        Venue::PumpFun,
        ExecutionMode::Paper,
        "MINT".to_string(),
        "MINT".to_string(),
        "SOL".to_string(),
    );
    p.qty = qty;
    p.cost_basis = qty * 0.01;
    p
}

fn offsetting(findings: &[AccountingFinding]) -> Vec<&AccountingFinding> {
    findings
        .iter()
        .filter(|f| f.kind == AccountingFindingKind::OffsettingMismatch)
        .collect()
}

/// Book two ledger positions of 100 each in one private scope and return the
/// ledger plus the two position ids.
async fn ledger_with_two_positions(
    db: Arc<Database>,
    tag: &str,
) -> (Arc<GlobalLedger>, String, String) {
    let wallet = format!("{tag}-{}", uuid::Uuid::new_v4());
    let p_a = format!("{wallet}-a");
    let p_b = format!("{wallet}-b");
    let ledger = Arc::new(GlobalLedger::new(
        EventBus::new(64),
        format!("offsetting-{}", uuid::Uuid::new_v4()),
    ));
    ledger.attach_store(Arc::new(PgStore(db.clone()))).await;
    for (pid, reference) in [(&p_a, "a"), (&p_b, "b")] {
        let event = buy(&wallet, pid, &format!("{wallet}-{reference}"), 100.0);
        assert!(
            matches!(ledger.submit(event).await, Applied::New(_)),
            "the fill must book"
        );
    }
    (ledger, p_a, p_b)
}

#[tokio::test]
async fn offsetting_positions_are_flagged_and_journaled_to_postgres() {
    let Some(db) = connect("accounting_reconcile_offsetting_pg::flagged_and_journaled").await
    else {
        return;
    };
    let (ledger, p_a, p_b) = ledger_with_two_positions(db.clone(), "off").await;
    // Ledger: p-a 100, p-b 100. Module: p-a 150, p-b 50. The scope total is
    // 200 on both sides, so the aggregate comparison is silent.
    let positions = vec![module_position(&p_a, 150.0), module_position(&p_b, 50.0)];
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    let run = ledger
        .reconcile(&[], &positions, &[], since, QuantityTolerance::default())
        .await;
    let off = offsetting(&run.findings);
    assert_eq!(
        off.len(),
        2,
        "both positions must be flagged: {:?}",
        run.findings
    );
    assert!(
        !run.findings
            .iter()
            .any(|f| f.kind == AccountingFindingKind::QuantityMismatch),
        "the scope total agrees, so the aggregate check must stay silent: {:?}",
        run.findings
    );
    for f in &off {
        assert_eq!(f.action, "reported", "reconcile never repairs");
        assert!(
            f.detail.contains(&p_a) && f.detail.contains(&p_b),
            "the detail must name both counterparts: {}",
            f.detail
        );
    }
    assert_ne!(off[0].finding_id, off[1].finding_id);

    // The journal write must have been accepted by the widened CHECK (0089).
    let new_off = offsetting(&run.new);
    assert_eq!(new_off.len(), 2, "both findings must be new: {:?}", run.new);

    // Read back through the real repository: kind, subject and numbers.
    let repo = AccountingRepo::new(db.clone());
    let stored = repo.recent_findings(500).await.expect("recent findings");
    for expected in &off {
        let row = stored
            .iter()
            .find(|f| f.finding_id == expected.finding_id)
            .unwrap_or_else(|| {
                panic!(
                    "finding {} was not journaled — check migration 0089 widened the kind CHECK",
                    expected.finding_id
                )
            });
        assert_eq!(row.kind, AccountingFindingKind::OffsettingMismatch);
        assert_eq!(row.position_id, expected.position_id);
        assert_eq!(row.expected, expected.expected);
        assert_eq!(row.actual, expected.actual);
        assert_eq!(row.action, "reported");
    }

    // A second run sees the same discrepancy but must not journal it twice.
    let again = ledger
        .reconcile(&[], &positions, &[], since, QuantityTolerance::default())
        .await;
    assert_eq!(offsetting(&again.findings).len(), 2);
    assert!(
        offsetting(&again.new).is_empty(),
        "a persisting finding is journaled once per process life: {:?}",
        again.new
    );
    let after = repo.recent_findings(500).await.expect("recent findings");
    for f in &off {
        assert_eq!(
            after
                .iter()
                .filter(|r| r.finding_id == f.finding_id)
                .count(),
            1,
            "exactly one journal row per finding identity"
        );
    }
}

#[tokio::test]
async fn an_in_sync_scope_journals_no_offsetting_finding() {
    let Some(db) = connect("accounting_reconcile_offsetting_pg::in_sync").await else {
        return;
    };
    let (ledger, p_a, p_b) = ledger_with_two_positions(db.clone(), "sync").await;
    let positions = vec![module_position(&p_a, 100.0), module_position(&p_b, 100.0)];
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    let run = ledger
        .reconcile(&[], &positions, &[], since, QuantityTolerance::default())
        .await;
    assert!(
        offsetting(&run.findings).is_empty(),
        "agreement per position is not an offsetting error: {:?}",
        run.findings
    );
    let repo = AccountingRepo::new(db.clone());
    let stored = repo.recent_findings(500).await.expect("recent findings");
    assert!(
        !stored
            .iter()
            .any(|f| f.kind == AccountingFindingKind::OffsettingMismatch
                && f.position_id
                    .as_deref()
                    .is_some_and(|p| p == p_a || p == p_b)),
        "nothing may be journaled for an in-sync scope"
    );
}

#[tokio::test]
async fn a_one_sided_error_still_journals_the_aggregate_mismatch() {
    let Some(db) = connect("accounting_reconcile_offsetting_pg::one_sided").await else {
        return;
    };
    let (ledger, p_a, p_b) = ledger_with_two_positions(db.clone(), "one").await;
    // Only p-a is wrong: 250 vs 200. The aggregate owns this finding, and
    // widening the kind set must not have disturbed the existing kinds.
    let positions = vec![module_position(&p_a, 150.0), module_position(&p_b, 100.0)];
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    let run = ledger
        .reconcile(&[], &positions, &[], since, QuantityTolerance::default())
        .await;
    assert!(
        offsetting(&run.findings).is_empty(),
        "a non-cancelling error must not be double-reported: {:?}",
        run.findings
    );
    let qty: Vec<&AccountingFinding> = run
        .findings
        .iter()
        .filter(|f| f.kind == AccountingFindingKind::QuantityMismatch)
        .collect();
    assert_eq!(qty.len(), 1, "{:?}", run.findings);
    let repo = AccountingRepo::new(db.clone());
    let stored = repo.recent_findings(500).await.expect("recent findings");
    assert!(
        stored.iter().any(|f| f.finding_id == qty[0].finding_id
            && f.kind == AccountingFindingKind::QuantityMismatch),
        "the pre-existing kind must still journal and read back"
    );
}

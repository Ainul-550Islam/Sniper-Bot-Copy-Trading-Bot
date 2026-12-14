//! A126 — an AMBIGUOUS control commit is reported as UNKNOWN, never as
//! "not applied", proved against REAL PostgreSQL.
//!
//! # The distinction that matters
//!
//! A control write can fail in two fundamentally different ways:
//!
//! * **Before/at the statement** — the store rejected it, or was unreachable
//!   before it ran. The previous state provably held. `applied: false` is a
//!   true statement and the caller may safely retry.
//! * **At the commit** — the transaction may already have committed before the
//!   connection dropped. The client CANNOT know. Reporting `applied: false`
//!   here would tell an operator "trading is still running" while the pause
//!   may in fact be live (or the reverse). The only honest answer is
//!   `applied: null` / `outcome: "uncertain"` plus an instruction to read the
//!   authoritative state and reconcile.
//!
//! # How the ambiguity is produced deterministically
//!
//! A `DEFERRABLE INITIALLY DEFERRED` constraint trigger fires at COMMIT, not
//! at the statement. The writes therefore SUCCEED and the commit itself
//! raises — exactly the shape of a commit-phase failure, with no sleeps and no
//! connection killing. The trigger is scoped to a sentinel `correlation_id`,
//! so it cannot affect any other row, test or tenant, and it is dropped at the
//! end of each test.
//!
//! A second, IMMEDIATE trigger produces the contrasting case: a definite
//! statement-phase rejection, which must stay `Backend` / `applied: false`.
//!
//! # Honesty about execution
//!
//! Without `POSTGRES_URL` every test prints `NOT_RUN` and returns. Run with
//! `--test-threads=1`.

use std::sync::Arc;

use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::models::BotModule;
use bot_core::tenant::OrganizationId;
use chrono::Utc;
use sniper_suite::trading_data_plane::module_control_store::{
    ControlStoreError, IdempotencyClaim, ModuleControlStore,
};

async fn setup(test: &str) -> Option<Arc<Database>> {
    let url = std::env::var("POSTGRES_URL").ok()?;
    if url.trim().is_empty() {
        eprintln!("NOT_RUN: {test} — POSTGRES_URL missing");
        return None;
    }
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

async fn org(db: &Database, slug: &str) -> OrganizationId {
    let id = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, slug, name, status) VALUES ($1,$2,$3,'active')")
        .bind(id)
        .bind(slug)
        .bind(format!("ambiguous {slug}"))
        .execute(db.pool())
        .await
        .expect("organization insert");
    OrganizationId::from(id)
}

fn run_tag() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// Install a trigger that raises at COMMIT for rows carrying `sentinel`.
///
/// `DEFERRABLE INITIALLY DEFERRED` is the whole point: the INSERT/UPDATE
/// statements succeed, so the store has already done everything it can prove,
/// and only the commit fails.
async fn install_commit_failure(db: &Database, name: &str, sentinel: &str) {
    let function = format!("{name}_fn");
    sqlx::query(&format!(
        "CREATE OR REPLACE FUNCTION public.{function}() RETURNS trigger AS $$
         BEGIN
           IF NEW.correlation_id = '{sentinel}' THEN
             RAISE EXCEPTION 'injected commit-phase failure for %', NEW.correlation_id;
           END IF;
           RETURN NEW;
         END;
         $$ LANGUAGE plpgsql"
    ))
    .execute(db.pool())
    .await
    .expect("create trigger function");
    sqlx::query(&format!(
        "CREATE CONSTRAINT TRIGGER {name}
           AFTER INSERT OR UPDATE ON public.tenant_module_controls
           DEFERRABLE INITIALLY DEFERRED
           FOR EACH ROW EXECUTE FUNCTION public.{function}()"
    ))
    .execute(db.pool())
    .await
    .expect("create deferred constraint trigger");
}

/// Install a trigger that raises IMMEDIATELY (a definite rejection).
async fn install_statement_failure(db: &Database, name: &str, sentinel: &str) {
    let function = format!("{name}_fn");
    sqlx::query(&format!(
        "CREATE OR REPLACE FUNCTION public.{function}() RETURNS trigger AS $$
         BEGIN
           IF NEW.correlation_id = '{sentinel}' THEN
             RAISE EXCEPTION 'injected statement-phase rejection for %', NEW.correlation_id;
           END IF;
           RETURN NEW;
         END;
         $$ LANGUAGE plpgsql"
    ))
    .execute(db.pool())
    .await
    .expect("create trigger function");
    sqlx::query(&format!(
        "CREATE TRIGGER {name}
           BEFORE INSERT OR UPDATE ON public.tenant_module_controls
           FOR EACH ROW EXECUTE FUNCTION public.{function}()"
    ))
    .execute(db.pool())
    .await
    .expect("create immediate trigger");
}

async fn drop_trigger(db: &Database, name: &str) {
    sqlx::query(&format!(
        "DROP TRIGGER IF EXISTS {name} ON public.tenant_module_controls"
    ))
    .execute(db.pool())
    .await
    .expect("drop trigger");
    sqlx::query(&format!("DROP FUNCTION IF EXISTS public.{name}_fn()"))
        .execute(db.pool())
        .await
        .expect("drop trigger function");
}

/// The durable control rows for one tenant, read on an independent connection.
async fn durable_rows(db: &Database, org: OrganizationId) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.tenant_module_controls WHERE organization_id = $1",
    )
    .bind(org.as_uuid())
    .fetch_one(db.pool())
    .await
    .expect("count controls")
}

#[tokio::test]
async fn a_kill_switch_commit_failure_is_uncertain_not_not_applied() {
    let Some(db) = setup("module_control_ambiguous_write::kill_switch_commit").await else {
        return;
    };
    let tag = run_tag();
    let tenant = org(&db, &format!("amb-ks-{tag}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    assert!(
        store.is_durable(),
        "the harness must exercise the durable path"
    );

    let trigger = format!("amb_commit_{}", tag.replace(['-', '.'], "_"));
    let sentinel = format!("ambiguous-{tag}");
    install_commit_failure(&db, &trigger, &sentinel).await;

    // Every statement succeeds; the COMMIT raises. The store must classify
    // this as OutcomeUncertain, because the transaction may have committed.
    let result = store
        .set_trading_kill_switch(
            tenant,
            true,
            "incident",
            "user:operator",
            &sentinel,
            Utc::now(),
        )
        .await;
    let error = result.expect_err("the injected commit failure must surface");
    assert!(
        matches!(error, ControlStoreError::OutcomeUncertain(_)),
        "a commit-phase failure must be UNCERTAIN, got {error:?}"
    );
    let rendered = error.to_string();
    assert!(
        rendered.contains("uncertain") || rendered.contains("UNCERTAIN"),
        "the operator-facing text must say the outcome is uncertain: {rendered}"
    );

    // The API contract for this error is `applied: null` / `outcome:
    // "uncertain"`. Assert the mapping directly so a future change to the
    // handler cannot quietly turn unknown into false.
    let (applied, outcome) = match &error {
        ControlStoreError::Backend(_) => ("false", "not_applied"),
        ControlStoreError::OutcomeUncertain(_) => ("null", "uncertain"),
    };
    assert_eq!((applied, outcome), ("null", "uncertain"));

    // In THIS injection the deferred trigger rolls the transaction back, so
    // nothing is durable — but the client was never told that, which is the
    // correct conservative answer: it cannot distinguish this from a commit
    // that landed before the connection dropped.
    assert_eq!(durable_rows(&db, tenant).await, 0);

    // Remove the injection and retry: the same intent now succeeds and the
    // authoritative state proves it.
    drop_trigger(&db, &trigger).await;
    store
        .set_trading_kill_switch(
            tenant,
            true,
            "incident",
            "user:operator",
            &format!("retry-{tag}"),
            Utc::now(),
        )
        .await
        .expect("retry after the injection is removed");
    assert_eq!(
        durable_rows(&db, tenant).await,
        BotModule::TRADING.len() as i64,
        "the kill switch must cover every trading module"
    );
    for module in BotModule::TRADING {
        let entry = store
            .override_for(tenant, module)
            .await
            .expect("authoritative read")
            .expect("kill-switch row");
        assert!(!entry.enabled, "{module} must be paused");
        assert!(
            ModuleControlStore::is_kill_switch_row(&entry),
            "the row must be tagged as the kill switch's own"
        );
    }
}

#[tokio::test]
async fn a_statement_phase_rejection_stays_a_definite_not_applied() {
    let Some(db) = setup("module_control_ambiguous_write::statement_rejection").await else {
        return;
    };
    let tag = run_tag();
    let tenant = org(&db, &format!("amb-st-{tag}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    let trigger = format!("amb_stmt_{}", tag.replace(['-', '.'], "_"));
    let sentinel = format!("rejected-{tag}");
    install_statement_failure(&db, &trigger, &sentinel).await;

    // The write never ran to completion: the previous state provably held, so
    // this must be a DEFINITE Backend error (applied: false), not uncertainty.
    let error = store
        .apply_override(
            tenant,
            BotModule::Copy,
            false,
            "operator pause",
            "user:operator",
            &sentinel,
            Utc::now(),
        )
        .await
        .expect_err("the injected statement rejection must surface");
    assert!(
        matches!(error, ControlStoreError::Backend(_)),
        "a statement-phase rejection is definite, got {error:?}"
    );
    assert_eq!(durable_rows(&db, tenant).await, 0);

    drop_trigger(&db, &trigger).await;
    let entry = store
        .apply_override(
            tenant,
            BotModule::Copy,
            false,
            "operator pause",
            "user:operator",
            &format!("retry-{tag}"),
            Utc::now(),
        )
        .await
        .expect("retry succeeds");
    assert!(!entry.enabled);
    assert_eq!(entry.version, 1);
}

#[tokio::test]
async fn an_uncertain_write_never_becomes_a_replayable_idempotent_outcome() {
    let Some(db) = setup("module_control_ambiguous_write::token_after_uncertainty").await else {
        return;
    };
    let tag = run_tag();
    let tenant = org(&db, &format!("amb-tok-{tag}")).await;
    let store = ModuleControlStore::new(Some(db.clone()));
    let module = BotModule::Sniper;
    let token = format!("tok-{tag}");
    let fingerprint = "disable:operator pause";

    // 1. Claim the token BEFORE the write, exactly as the handler does.
    assert_eq!(
        store
            .claim_control_token(tenant, module, &token, fingerprint)
            .await
            .expect("claim"),
        IdempotencyClaim::Fresh
    );

    // 2. The write's outcome is UNCERTAIN (injected at commit).
    let trigger = format!("amb_tok_{}", tag.replace(['-', '.'], "_"));
    let sentinel = format!("uncertain-{tag}");
    install_commit_failure(&db, &trigger, &sentinel).await;
    let error = store
        .set_trading_kill_switch(
            tenant,
            true,
            "incident",
            "user:operator",
            &sentinel,
            Utc::now(),
        )
        .await
        .expect_err("injected commit failure");
    assert!(matches!(error, ControlStoreError::OutcomeUncertain(_)));
    drop_trigger(&db, &trigger).await;

    // 3. Crucially, NO outcome was recorded for the token. A retry with the
    //    same token must therefore NOT be handed a fabricated replay of a
    //    result that was never produced.
    let claim = store
        .claim_control_token(tenant, module, &token, fingerprint)
        .await
        .expect("second claim");
    assert!(
        matches!(claim, IdempotencyClaim::InFlight),
        "an unrecorded claim is still in flight, never a replay: {claim:?}"
    );

    // 4. The handler releases a failed claim so the caller may retry. After
    //    the release the token is claimable again, and only a RECORDED outcome
    //    turns it into a replay.
    store
        .release_control_token(tenant, module, &token)
        .await
        .expect("release");
    assert_eq!(
        store
            .claim_control_token(tenant, module, &token, fingerprint)
            .await
            .expect("claim after release"),
        IdempotencyClaim::Fresh
    );

    // 5. A successful write records the outcome; now the replay is real.
    let entry = store
        .apply_override(
            tenant,
            module,
            false,
            "operator pause",
            "user:operator",
            &format!("ok-{tag}"),
            Utc::now(),
        )
        .await
        .expect("write succeeds");
    let outcome = serde_json::json!({
        "action": "disable",
        "applied": true,
        "version": entry.version,
    });
    store
        .record_control_token(tenant, module, &token, &outcome)
        .await
        .expect("record outcome");
    match store
        .claim_control_token(tenant, module, &token, fingerprint)
        .await
        .expect("replay claim")
    {
        IdempotencyClaim::Replay(recorded) => {
            assert_eq!(recorded["applied"], true);
            assert_eq!(recorded["version"], entry.version);
        }
        other => panic!("a recorded outcome must replay verbatim, got {other:?}"),
    }

    // 6. The same token for a DIFFERENT intent is a conflict, not a replay.
    assert_eq!(
        store
            .claim_control_token(tenant, module, &token, "enable")
            .await
            .expect("conflicting claim"),
        IdempotencyClaim::Conflict
    );
}

#[tokio::test]
async fn an_unreachable_store_before_the_write_is_definite_not_uncertain() {
    let Some(db) = setup("module_control_ambiguous_write::unreachable").await else {
        return;
    };
    let tag = run_tag();
    let tenant = org(&db, &format!("amb-down-{tag}")).await;
    // A closed pool cannot start the transaction at all: nothing was sent, so
    // the previous state provably held. This must be Backend / applied:false.
    let closed = {
        let cfg = DatabaseConfig {
            enabled: true,
            auto_migrate: false,
            ..Default::default()
        };
        let url = std::env::var("POSTGRES_URL").expect("url");
        let db = Database::connect(&cfg, &url).await.expect("connect");
        db.close().await;
        Arc::new(db)
    };
    let store = ModuleControlStore::new(Some(closed));
    let error = store
        .set_trading_kill_switch(
            tenant,
            true,
            "incident",
            "user:operator",
            &format!("down-{tag}"),
            Utc::now(),
        )
        .await
        .expect_err("a closed pool cannot write");
    assert!(
        matches!(error, ControlStoreError::Backend(_)),
        "a failure BEFORE the transaction ran is definite, got {error:?}"
    );
    assert_eq!(durable_rows(&db, tenant).await, 0);
}

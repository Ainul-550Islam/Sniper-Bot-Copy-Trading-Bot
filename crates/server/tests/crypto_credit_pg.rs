//! Real-PostgreSQL proof for the confirmed → fiat-invoice credit (batch 17).
//!
//! Env-gated: needs an isolated migrated database in `POSTGRES_URL`. Without it
//! each test prints `NOT_RUN:` and returns; `REQUIRE_POSTGRES=1` turns an absent
//! database into a hard failure. No `#[ignore]`. A vacuous "4 passed" is NOT
//! evidence — run with `--nocapture` to see which it was.
//!
//! ```text
//! POSTGRES_URL=postgres://… cargo test -p sniper-suite \
//!     --test crypto_credit_pg -- --test-threads=1 --nocapture
//! ```
//!
//! Proved when it runs: a confirmed settlement credits its linked invoice
//! exactly once with the settlement's `confirmed_at`; the compare-and-set makes
//! a second credit match zero rows (no double payment); a cheap quote linked to
//! an expensive invoice never credits; an underpaid settlement never credits;
//! and another organization's invoice is invisible under RLS so it cannot be
//! credited.

use std::sync::Arc;

use bot_core::billing::crypto::{ChainObservation, CryptoInvoice, CryptoInvoiceStatus};
use bot_core::billing::crypto_credit::{decide_credit, CreditRefusal, QuoteLink};
use bot_core::config::DatabaseConfig;
use bot_core::db::Database;
use bot_core::tenant::rls_context::TenantScope;
use bot_core::tenant::OrganizationId;
use chrono::{Duration, Utc};
use sqlx::Row;
use uuid::Uuid;

const RATE: u64 = 1_000_000;
const DECIMALS: u8 = 6;

fn url() -> Option<String> {
    std::env::var("POSTGRES_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}
fn require_postgres() -> bool {
    std::env::var("REQUIRE_POSTGRES").unwrap_or_default() == "1"
}
async fn setup() -> Option<Arc<Database>> {
    let url = url()?;
    let cfg = DatabaseConfig {
        enabled: true,
        auto_migrate: true,
        ..Default::default()
    };
    let db = Database::connect(&cfg, &url).await.expect("connect");
    db.migrate().await.expect("migrations");
    Some(Arc::new(db))
}
fn not_run(name: &str) {
    if require_postgres() {
        panic!("REQUIRE_POSTGRES=1 but POSTGRES_URL is unset — {name} cannot prove itself");
    }
    println!("NOT_RUN: {name} (POSTGRES_URL unset)");
}

async fn seed_org(db: &Database, org: OrganizationId) {
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, status, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(org.as_uuid())
    .bind(format!("org-{org}"))
    .bind(format!("Org {org}"))
    .bind("active")
    .bind(now)
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed organization");
}

/// Seed an organization and a crypto-provider fiat invoice; return their ids.
async fn seed(db: &Database, cents: i64) -> (OrganizationId, Uuid) {
    let org = OrganizationId::from(Uuid::new_v4());
    seed_org(db, org).await;
    let invoice = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO invoices (id, organization_id, provider, status, amount_cents, \
         amount_paid_cents, amount_due_cents, currency) \
         VALUES ($1,$2,'crypto','open',$3,0,$3,'usd')",
    )
    .bind(invoice)
    .bind(org.as_uuid())
    .bind(cents)
    .execute(db.pool())
    .await
    .expect("invoice");
    (org, invoice)
}

/// Insert a crypto invoice quoted for `quoted_cents`, linked to `invoice`.
async fn seed_crypto(
    db: &Database,
    org: OrganizationId,
    invoice: Option<Uuid>,
    quoted_cents: u64,
) -> Uuid {
    let raw = bot_core::billing::crypto::quote_amount_raw(quoted_cents, RATE, DECIMALS).unwrap();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO crypto_invoices (id, organization_id, invoice_id, chain, asset, asset_mint, \
         decimals, pay_to, amount_raw, reference, status, required_confirmations, rate_micros, \
         rate_source, expires_at) \
         VALUES ($1,$2,$3,'solana','USDC','mint',6,'payto',$4,$5,'awaiting_payment',2,$6,\
         'fixture:usdc=1.00',$7)",
    )
    .bind(id)
    .bind(org.as_uuid())
    .bind(invoice)
    .bind(raw as i64)
    .bind(format!("ref-{id}"))
    .bind(RATE as i64)
    .bind(Utc::now() + Duration::hours(1))
    .execute(db.pool())
    .await
    .expect("crypto invoice");
    id
}

async fn link_and_settlement(db: &Database, id: Uuid) -> (QuoteLink, CryptoInvoice) {
    let row = sqlx::query(
        "SELECT organization_id, invoice_id, rate_micros, rate_source, decimals, amount_raw, \
         amount_received_raw, status, required_confirmations, observed_confirmations, \
         tx_signature, expires_at, detected_at, confirmed_at \
         FROM crypto_invoices WHERE id=$1",
    )
    .bind(id)
    .fetch_one(db.pool())
    .await
    .expect("row");
    let link = QuoteLink {
        organization_id: OrganizationId(row.try_get::<Uuid, _>("organization_id").unwrap()),
        invoice_id: row.try_get("invoice_id").unwrap(),
        rate_micros: row
            .try_get::<Option<i64>, _>("rate_micros")
            .unwrap()
            .map(|v| v as u64),
        rate_source: row.try_get("rate_source").unwrap(),
        decimals: row.try_get::<i32, _>("decimals").unwrap() as u8,
    };
    let mut s = CryptoInvoice::new(
        "ref",
        row.try_get::<i64, _>("amount_raw").unwrap() as u64,
        row.try_get::<i32, _>("required_confirmations").unwrap() as u32,
        row.try_get("expires_at").unwrap(),
    )
    .unwrap();
    s.amount_received_raw = row.try_get::<i64, _>("amount_received_raw").unwrap() as u64;
    s.observed_confirmations = row.try_get::<i32, _>("observed_confirmations").unwrap() as u32;
    s.tx_signature = row.try_get("tx_signature").unwrap();
    s.detected_at = row.try_get("detected_at").unwrap();
    s.confirmed_at = row.try_get("confirmed_at").unwrap();
    s.status =
        CryptoInvoiceStatus::parse(row.try_get::<String, _>("status").unwrap().as_str()).unwrap();
    (link, s)
}

async fn fiat_row(db: &Database, invoice: Uuid) -> (String, i64, i64) {
    let r =
        sqlx::query("SELECT status, amount_paid_cents, amount_due_cents FROM invoices WHERE id=$1")
            .bind(invoice)
            .fetch_one(db.pool())
            .await
            .expect("fiat");
    (
        r.try_get("status").unwrap(),
        r.try_get("amount_paid_cents").unwrap(),
        r.try_get("amount_due_cents").unwrap(),
    )
}

#[tokio::test]
async fn a_confirmed_settlement_credits_once_and_re_observation_is_idempotent() {
    let Some(db) = setup().await else {
        return not_run("a_confirmed_settlement_credits_once_and_re_observation_is_idempotent");
    };
    let (org, invoice) = seed(&db, 2_500).await;
    let id = seed_crypto(&db, org, Some(invoice), 2_500).await;

    let raw = bot_core::billing::crypto::quote_amount_raw(2_500, RATE, DECIMALS).unwrap();
    let mut s = CryptoInvoice::new("ref", raw, 2, Utc::now() + Duration::hours(1)).unwrap();
    s.apply_observation(
        &ChainObservation {
            tx_signature: format!("sig-{id}"),
            amount_received_raw: raw,
            confirmations: 2,
            observed_at: Utc::now(),
        },
        Utc::now(),
    )
    .unwrap();
    assert_eq!(s.status, CryptoInvoiceStatus::Confirmed);

    let (link, _) = link_and_settlement(&db, id).await;
    let fiat = sqlx::query(
        "SELECT id, organization_id, provider, status, amount_cents, amount_paid_cents, \
         amount_due_cents, currency FROM invoices WHERE id=$1",
    )
    .bind(invoice)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let fiat = crate_fiat(&fiat);
    let d = decide_credit(&link, &s, Some(&fiat));
    assert!(d.writes(), "first observation must credit: {d:?}");

    // Apply through the same compare-and-set the server uses.
    let n = sqlx::query(
        "UPDATE invoices SET status='paid', amount_paid_cents=$3, amount_due_cents=0, \
         paid_at=$4, updated_at=$4 \
         WHERE id=$1 AND organization_id=$2 AND status <> 'paid' AND amount_paid_cents=0",
    )
    .bind(invoice)
    .bind(org.as_uuid())
    .bind(2_500_i64)
    .bind(s.confirmed_at.unwrap())
    .execute(db.pool())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 1);
    let (status, paid, due) = fiat_row(&db, invoice).await;
    assert_eq!(status, "paid");
    assert_eq!(paid, 2_500);
    assert_eq!(due, 0);

    // Second attempt: zero rows, no second payment.
    let n2 = sqlx::query(
        "UPDATE invoices SET status='paid', amount_paid_cents=$3, amount_due_cents=0, \
         paid_at=$4, updated_at=$4 \
         WHERE id=$1 AND organization_id=$2 AND status <> 'paid' AND amount_paid_cents=0",
    )
    .bind(invoice)
    .bind(org.as_uuid())
    .bind(2_500_i64)
    .bind(s.confirmed_at.unwrap())
    .execute(db.pool())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n2, 0, "a second credit must match no rows");
    let (_, paid2, _) = fiat_row(&db, invoice).await;
    assert_eq!(paid2, 2_500, "no double credit");
}

/// Rebuild the pure invoice from a row (mirrors the server mapper).
fn crate_fiat(row: &sqlx::postgres::PgRow) -> bot_core::billing::invoice::Invoice {
    sniper_suite::saas::crypto_credit::fiat_from_fields(
        sniper_suite::saas::crypto_credit::FiatFields {
            id: row.try_get("id").unwrap(),
            organization_id: row.try_get("organization_id").unwrap(),
            provider: row.try_get("provider").unwrap(),
            status: row.try_get("status").unwrap(),
            amount_cents: row.try_get("amount_cents").unwrap(),
            amount_paid_cents: row.try_get("amount_paid_cents").unwrap(),
            amount_due_cents: row.try_get("amount_due_cents").unwrap(),
            currency: row.try_get("currency").unwrap(),
        },
    )
    .expect("fiat parses")
}

#[tokio::test]
async fn a_cheap_quote_linked_to_an_expensive_invoice_never_credits() {
    let Some(db) = setup().await else {
        return not_run("a_cheap_quote_linked_to_an_expensive_invoice_never_credits");
    };
    let (org, invoice) = seed(&db, 100_000).await; // $1000
    let id = seed_crypto(&db, org, Some(invoice), 1).await; // quoted 1 cent

    let raw = bot_core::billing::crypto::quote_amount_raw(1, RATE, DECIMALS).unwrap();
    let mut s = CryptoInvoice::new("ref", raw, 2, Utc::now() + Duration::hours(1)).unwrap();
    s.apply_observation(
        &ChainObservation {
            tx_signature: format!("cheap-{id}"),
            amount_received_raw: raw,
            confirmations: 5,
            observed_at: Utc::now(),
        },
        Utc::now(),
    )
    .unwrap();
    assert_eq!(s.status, CryptoInvoiceStatus::Confirmed);

    let (link, _) = link_and_settlement(&db, id).await;
    let row = sqlx::query(
        "SELECT id, organization_id, provider, status, amount_cents, amount_paid_cents, \
         amount_due_cents, currency FROM invoices WHERE id=$1",
    )
    .bind(invoice)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let d = decide_credit(&link, &s, Some(&crate_fiat(&row)));
    assert_eq!(d.refusal(), Some(CreditRefusal::AmountMismatch));
    let (status, paid, _) = fiat_row(&db, invoice).await;
    assert_eq!(status, "open", "the expensive invoice stays unpaid");
    assert_eq!(paid, 0);
}

#[tokio::test]
async fn an_underpaid_settlement_never_credits() {
    let Some(db) = setup().await else {
        return not_run("an_underpaid_settlement_never_credits");
    };
    let (org, invoice) = seed(&db, 2_500).await;
    let id = seed_crypto(&db, org, Some(invoice), 2_500).await;
    let raw = bot_core::billing::crypto::quote_amount_raw(2_500, RATE, DECIMALS).unwrap();
    let mut s = CryptoInvoice::new("ref", raw, 2, Utc::now() + Duration::hours(1)).unwrap();
    s.apply_observation(
        &ChainObservation {
            tx_signature: format!("under-{id}"),
            amount_received_raw: raw - 1,
            confirmations: 9,
            observed_at: Utc::now(),
        },
        Utc::now(),
    )
    .unwrap();
    assert_eq!(s.status, CryptoInvoiceStatus::Underpaid);
    let (link, _) = link_and_settlement(&db, id).await;
    let row = sqlx::query(
        "SELECT id, organization_id, provider, status, amount_cents, amount_paid_cents, \
         amount_due_cents, currency FROM invoices WHERE id=$1",
    )
    .bind(invoice)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let d = decide_credit(&link, &s, Some(&crate_fiat(&row)));
    assert_eq!(d.refusal(), Some(CreditRefusal::NotConfirmed));
    assert_eq!(fiat_row(&db, invoice).await.0, "open");
}

#[tokio::test]
async fn another_organizations_invoice_is_invisible_under_rls() {
    let Some(db) = setup().await else {
        return not_run("another_organizations_invoice_is_invisible_under_rls");
    };
    let (org_a, invoice_a) = seed(&db, 2_500).await;
    let (org_b, _) = seed(&db, 2_500).await;
    let id = seed_crypto(&db, org_b, Some(invoice_a), 2_500).await;

    // Under org_b's RLS context, org_a's invoice must not be readable.
    let mut scope = TenantScope::begin(db.pool(), org_b.as_uuid())
        .await
        .expect("begin tenant scope");
    let visible = sqlx::query("SELECT id FROM invoices WHERE id=$1")
        .bind(invoice_a)
        .fetch_optional(&mut **scope.transaction())
        .await
        .expect("rls read");
    assert!(
        visible.is_none(),
        "RLS must hide another tenant's invoice from the credit path"
    );

    let (link, _) = link_and_settlement(&db, id).await;
    let raw = bot_core::billing::crypto::quote_amount_raw(2_500, RATE, DECIMALS).unwrap();
    let mut s = CryptoInvoice::new("ref", raw, 2, Utc::now() + Duration::hours(1)).unwrap();
    s.apply_observation(
        &ChainObservation {
            tx_signature: format!("x-{id}"),
            amount_received_raw: raw,
            confirmations: 2,
            observed_at: Utc::now(),
        },
        Utc::now(),
    )
    .unwrap();
    // No visible invoice ⇒ refused, and org_a's invoice is untouched.
    let d = decide_credit(&link, &s, None);
    assert_eq!(d.refusal(), Some(CreditRefusal::NoLinkedInvoice));
    assert_eq!(fiat_row(&db, invoice_a).await.0, "open");
    let _ = org_a;
}

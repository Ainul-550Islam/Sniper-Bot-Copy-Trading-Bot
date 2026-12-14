//! Confirmed crypto settlement → fiat invoice credit (Part A batch 17).
//!
//! The decision itself is pure and lives in
//! `bot_core::billing::crypto_credit`; this module is the tenant-scoped I/O
//! around it. Everything runs on the CALLER's transaction, so a confirmed
//! settlement and its credit commit together or not at all — a crash cannot
//! leave "confirmed but silently uncredited" as a committed state.
//!
//! Two entry points:
//!
//! * [`check_checkout_link`] — refuses a checkout whose caller-supplied
//!   `invoice_id` disagrees with the quoted `amount_cents`. Without this, a
//!   caller could quote one cent and link a thousand-dollar invoice.
//! * [`credit_in_transaction`] — after an observation reaches `Confirmed`,
//!   decides and applies the credit, returning an honest report. A refusal
//!   never touches the fiat row; a database error is propagated so the caller
//!   rolls the whole observation back.
//!
//! The credit UPDATE is a compare-and-set (`status <> 'paid' AND
//! amount_paid_cents = 0`), so two concurrent observations cannot both credit:
//! the loser sees zero rows affected and reports `already_paid`.

use bot_core::billing::crypto::{CryptoInvoice, CryptoInvoiceStatus};
use bot_core::billing::crypto_credit::{
    apply_credit, decide_credit, CreditDecision, CreditRefusal, QuoteLink,
};
use bot_core::billing::invoice::{Invoice, InvoiceId, InvoiceStatus};
use bot_core::billing::provider::BillingProviderKind;
use bot_core::tenant::OrganizationId;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// What the credit step did, for the API response and the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditReport {
    /// `credited` | `already_paid` | `refused` | `not_attempted`.
    pub outcome: &'static str,
    /// Machine-readable refusal reason, when refused/not attempted.
    pub reason: Option<&'static str>,
    /// The fiat invoice the decision was about, when there was one.
    pub invoice_id: Option<Uuid>,
}

impl CreditReport {
    /// Nothing was attempted because the settlement is not confirmed. No fiat
    /// row is read in that case — `detected` is not money.
    pub fn not_attempted() -> Self {
        CreditReport {
            outcome: "not_attempted",
            reason: Some(CreditRefusal::NotConfirmed.as_str()),
            invoice_id: None,
        }
    }

    /// Build from a decision (no write happened yet).
    pub fn from_decision(decision: &CreditDecision) -> Self {
        let invoice_id = match decision {
            CreditDecision::Credit { invoice_id, .. }
            | CreditDecision::AlreadyPaid { invoice_id, .. } => Some(*invoice_id),
            CreditDecision::Refused(_) => None,
        };
        CreditReport {
            outcome: decision.as_str(),
            reason: decision.refusal().map(|r| r.as_str()),
            invoice_id,
        }
    }

    /// JSON shape returned alongside the settlement outcome.
    pub fn to_json(&self) -> Value {
        json!({
            "outcome": self.outcome,
            "reason": self.reason,
            "invoice_id": self.invoice_id.map(|i| i.to_string()),
        })
    }
}

/// Read the immutable quote facts off a `crypto_invoices` row.
pub fn quote_link_from_row(row: &sqlx::postgres::PgRow) -> Result<QuoteLink, String> {
    let org: Uuid = row
        .try_get("organization_id")
        .map_err(|e| format!("organization_id: {e}"))?;
    let invoice_id: Option<Uuid> = row
        .try_get("invoice_id")
        .map_err(|e| format!("invoice_id: {e}"))?;
    let rate_micros: Option<i64> = row
        .try_get("rate_micros")
        .map_err(|e| format!("rate_micros: {e}"))?;
    let rate_source: Option<String> = row
        .try_get("rate_source")
        .map_err(|e| format!("rate_source: {e}"))?;
    let decimals: i32 = row
        .try_get("decimals")
        .map_err(|e| format!("decimals: {e}"))?;
    let rate_micros = match rate_micros {
        None => None,
        Some(v) => Some(u64::try_from(v).map_err(|_| "rate_micros must be positive".to_string())?),
    };
    let decimals = u8::try_from(decimals).map_err(|_| "decimals out of range".to_string())?;
    Ok(QuoteLink {
        organization_id: OrganizationId(org),
        invoice_id,
        rate_micros,
        rate_source,
        decimals,
    })
}

/// Assemble a fiat [`Invoice`] from its columns. Only the fields the credit
/// decision reads are populated; the rest keep their `Invoice::new` defaults.
///
/// Split out from the row reader so the parsing rules are testable without a
/// database.
pub fn fiat_from_fields(f: FiatFields) -> Result<Invoice, String> {
    let provider = BillingProviderKind::parse(&f.provider)
        .ok_or_else(|| format!("unknown invoice provider {:?}", f.provider))?;
    let status = InvoiceStatus::parse(&f.status)
        .ok_or_else(|| format!("unknown invoice status {:?}", f.status))?;
    let mut inv = Invoice::new(
        OrganizationId(f.organization_id),
        provider,
        f.amount_cents,
        &f.currency,
        Utc::now(),
    );
    inv.id = InvoiceId(f.id);
    inv.status = status;
    inv.amount_paid_cents = f.amount_paid_cents;
    inv.amount_due_cents = f.amount_due_cents;
    Ok(inv)
}

/// The `invoices` columns the credit decision reads. A struct rather than eight
/// positional arguments so a caller cannot swap two `i64` amounts silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiatFields {
    /// Invoice primary key.
    pub id: Uuid,
    /// Owning tenant, taken from the ROW (never the caller's claim).
    pub organization_id: Uuid,
    /// Billing provider label.
    pub provider: String,
    /// Invoice status label.
    pub status: String,
    /// Full total in cents.
    pub amount_cents: i64,
    /// Already-paid cents.
    pub amount_paid_cents: i64,
    /// Remaining due cents.
    pub amount_due_cents: i64,
    /// Three-letter currency code.
    pub currency: String,
}

const FIAT_COLS: &str = "id, organization_id, provider, status, amount_cents, \
     amount_paid_cents, amount_due_cents, currency";

async fn fetch_fiat(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    invoice_id: Uuid,
) -> Result<Option<Invoice>, String> {
    let row = sqlx::query(&format!(
        "SELECT {FIAT_COLS} FROM invoices WHERE id=$1 AND organization_id=$2"
    ))
    .bind(invoice_id)
    .bind(org)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| format!("fiat fetch failed: {e}"))?;
    let Some(row) = row else { return Ok(None) };
    let id: Uuid = row.try_get("id").map_err(|e| format!("id: {e}"))?;
    let o: Uuid = row
        .try_get("organization_id")
        .map_err(|e| format!("organization_id: {e}"))?;
    let provider: String = row
        .try_get("provider")
        .map_err(|e| format!("provider: {e}"))?;
    let status: String = row.try_get("status").map_err(|e| format!("status: {e}"))?;
    let amount_cents: i64 = row
        .try_get("amount_cents")
        .map_err(|e| format!("amount_cents: {e}"))?;
    let amount_paid_cents: i64 = row
        .try_get("amount_paid_cents")
        .map_err(|e| format!("amount_paid_cents: {e}"))?;
    let amount_due_cents: i64 = row
        .try_get("amount_due_cents")
        .map_err(|e| format!("amount_due_cents: {e}"))?;
    let currency: String = row
        .try_get("currency")
        .map_err(|e| format!("currency: {e}"))?;
    fiat_from_fields(FiatFields {
        id,
        // The ROW's tenant column, never the caller's claim.
        organization_id: o,
        provider,
        status,
        amount_cents,
        amount_paid_cents,
        amount_due_cents,
        currency,
    })
    .map(Some)
}

/// Refuse a checkout whose link and quoted amount disagree.
///
/// `Ok(())` when there is no link (a standalone crypto invoice is legitimate —
/// it simply cannot credit anything later).
pub async fn check_checkout_link(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    invoice_id: Option<Uuid>,
    amount_cents: u64,
) -> Result<(), CreditRefusal> {
    let Some(invoice_id) = invoice_id else {
        return Ok(());
    };
    let fiat = fetch_fiat(tx, org, invoice_id)
        .await
        .map_err(|_| CreditRefusal::NoLinkedInvoice)?;
    let Some(fiat) = fiat else {
        return Err(CreditRefusal::NoLinkedInvoice);
    };
    if fiat.organization_id.as_uuid() != org {
        return Err(CreditRefusal::OrganizationMismatch);
    }
    if fiat.provider != BillingProviderKind::Crypto {
        return Err(CreditRefusal::ProviderMismatch);
    }
    if fiat.amount_paid_cents != 0 {
        return Err(CreditRefusal::PartialPaymentPresent);
    }
    if fiat.amount_cents <= 0 {
        return Err(CreditRefusal::FiatAmountInvalid);
    }
    if fiat.amount_cents as u64 != amount_cents {
        return Err(CreditRefusal::AmountMismatch);
    }
    if fiat.status == InvoiceStatus::Paid {
        // Already settled: a second checkout would collect money twice.
        return Err(CreditRefusal::NotCollectible);
    }
    if !fiat.can_transition_to(InvoiceStatus::Paid) {
        return Err(CreditRefusal::NotCollectible);
    }
    Ok(())
}

/// Decide and apply the credit for a settlement, on the caller's transaction.
///
/// A refusal leaves the fiat row untouched and is reported, not raised: the
/// chain observation is a fact and must still be recorded. A database error is
/// returned so the caller rolls back the whole observation — never commit
/// "confirmed" while the credit silently failed.
pub async fn credit_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    crypto_row: &sqlx::postgres::PgRow,
    settlement: &CryptoInvoice,
) -> Result<CreditReport, String> {
    if settlement.status != CryptoInvoiceStatus::Confirmed {
        return Ok(CreditReport::not_attempted());
    }
    let link = quote_link_from_row(crypto_row)?;
    let fiat = match link.invoice_id {
        Some(id) => fetch_fiat(tx, org, id).await?,
        None => None,
    };
    let decision = decide_credit(&link, settlement, fiat.as_ref());
    let report = CreditReport::from_decision(&decision);
    let CreditDecision::Credit {
        invoice_id,
        paid_at,
        amount_paid_cents,
        ..
    } = &decision
    else {
        return Ok(report);
    };
    let Some(next) = fiat.as_ref().and_then(|f| apply_credit(f, &decision)) else {
        return Ok(report);
    };
    // Compare-and-set: a concurrent credit that already paid this invoice
    // makes the UPDATE match zero rows, which we report as `already_paid`.
    let updated = sqlx::query(
        "UPDATE invoices SET status='paid', amount_paid_cents=$3, amount_due_cents=0, \
         paid_at=$4, updated_at=$4 \
         WHERE id=$1 AND organization_id=$2 AND status <> 'paid' AND amount_paid_cents=0",
    )
    .bind(invoice_id)
    .bind(org)
    .bind(amount_paid_cents)
    .bind::<DateTime<Utc>>(*paid_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| format!("credit update failed: {e}"))?;
    if updated.rows_affected() == 0 {
        return Ok(CreditReport {
            outcome: "already_paid",
            reason: None,
            invoice_id: Some(*invoice_id),
        });
    }
    debug_assert_eq!(next.status, InvoiceStatus::Paid);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(
        id: Uuid,
        org: Uuid,
        provider: &str,
        status: &str,
        cents: i64,
        paid: i64,
        due: i64,
    ) -> FiatFields {
        FiatFields {
            id,
            organization_id: org,
            provider: provider.into(),
            status: status.into(),
            amount_cents: cents,
            amount_paid_cents: paid,
            amount_due_cents: due,
            currency: "usd".into(),
        }
    }

    #[test]
    fn a_not_confirmed_settlement_reports_not_attempted() {
        let r = CreditReport::not_attempted();
        assert_eq!(r.outcome, "not_attempted");
        assert_eq!(r.reason, Some("not_confirmed"));
        assert!(r.invoice_id.is_none());
        let j = r.to_json();
        assert_eq!(j["outcome"], json!("not_attempted"));
        assert_eq!(j["reason"], json!("not_confirmed"));
        assert!(j["invoice_id"].is_null());
    }

    #[test]
    fn a_refusal_report_carries_the_machine_readable_reason_and_no_invoice() {
        let d = CreditDecision::Refused(CreditRefusal::AmountMismatch);
        let r = CreditReport::from_decision(&d);
        assert_eq!(r.outcome, "refused");
        assert_eq!(r.reason, Some("amount_mismatch"));
        assert!(
            r.invoice_id.is_none(),
            "a refusal must not name an invoice it did not touch"
        );
        assert_eq!(r.to_json()["reason"], json!("amount_mismatch"));
    }

    #[test]
    fn a_credit_report_names_the_invoice_and_has_no_reason() {
        let id = Uuid::new_v4();
        let d = CreditDecision::Credit {
            invoice_id: id,
            paid_at: Utc::now(),
            amount_paid_cents: 2_500,
            tx_signature: "sig".into(),
        };
        let r = CreditReport::from_decision(&d);
        assert_eq!(r.outcome, "credited");
        assert!(r.reason.is_none());
        assert_eq!(r.invoice_id, Some(id));
        assert_eq!(r.to_json()["invoice_id"], json!(id.to_string()));
    }

    #[test]
    fn an_already_paid_report_is_distinct_from_a_credit() {
        let id = Uuid::new_v4();
        let d = CreditDecision::AlreadyPaid {
            invoice_id: id,
            tx_signature: "sig".into(),
        };
        let r = CreditReport::from_decision(&d);
        assert_eq!(r.outcome, "already_paid");
        assert!(r.reason.is_none());
        assert_eq!(r.invoice_id, Some(id));
    }

    #[test]
    fn fiat_parsing_rejects_unknown_provider_and_status() {
        let id = Uuid::new_v4();
        let o = Uuid::new_v4();
        assert!(fiat_from_fields(fields(id, o, "telepathy", "open", 100, 0, 100)).is_err());
        assert!(fiat_from_fields(fields(id, o, "crypto", "settled", 100, 0, 100)).is_err());
    }

    #[test]
    fn fiat_parsing_keeps_the_row_identity_and_amounts() {
        let id = Uuid::new_v4();
        let o = Uuid::new_v4();
        let inv =
            fiat_from_fields(fields(id, o, "crypto", "open", 2_500, 0, 2_500)).expect("parses");
        assert_eq!(inv.id.as_uuid(), id, "the row's id, not a fresh one");
        assert_eq!(inv.organization_id.as_uuid(), o);
        assert_eq!(inv.provider, BillingProviderKind::Crypto);
        assert_eq!(inv.status, InvoiceStatus::Open);
        assert_eq!(inv.amount_cents, 2_500);
        assert_eq!(inv.amount_due_cents, 2_500);
        assert_eq!(inv.amount_paid_cents, 0);
    }

    #[test]
    fn a_stripe_row_parses_but_the_decision_refuses_it() {
        // Parsing is not authorization: the pure decision still refuses a
        // non-crypto provider, so a mis-typed row cannot be credited.
        let id = Uuid::new_v4();
        let o = Uuid::new_v4();
        let inv = fiat_from_fields(fields(id, o, "stripe", "open", 100, 0, 100)).expect("parses");
        assert_eq!(inv.provider, BillingProviderKind::Stripe);
        let link = QuoteLink {
            organization_id: OrganizationId(o),
            invoice_id: Some(id),
            rate_micros: Some(1_000_000),
            rate_source: Some("fixture".into()),
            decimals: 6,
        };
        let raw = bot_core::billing::crypto::quote_amount_raw(100, 1_000_000, 6).unwrap();
        let mut s =
            CryptoInvoice::new("r", raw, 1, Utc::now() + chrono::Duration::hours(1)).unwrap();
        s.apply_observation(
            &bot_core::billing::crypto::ChainObservation {
                tx_signature: "sig".into(),
                amount_received_raw: raw,
                confirmations: 1,
                observed_at: Utc::now(),
            },
            Utc::now(),
        )
        .unwrap();
        assert_eq!(
            decide_credit(&link, &s, Some(&inv)).refusal(),
            Some(CreditRefusal::ProviderMismatch)
        );
    }
}

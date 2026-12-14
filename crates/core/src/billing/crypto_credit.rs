//! Confirmed crypto settlement → fiat invoice credit (Part A batch 17).
//!
//! Batch 9 shipped the crypto settlement domain and stopped deliberately at
//! `Confirmed`: "the invoice / entitlement credit is a downstream step". This
//! module is that step, as a **pure decision** so every refusal is testable
//! without a database or a chain.
//!
//! # Why a decision and not just `status = Paid`
//!
//! `POST /crypto/checkout` accepts a caller-supplied `invoice_id` link and a
//! caller-supplied `amount_cents`. Nothing tied the two together: a caller could
//! quote **1 cent**, link a **1000-dollar** invoice, pay the cent on-chain and
//! have the large invoice marked paid. The credit step therefore RE-DERIVES the
//! expected raw amount from the linked invoice's own cents at the frozen rate
//! and refuses on any disagreement. The link is a claim, never an authority.
//!
//! # Rules
//!
//! * Only `Confirmed` credits. `Detected` is not money: depth was not reached.
//!   `Underpaid`/`Overpaid`/`Expired`/`Canceled` never credit.
//! * No link ⇒ refuse. The payer's reference identifies a crypto invoice, not
//!   which fiat invoice to mark paid; guessing is not allowed.
//! * The frozen rate AND its provenance must be present, otherwise parity
//!   cannot be checked and the credit is refused.
//! * Organization, provider and collectibility must agree.
//! * A partially paid fiat invoice is refused: the quote covered the whole
//!   total, so crediting it would over-credit. Manual review, not arithmetic.
//! * Re-crediting an already-paid invoice is an idempotent no-op, never a second
//!   payment.
//!
//! # What this does NOT do
//!
//! It does not touch entitlements, subscriptions, dunning, revenue recognition
//! or refunds, and it does not read a chain. Currency parity is NOT claimed:
//! `crypto_invoices` stores no quote currency, so the check is amount parity
//! against the linked invoice's cents at the frozen rate (see
//! `docs/CRYPTO-CREDIT-WIRING.md`).

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::crypto::{quote_amount_raw, CryptoInvoice, CryptoInvoiceStatus};
use super::invoice::{Invoice, InvoiceStatus};
use super::provider::BillingProviderKind;
use crate::tenant::OrganizationId;

/// Why a confirmed settlement was NOT credited. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditRefusal {
    /// Crypto status is not `confirmed` (detected is not money).
    NotConfirmed,
    /// No fiat invoice is linked — nothing may be guessed.
    NoLinkedInvoice,
    /// The linked invoice belongs to another organization.
    OrganizationMismatch,
    /// The linked invoice is not a crypto-provider invoice.
    ProviderMismatch,
    /// The fiat invoice cannot be paid from its current state.
    NotCollectible,
    /// The fiat invoice already carries a partial payment.
    PartialPaymentPresent,
    /// The frozen rate is missing/zero, so parity cannot be verified.
    RateMissing,
    /// The frozen rate has no provenance.
    RateProvenanceMissing,
    /// The linked invoice's cents are not a positive amount.
    FiatAmountInvalid,
    /// Re-deriving the quote failed (bad decimals / overflow / zero).
    QuoteUnverifiable,
    /// The re-derived raw amount disagrees with the quoted one.
    AmountMismatch,
    /// A confirmed row without a signature or credit time is not proof.
    ConfirmationProofMissing,
}

impl CreditRefusal {
    /// Stable machine-readable label (audit + API + metrics).
    pub fn as_str(&self) -> &'static str {
        match self {
            CreditRefusal::NotConfirmed => "not_confirmed",
            CreditRefusal::NoLinkedInvoice => "no_linked_invoice",
            CreditRefusal::OrganizationMismatch => "organization_mismatch",
            CreditRefusal::ProviderMismatch => "provider_mismatch",
            CreditRefusal::NotCollectible => "not_collectible",
            CreditRefusal::PartialPaymentPresent => "partial_payment_present",
            CreditRefusal::RateMissing => "rate_missing",
            CreditRefusal::RateProvenanceMissing => "rate_provenance_missing",
            CreditRefusal::FiatAmountInvalid => "fiat_amount_invalid",
            CreditRefusal::QuoteUnverifiable => "quote_unverifiable",
            CreditRefusal::AmountMismatch => "amount_mismatch",
            CreditRefusal::ConfirmationProofMissing => "confirmation_proof_missing",
        }
    }
}

/// The frozen terms under which a crypto invoice was quoted against a fiat one.
///
/// These are the `crypto_invoices` columns that survive the quote: the link, the
/// rate, its provenance and the asset decimals. Kept separate from
/// [`CryptoInvoice`] because that struct is the mutable settlement state, while
/// these are immutable quote facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuoteLink {
    /// Tenant that owns the crypto invoice.
    pub organization_id: OrganizationId,
    /// Caller-supplied fiat invoice link (`crypto_invoices.invoice_id`).
    pub invoice_id: Option<Uuid>,
    /// Frozen rate: fiat cents per whole asset ×1e6 (`None` = never quoted).
    pub rate_micros: Option<u64>,
    /// Provenance of that rate (`None`/blank = unproven).
    pub rate_source: Option<String>,
    /// Asset decimals used by the quote.
    pub decimals: u8,
}

/// What the credit step decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreditDecision {
    /// Mark the fiat invoice paid with these exact values.
    Credit {
        /// The linked fiat invoice.
        invoice_id: Uuid,
        /// Credit time — the settlement's `confirmed_at`, never "now".
        paid_at: DateTime<Utc>,
        /// Full total, in cents.
        amount_paid_cents: i64,
        /// Chain transaction that settled it.
        tx_signature: String,
    },
    /// Already paid by an earlier credit: do nothing, report honestly.
    AlreadyPaid {
        /// The linked fiat invoice.
        invoice_id: Uuid,
        /// Chain transaction recorded on the settlement.
        tx_signature: String,
    },
    /// Refused; the fiat invoice must not be touched.
    Refused(CreditRefusal),
}

impl CreditDecision {
    /// Whether this decision writes to the fiat invoice.
    pub fn writes(&self) -> bool {
        matches!(self, CreditDecision::Credit { .. })
    }

    /// Stable outcome label for the API/audit.
    pub fn as_str(&self) -> &'static str {
        match self {
            CreditDecision::Credit { .. } => "credited",
            CreditDecision::AlreadyPaid { .. } => "already_paid",
            CreditDecision::Refused(_) => "refused",
        }
    }

    /// Refusal reason, when refused.
    pub fn refusal(&self) -> Option<CreditRefusal> {
        match self {
            CreditDecision::Refused(r) => Some(*r),
            _ => None,
        }
    }
}

/// Decide whether a confirmed crypto settlement may credit its linked invoice.
///
/// Safety checks run BEFORE the idempotency short-circuit: an already-paid
/// invoice whose link no longer agrees is a data problem worth reporting, not a
/// benign "already paid".
pub fn decide_credit(
    link: &QuoteLink,
    settlement: &CryptoInvoice,
    fiat: Option<&Invoice>,
) -> CreditDecision {
    if settlement.status != CryptoInvoiceStatus::Confirmed {
        return CreditDecision::Refused(CreditRefusal::NotConfirmed);
    }
    // A confirmed row must name its transaction and credit time. 0086 CHECKs
    // this too; refusing here means a hand-edited row cannot credit either.
    let (Some(tx_signature), Some(paid_at)) =
        (settlement.tx_signature.as_ref(), settlement.confirmed_at)
    else {
        return CreditDecision::Refused(CreditRefusal::ConfirmationProofMissing);
    };
    let Some(invoice_id) = link.invoice_id else {
        return CreditDecision::Refused(CreditRefusal::NoLinkedInvoice);
    };
    let Some(fiat) = fiat else {
        // The link points at a row this tenant cannot see (RLS) or that no
        // longer exists. Either way there is nothing to credit.
        return CreditDecision::Refused(CreditRefusal::NoLinkedInvoice);
    };
    if fiat.id.as_uuid() != invoice_id {
        return CreditDecision::Refused(CreditRefusal::NoLinkedInvoice);
    }
    if fiat.organization_id != link.organization_id {
        return CreditDecision::Refused(CreditRefusal::OrganizationMismatch);
    }
    if fiat.provider != BillingProviderKind::Crypto {
        return CreditDecision::Refused(CreditRefusal::ProviderMismatch);
    }
    if fiat.amount_cents <= 0 {
        return CreditDecision::Refused(CreditRefusal::FiatAmountInvalid);
    }
    let Some(rate_micros) = link.rate_micros.filter(|r| *r > 0) else {
        return CreditDecision::Refused(CreditRefusal::RateMissing);
    };
    if link
        .rate_source
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        return CreditDecision::Refused(CreditRefusal::RateProvenanceMissing);
    }
    // The heart of the check: re-derive the expected transfer from the FIAT
    // invoice's own cents at the frozen rate. A caller who quoted a smaller
    // amount than the invoice they linked cannot pass this.
    let expected_raw = match quote_amount_raw(fiat.amount_cents as u64, rate_micros, link.decimals)
    {
        Ok(v) => v,
        Err(_) => return CreditDecision::Refused(CreditRefusal::QuoteUnverifiable),
    };
    if expected_raw != settlement.amount_raw {
        return CreditDecision::Refused(CreditRefusal::AmountMismatch);
    }
    if settlement.amount_received_raw < settlement.amount_raw {
        // Defensive: `Confirmed` already implies this, but a row edited outside
        // the state machine must not credit.
        return CreditDecision::Refused(CreditRefusal::NotConfirmed);
    }
    // Idempotency comes AFTER every safety check above, but BEFORE the
    // partial-payment refusal: a fully paid invoice has a non-zero
    // `amount_paid_cents` too, and must report `already_paid`, not
    // `partial_payment_present`.
    if fiat.status == InvoiceStatus::Paid {
        return CreditDecision::AlreadyPaid {
            invoice_id,
            tx_signature: tx_signature.clone(),
        };
    }
    if fiat.amount_paid_cents != 0 {
        return CreditDecision::Refused(CreditRefusal::PartialPaymentPresent);
    }
    if !fiat.can_transition_to(InvoiceStatus::Paid) {
        return CreditDecision::Refused(CreditRefusal::NotCollectible);
    }
    CreditDecision::Credit {
        invoice_id,
        paid_at,
        amount_paid_cents: fiat.amount_cents,
        tx_signature: tx_signature.clone(),
    }
}

/// Apply a [`CreditDecision::Credit`] to a copy of the invoice.
///
/// Returns `None` for `AlreadyPaid`/`Refused` — the caller must not write in
/// those cases. Kept separate from `decide_credit` so the decision can be
/// logged/audited even when nothing is written.
pub fn apply_credit(fiat: &Invoice, decision: &CreditDecision) -> Option<Invoice> {
    let CreditDecision::Credit {
        invoice_id,
        paid_at,
        amount_paid_cents,
        ..
    } = decision
    else {
        return None;
    };
    if fiat.id.as_uuid() != *invoice_id {
        return None;
    }
    let mut next = fiat.clone();
    next.status = InvoiceStatus::Paid;
    next.amount_paid_cents = *amount_paid_cents;
    next.amount_due_cents = 0;
    next.paid_at = Some(*paid_at);
    next.updated_at = *paid_at;
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::billing::crypto::ChainObservation;

    const RATE: u64 = 1_000_000; // 1 whole asset = 100 cents ($1.00)
    const DECIMALS: u8 = 6;

    fn org() -> OrganizationId {
        OrganizationId::new()
    }

    fn fiat_invoice(organization_id: OrganizationId, cents: i64) -> Invoice {
        let mut inv = Invoice::new(
            organization_id,
            BillingProviderKind::Crypto,
            cents,
            "usd",
            Utc::now(),
        );
        inv.status = InvoiceStatus::Open;
        inv
    }

    fn link_for(organization_id: OrganizationId, fiat: &Invoice) -> QuoteLink {
        QuoteLink {
            organization_id,
            invoice_id: Some(fiat.id.as_uuid()),
            rate_micros: Some(RATE),
            rate_source: Some("fixture:usdc=1.00".into()),
            decimals: DECIMALS,
        }
    }

    /// A settlement quoted for exactly `cents`, confirmed on-chain.
    fn confirmed_for(cents: u64) -> CryptoInvoice {
        let raw = quote_amount_raw(cents, RATE, DECIMALS).expect("quotes");
        let mut s = CryptoInvoice::new(
            "crypto-ref",
            raw,
            2,
            Utc::now() + chrono::Duration::hours(1),
        )
        .expect("new settlement");
        let obs = ChainObservation {
            tx_signature: "sig-1".into(),
            amount_received_raw: raw,
            confirmations: 2,
            observed_at: Utc::now(),
        };
        s.apply_observation(&obs, Utc::now()).expect("confirms");
        assert_eq!(s.status, CryptoInvoiceStatus::Confirmed);
        s
    }

    #[test]
    fn a_confirmed_matching_settlement_credits_the_full_total() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500); // $25.00
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        let d = decide_credit(&link, &s, Some(&fiat));
        assert!(d.writes(), "got {d:?}");
        assert_eq!(d.as_str(), "credited");
        let CreditDecision::Credit {
            amount_paid_cents,
            paid_at,
            tx_signature,
            invoice_id,
        } = d
        else {
            panic!("expected credit");
        };
        assert_eq!(amount_paid_cents, 2_500);
        assert_eq!(invoice_id, fiat.id.as_uuid());
        assert_eq!(tx_signature, "sig-1");
        assert_eq!(
            Some(paid_at),
            s.confirmed_at,
            "credit time is the settlement's confirmation, not now"
        );
        let next = apply_credit(&fiat, &decide_credit(&link, &s, Some(&fiat))).expect("applies");
        assert_eq!(next.status, InvoiceStatus::Paid);
        assert_eq!(next.amount_paid_cents, 2_500);
        assert_eq!(next.amount_due_cents, 0);
        assert_eq!(next.paid_at, s.confirmed_at);
    }

    #[test]
    fn a_cheap_quote_linked_to_an_expensive_invoice_is_refused() {
        // THE hole this batch closes: quote 1 cent, link a $1000 invoice.
        let o = org();
        let fiat = fiat_invoice(o, 100_000);
        let link = link_for(o, &fiat);
        let s = confirmed_for(1);
        let d = decide_credit(&link, &s, Some(&fiat));
        assert_eq!(d.refusal(), Some(CreditRefusal::AmountMismatch));
        assert!(!d.writes());
        assert!(apply_credit(&fiat, &d).is_none(), "nothing may be written");
    }

    #[test]
    fn an_expensive_quote_linked_to_a_cheap_invoice_is_also_refused() {
        let o = org();
        let fiat = fiat_invoice(o, 100);
        let link = link_for(o, &fiat);
        let s = confirmed_for(5_000);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::AmountMismatch)
        );
    }

    #[test]
    fn detected_is_not_money() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let raw = quote_amount_raw(2_500, RATE, DECIMALS).unwrap();
        let mut s =
            CryptoInvoice::new("r", raw, 5, Utc::now() + chrono::Duration::hours(1)).unwrap();
        s.apply_observation(
            &ChainObservation {
                tx_signature: "sig-d".into(),
                amount_received_raw: raw,
                confirmations: 1, // below the required 5
                observed_at: Utc::now(),
            },
            Utc::now(),
        )
        .unwrap();
        assert_eq!(s.status, CryptoInvoiceStatus::Detected);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::NotConfirmed)
        );
    }

    #[test]
    fn underpaid_overpaid_expired_and_canceled_never_credit() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let raw = quote_amount_raw(2_500, RATE, DECIMALS).unwrap();
        let ttl = Utc::now() + chrono::Duration::hours(1);

        let mut under = CryptoInvoice::new("u", raw, 2, ttl).unwrap();
        under
            .apply_observation(
                &ChainObservation {
                    tx_signature: "s-u".into(),
                    amount_received_raw: raw - 1,
                    confirmations: 9,
                    observed_at: Utc::now(),
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!(under.status, CryptoInvoiceStatus::Underpaid);

        let mut over = CryptoInvoice::new("o", raw, 2, ttl).unwrap();
        over.apply_observation(
            &ChainObservation {
                tx_signature: "s-o".into(),
                amount_received_raw: raw + 1,
                confirmations: 9,
                observed_at: Utc::now(),
            },
            Utc::now(),
        )
        .unwrap();
        assert_eq!(over.status, CryptoInvoiceStatus::Overpaid);

        let mut expired = CryptoInvoice::new("e", raw, 2, ttl).unwrap();
        assert!(expired.expire(ttl + chrono::Duration::seconds(1)));

        let mut canceled = CryptoInvoice::new("c", raw, 2, ttl).unwrap();
        assert!(canceled.cancel());

        for s in [under, over, expired, canceled] {
            let d = decide_credit(&link, &s, Some(&fiat));
            assert_eq!(d.refusal(), Some(CreditRefusal::NotConfirmed), "{s:?}");
            assert!(!d.writes());
        }
    }

    #[test]
    fn no_link_means_no_credit() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let mut link = link_for(o, &fiat);
        link.invoice_id = None;
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::NoLinkedInvoice)
        );
    }

    #[test]
    fn an_invisible_or_different_invoice_is_refused() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        // RLS hid the row.
        assert_eq!(
            decide_credit(&link, &s, None).refusal(),
            Some(CreditRefusal::NoLinkedInvoice)
        );
        // A different row was handed back than the one linked.
        let other = fiat_invoice(o, 2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&other)).refusal(),
            Some(CreditRefusal::NoLinkedInvoice)
        );
    }

    #[test]
    fn a_cross_tenant_invoice_is_refused() {
        let o = org();
        let mut fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        fiat.organization_id = org(); // someone else's invoice
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::OrganizationMismatch)
        );
    }

    #[test]
    fn a_non_crypto_invoice_is_refused() {
        let o = org();
        let mut fiat = fiat_invoice(o, 2_500);
        fiat.provider = BillingProviderKind::Stripe;
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::ProviderMismatch),
            "a Stripe invoice is not settled by a chain transfer"
        );
    }

    #[test]
    fn a_partially_paid_invoice_is_refused_not_topped_up() {
        let o = org();
        let mut fiat = fiat_invoice(o, 2_500);
        fiat.amount_paid_cents = 500;
        fiat.amount_due_cents = 2_000;
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::PartialPaymentPresent)
        );
    }

    #[test]
    fn void_uncollectible_refunded_and_draft_states_are_handled_honestly() {
        let o = org();
        let s = confirmed_for(2_500);
        for status in [
            InvoiceStatus::Void,
            InvoiceStatus::Uncollectible,
            InvoiceStatus::Refunded,
        ] {
            let mut fiat = fiat_invoice(o, 2_500);
            fiat.status = status;
            let link = link_for(o, &fiat);
            assert_eq!(
                decide_credit(&link, &s, Some(&fiat)).refusal(),
                Some(CreditRefusal::NotCollectible),
                "{status:?}"
            );
        }
        // Draft → Paid is a legal manual transition, so a draft crypto invoice
        // may be credited; it is not silently rejected.
        let mut draft = fiat_invoice(o, 2_500);
        draft.status = InvoiceStatus::Draft;
        let link = link_for(o, &draft);
        assert!(decide_credit(&link, &s, Some(&draft)).writes());
    }

    #[test]
    fn re_crediting_is_an_idempotent_no_op() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        let first = decide_credit(&link, &s, Some(&fiat));
        let paid = apply_credit(&fiat, &first).expect("first credit applies");
        let second = decide_credit(&link, &s, Some(&paid));
        assert_eq!(second.as_str(), "already_paid");
        assert!(!second.writes());
        assert!(apply_credit(&paid, &second).is_none());
        assert_eq!(paid.amount_paid_cents, 2_500, "no second payment");
    }

    #[test]
    fn safety_checks_run_before_the_already_paid_shortcut() {
        // An already-paid invoice whose link no longer agrees is a data
        // problem, not a benign no-op.
        let o = org();
        let mut fiat = fiat_invoice(o, 2_500);
        fiat.status = InvoiceStatus::Paid;
        let link = link_for(o, &fiat);
        let cheap = confirmed_for(1);
        assert_eq!(
            decide_credit(&link, &cheap, Some(&fiat)).refusal(),
            Some(CreditRefusal::AmountMismatch)
        );
    }

    #[test]
    fn an_unpriced_or_unproven_quote_cannot_credit() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let s = confirmed_for(2_500);
        let mut no_rate = link_for(o, &fiat);
        no_rate.rate_micros = None;
        assert_eq!(
            decide_credit(&no_rate, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::RateMissing)
        );
        let mut zero_rate = link_for(o, &fiat);
        zero_rate.rate_micros = Some(0);
        assert_eq!(
            decide_credit(&zero_rate, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::RateMissing)
        );
        let mut no_prov = link_for(o, &fiat);
        no_prov.rate_source = Some("   ".into());
        assert_eq!(
            decide_credit(&no_prov, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::RateProvenanceMissing)
        );
        let mut none_prov = link_for(o, &fiat);
        none_prov.rate_source = None;
        assert_eq!(
            decide_credit(&none_prov, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::RateProvenanceMissing)
        );
    }

    #[test]
    fn bad_decimals_make_the_quote_unverifiable() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let mut link = link_for(o, &fiat);
        link.decimals = 19; // outside 0..=18
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::QuoteUnverifiable)
        );
    }

    #[test]
    fn a_non_positive_fiat_total_is_refused() {
        let o = org();
        let mut fiat = fiat_invoice(o, 2_500);
        fiat.amount_cents = 0;
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::FiatAmountInvalid)
        );
    }

    #[test]
    fn a_confirmed_row_without_proof_cannot_credit() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let mut s = confirmed_for(2_500);
        s.tx_signature = None; // hand-edited past the 0086 CHECK
        assert_eq!(
            decide_credit(&link, &s, Some(&fiat)).refusal(),
            Some(CreditRefusal::ConfirmationProofMissing)
        );
        let mut s2 = confirmed_for(2_500);
        s2.confirmed_at = None;
        assert_eq!(
            decide_credit(&link, &s2, Some(&fiat)).refusal(),
            Some(CreditRefusal::ConfirmationProofMissing)
        );
        let mut s3 = confirmed_for(2_500);
        s3.amount_received_raw = 0; // claims confirmed, received nothing
        assert_eq!(
            decide_credit(&link, &s3, Some(&fiat)).refusal(),
            Some(CreditRefusal::NotConfirmed)
        );
    }

    #[test]
    fn apply_credit_refuses_a_decision_for_a_different_invoice() {
        let o = org();
        let fiat = fiat_invoice(o, 2_500);
        let link = link_for(o, &fiat);
        let s = confirmed_for(2_500);
        let d = decide_credit(&link, &s, Some(&fiat));
        let other = fiat_invoice(o, 2_500);
        assert!(
            apply_credit(&other, &d).is_none(),
            "a decision may only be applied to the invoice it was made for"
        );
    }

    #[test]
    fn every_refusal_has_a_distinct_stable_label() {
        let all = [
            CreditRefusal::NotConfirmed,
            CreditRefusal::NoLinkedInvoice,
            CreditRefusal::OrganizationMismatch,
            CreditRefusal::ProviderMismatch,
            CreditRefusal::NotCollectible,
            CreditRefusal::PartialPaymentPresent,
            CreditRefusal::RateMissing,
            CreditRefusal::RateProvenanceMissing,
            CreditRefusal::FiatAmountInvalid,
            CreditRefusal::QuoteUnverifiable,
            CreditRefusal::AmountMismatch,
            CreditRefusal::ConfirmationProofMissing,
        ];
        let mut labels: Vec<&str> = all.iter().map(|r| r.as_str()).collect();
        let n = labels.len();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), n, "labels must be unique");
        for l in labels {
            assert!(
                l.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "machine-readable: {l}"
            );
        }
    }
}

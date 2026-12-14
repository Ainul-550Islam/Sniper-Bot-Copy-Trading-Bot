# Confirmed crypto settlement → fiat invoice credit (Part A batch 17)

Batch 9 shipped the crypto settlement domain and stopped deliberately at
`Confirmed`: its module doc says "the invoice / entitlement credit is a
downstream step". This batch is that step — and it closes a hole that the step
would otherwise have opened.

---

## 1. The hole

`POST /api/saas/crypto/checkout` accepts **two caller-supplied values**:

* `invoice_id` — which fiat invoice this payment is for (`crypto_invoices.invoice_id`)
* `amount_cents` — what to quote

Nothing tied them together. A caller could quote **1 cent**, link a
**1000-dollar** invoice, pay the cent on-chain, reach `Confirmed`, and have the
large invoice marked paid. The link was a claim treated as an authority.

Two guards now exist, at both ends:

1. **Checkout** (`check_checkout_link`) refuses before any row is written when
   the linked invoice's own `amount_cents` differs from the quoted amount, or the
   invoice is another tenant's, not a crypto-provider invoice, already paid,
   partially paid, or not collectible. Response: `409 invoice_link_refused` with
   a machine-readable reason.
2. **Credit** (`decide_credit`) re-derives the expected transfer from the fiat
   invoice's cents at the **frozen** rate and refuses on any disagreement — so
   even a row forced past the checkout guard cannot credit.

## 2. The decision (pure, in `bot_core::billing::crypto_credit`)

`decide_credit(link, settlement, fiat) -> CreditDecision` where the decision is
`Credit { invoice_id, paid_at, amount_paid_cents, tx_signature }`,
`AlreadyPaid { .. }`, or `Refused(reason)`.

Order matters, and is deliberate:

| # | Check | Refusal |
|---|---|---|
| 1 | status is `Confirmed` | `not_confirmed` |
| 2 | `tx_signature` **and** `confirmed_at` present | `confirmation_proof_missing` |
| 3 | link exists, row visible, ids agree | `no_linked_invoice` |
| 4 | same organization | `organization_mismatch` |
| 5 | fiat provider is `Crypto` | `provider_mismatch` |
| 6 | fiat total > 0 | `fiat_amount_invalid` |
| 7 | frozen rate present and > 0 | `rate_missing` |
| 8 | rate provenance non-blank | `rate_provenance_missing` |
| 9 | quote re-derivable (decimals/overflow) | `quote_unverifiable` |
| 10 | **re-derived raw == quoted raw** | `amount_mismatch` |
| 11 | received ≥ expected | `not_confirmed` |
| 12 | already `Paid` ⇒ **idempotent no-op** | — (`already_paid`) |
| 13 | no partial payment | `partial_payment_present` |
| 14 | `Paid` reachable from current status | `not_collectible` |

Two ordering points are load-bearing:

* **Safety before idempotency.** An already-paid invoice whose link no longer
  agrees is a data problem, reported as `amount_mismatch`, not a benign
  "already paid".
* **Idempotency before the partial-payment refusal.** A fully paid invoice also
  has a non-zero `amount_paid_cents`; checking "partial" first would report
  `partial_payment_present` for a normal re-delivery. A unit test caught exactly
  this during the batch (see the evidence file).

Why refuse a partially paid invoice instead of topping it up: the quote covered
the **whole** total. Crediting it would over-credit. That is manual review, not
arithmetic.

`Draft → Paid` is a legal manual transition in this repo, so a draft crypto
invoice **is** creditable; `Void` / `Uncollectible` / `Refunded` are refused.

`paid_at` is the settlement's `confirmed_at`, never `Utc::now()` — the credit
time is a chain fact, not a processing timestamp.

## 3. The I/O (`server/src/saas/crypto_credit.rs`)

`credit_in_transaction` runs on the **caller's** `TenantScope` transaction, in
`observe_invoice`, between the settlement UPDATE and the COMMIT:

* Not confirmed ⇒ `not_attempted`, and **no fiat row is read**. `detected` is not
  money.
* Refused ⇒ reported, fiat row untouched. The observation is still a fact and is
  still recorded.
* Database error ⇒ propagated, so the whole observation rolls back. We never
  commit "confirmed" while its credit silently failed.
* Credit ⇒ a **compare-and-set** UPDATE:
  `WHERE id=$1 AND organization_id=$2 AND status <> 'paid' AND amount_paid_cents=0`.
  Two concurrent observations cannot both credit; the loser sees zero rows and
  reports `already_paid`.

The API response gains a `credit` object:

```json
{ "outcome": "confirmed",
  "invoice": { … },
  "credit": { "outcome": "credited", "reason": null, "invoice_id": "…" } }
```

`fiat_from_fields` is split out from the row reader so provider/status parsing is
testable without a database. Parsing is not authorization: a `stripe` row parses
fine and is then refused by the pure decision.

## 4. Tests

**19 pure tests** (`bot-core`) cover: exact credit and its values; the cheap-quote
hole in both directions; `detected` is not money; underpaid/overpaid/expired/
canceled never credit; no link; invisible/mismatched row; cross-tenant; non-crypto
provider; partial payment; void/uncollectible/refunded vs draft; idempotent
re-credit; safety-before-idempotency; unpriced/unproven quote; bad decimals;
non-positive total; proof-less confirmed rows; applying a decision to the wrong
invoice; label uniqueness.

**7 server tests** cover the report JSON shapes, `not_attempted`, refusal carrying
no invoice id, and the fiat field parser (including that a parsed Stripe row is
still refused).

**4 PostgreSQL cases** (`crates/server/tests/crypto_credit_pg.rs`) — gated on
`POSTGRES_URL`, `REQUIRE_POSTGRES=1` for a hard failure, `NOT_RUN` printed
otherwise: credit-once + compare-and-set idempotency, the cheap-quote hole,
underpaid, and RLS invisibility of another tenant's invoice.

## 5. Not claimed

* **No PostgreSQL run here.** All four PG cases are `NOT_RUN` in this
  environment; the atomicity and RLS claims are exercised only by the pure tests
  and the code path, not by a real database.
* **Currency parity is NOT verified.** `crypto_invoices` stores no quote
  currency, so the check is amount parity against the linked invoice's cents at
  the frozen rate. Two invoices with the same cents in different currencies
  would pass that check; the provider and tenant guards still apply. Storing the
  quote currency is a follow-up.
* **No chain read.** The observe endpoint remains owner-only and live-gated; this
  batch does not add a chain reader and does not make `Detected` creditable.
* **Nothing downstream of the invoice.** Entitlements, subscription activation,
  dunning cancellation, revenue recognition and refunds are untouched. A paid
  invoice is not an activated entitlement.
* **No refund/overpayment handling.** Overpaid settlements still go to manual
  review; nothing is returned to the payer.
* The credit is not an accounting entry: `payment_transactions` is not written,
  so there is no payment row reconciling the invoice to the chain transfer.

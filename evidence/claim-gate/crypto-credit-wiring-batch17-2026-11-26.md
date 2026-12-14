# Part A batch 17 — confirmed crypto settlement → fiat invoice credit (2026-11-26)

**Scope:** implement the credit step batch 9 deliberately left open, and close the
checkout-link hole it would otherwise have opened. No PostgreSQL run here; no
chain read; nothing downstream of the invoice moves.

---

## 1. The hole this batch had to close first

`POST /api/saas/crypto/checkout` accepted **two independent caller-supplied
values**: `invoice_id` (which fiat invoice) and `amount_cents` (what to quote).
Nothing tied them together. The attack is trivial:

1. quote **1 cent**, link a **1000-dollar** invoice;
2. pay the cent on-chain with the reference;
3. reach `Confirmed`;
4. the credit step marks the 1000-dollar invoice **paid**.

The link was a claim treated as an authority. Two guards now exist:

* **Checkout** — `check_checkout_link` refuses before any row is written when the
  linked invoice's own `amount_cents` differs from the quoted amount, or the row
  is another tenant's, not a crypto-provider invoice, already paid, partially
  paid, or not collectible. `409 invoice_link_refused` + machine-readable reason.
* **Credit** — `decide_credit` re-derives the expected raw transfer from the fiat
  invoice's cents at the **frozen** rate (`quote_amount_raw`) and refuses on any
  disagreement, so a row forced past the first guard still cannot credit.

## 2. The decision (pure)

`crates/core/src/billing/crypto_credit.rs`:
`decide_credit(link, settlement, fiat) -> CreditDecision`
(`Credit` / `AlreadyPaid` / `Refused`), plus `apply_credit` which returns `None`
for anything that must not write.

Order (load-bearing):

| # | Check | Refusal label |
|---|---|---|
| 1 | status `Confirmed` | `not_confirmed` |
| 2 | `tx_signature` **and** `confirmed_at` present | `confirmation_proof_missing` |
| 3 | link present, row visible, ids agree | `no_linked_invoice` |
| 4 | same organization | `organization_mismatch` |
| 5 | fiat provider is `Crypto` | `provider_mismatch` |
| 6 | fiat total > 0 | `fiat_amount_invalid` |
| 7 | frozen rate present and > 0 | `rate_missing` |
| 8 | rate provenance non-blank | `rate_provenance_missing` |
| 9 | quote re-derivable | `quote_unverifiable` |
| 10 | **re-derived raw == quoted raw** | `amount_mismatch` |
| 11 | received ≥ expected | `not_confirmed` |
| 12 | already `Paid` ⇒ idempotent | — (`already_paid`) |
| 13 | no partial payment | `partial_payment_present` |
| 14 | `Paid` reachable | `not_collectible` |

* **Safety before idempotency:** an already-paid invoice whose link no longer
  agrees reports `amount_mismatch`, not a benign "already paid".
* **Idempotency before the partial-payment refusal:** a fully paid invoice also
  has non-zero `amount_paid_cents`. Getting this wrong was a real bug during the
  batch (§6).
* A partially paid invoice is **refused**, not topped up: the quote covered the
  whole total, so crediting would over-credit. Manual review, not arithmetic.
* `Draft → Paid` is a legal transition here, so a draft crypto invoice is
  creditable; `Void`/`Uncollectible`/`Refunded` are refused.
* `paid_at` is the settlement's `confirmed_at`, never `Utc::now()`.

## 3. The I/O

`crates/server/src/saas/crypto_credit.rs`, called from `observe_invoice`
**between the settlement UPDATE and the COMMIT**, on the caller's `TenantScope`
transaction:

* not confirmed ⇒ `not_attempted`, **no fiat row read** (`detected` is not money);
* refused ⇒ reported, fiat row untouched (the observation is still a fact);
* database error ⇒ propagated ⇒ the whole observation rolls back, so "confirmed"
  is never committed with a silently failed credit;
* credit ⇒ compare-and-set
  `WHERE id=$1 AND organization_id=$2 AND status <> 'paid' AND amount_paid_cents=0`.
  Concurrent observations cannot both credit; the loser sees zero rows and
  reports `already_paid`.

Response gains:
`"credit": {"outcome": "credited|already_paid|refused|not_attempted", "reason": …, "invoice_id": …}`.

`FiatFields` + `fiat_from_fields` isolate row parsing so it is testable without a
database; parsing is not authorization (a `stripe` row parses and is then refused
by the pure decision).

## 4. Gate results (executed here)

| Gate | Result |
|---|---|
| `bot-core` lib | **882 / 0** (was 863; **+19**) |
| `sniper-suite` lib | **1068 / 0** (was 1061; **+7**) |
| `module-copy` / `module-sniper` / `module-telegram` / `solana-kit` | 141/0, 255/0, 169/0, 554/0 (unchanged from batch 16) |
| `cargo check -p sniper-suite --lib --bins --tests` | clean |
| clippy, **6 crates**, `--lib --tests -D warnings` | **exit 0** |
| `cargo fmt --check` | clean |
| `openapi_router_conformance` / `fresh_tenant_contract` / `openapi_artifact` | 3/0, 11/0, 7/0 |
| OpenAPI `--check` | **exit 0**, v2.4.0, **208 paths** (unchanged) |
| `verify-migration-graph.sh` | **88** contiguous — **no new migration** |
| `check-protocol-drift.sh` | **STATIC_OK** |
| `generate-stats.sh` → `sync-doc-stats.py` | 16 keys; 36 markers updated, then **0**; `--check` 0 after manifests too |
| `audit-test-env-guards.py --check` | 103 / 88 guarded / 15 reviewed / **0 new gaps** |
| GAP inventory | **139** rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| snapshot manifest | 2188 tracked files |
| `verify-package-clean.sh` | **2223 files, CLEAN, exit 0** (2218 before this batch; +core module, +server module, +PG harness, +doc, +this evidence) |
| git | HEAD **d9891d6**, **no commit**; **61 mode-only** diffs unchanged |

## 5. NOT_RUN — and a FAIL that is not a PASS

* **PostgreSQL: 19 gated tests, all NOT_RUN** (`--nocapture`):
  **`crypto_credit_pg` 4 (new)**, `market_trade_legs_pg` 4,
  `telegram_settings_store_pg` 3, `leader_discovery_pg` 2,
  `market_data_pump_pg` 3, `discovery_refresh_pg` 3.
  The new harness follows the repo convention (`POSTGRES_URL`,
  `REQUIRE_POSTGRES=1` hard-fail, explicit `NOT_RUN` line, no `#[ignore]`).
* **`check-rls-coverage.sh` prints `FAIL: Docker or a local PostgreSQL
  installation with initdb/pg_ctl is required`** — an environment refusal,
  recorded as **NOT_RUN**, not a coverage pass.
* No live chain read, no live billing gate opened, no provider round trip.

## 6. Mid-work failures (reported, not hidden)

1. **Eighth sandbox restart.** `~/.cargo`, `~/.rustup`, `target/`, `/swapfile`,
   `/tmp/gitleaks` gone again. Restored 6 GiB swap, rustup **1.98.1** +
   rustfmt + clippy, gitleaks **8.28.0**; every gate above ran afterwards.
2. **A real ordering bug in my own decision, caught by my own test.**
   `re_crediting_is_an_idempotent_no_op` FAILED (18 passed / 1 failed) because the
   partial-payment refusal ran before the `Paid` check, so a fully paid invoice
   reported `partial_payment_present`. Fixed by moving idempotency ahead of that
   refusal while keeping every safety check ahead of idempotency. The test was
   not weakened.
3. `E0631`: `decision.refusal().map(CreditRefusal::as_str)` — `as_str` takes
   `&self`, so the fn-item did not match `Option<CreditRefusal>` by value. Fixed
   with a closure.
4. First PG harness draft used a raw `PgPoolOptions` + `sqlx::migrate!` and a
   minimal `organizations` insert. That contradicted the repo's harness
   convention and would have failed at runtime on NOT NULL columns (`slug`,
   `created_at`). Rewritten to `Database::connect` + `db.migrate()` +
   `seed_org` + `TenantScope`, matching the existing harnesses. A leftover `pool`
   identifier then produced `E0425`, fixed.
5. clippy `too_many_arguments` (8/7) on `fiat_from_fields` ⇒ introduced
   `FiatFields` (also removes the risk of silently swapping two `i64` amounts).
6. Two `edit_file`-style anchors missed because **rustfmt had reflowed** the
   `let status = …` line; replaced by index-based slicing with assertions.

## 7. What this batch does NOT establish

* **No database proof here.** All four new PG cases are `NOT_RUN`. Atomicity, the
  compare-and-set under real concurrency, and RLS invisibility are exercised by
  the pure tests and the code path, not by PostgreSQL in this environment.
* **Currency parity is NOT verified.** `crypto_invoices` stores no quote
  currency, so the guard is amount parity at the frozen rate; equal cents in two
  different currencies would pass it. Tenant and provider guards still apply.
  Storing the quote currency is a follow-up.
* **The new `credit` response field is not in a typed OpenAPI schema.** The
  observe response is a free-form object, so `--check` stays green at 208 paths
  without documenting the field. That is a documentation gap, not a pass.
* **Nothing downstream of the invoice.** Entitlements, subscription activation,
  dunning cancellation, revenue recognition and refunds are untouched — a paid
  invoice is not an activated entitlement.
* **No accounting entry.** `payment_transactions` is not written, so nothing
  reconciles the invoice to the chain transfer.
* **No refund/overpayment path.** Overpaid settlements still go to manual review;
  nothing is returned to the payer.
* Unchanged: no chain observer, so `market_trade_legs` and `leader_stats` remain
  empty; no live landing proof; RLS coverage still owner/CI.

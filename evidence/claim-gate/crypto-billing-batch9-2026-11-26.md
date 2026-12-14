# Claim-gate evidence — Part A batch 9: crypto (on-chain) SaaS settlement

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc **1.100.0**.
Scope: server crypto-billing data plane + OpenAPI. Migration `0086_crypto_invoices.sql`
already existed (batch 1/2) and is **NOT applied** here (no PostgreSQL in the sandbox).

This file records only what was actually executed. No live / PG / funded claim is made.

---

## 1. Files

### New (untracked)
| File | What |
|---|---|
| `crates/core/src/billing/crypto.rs` | Crypto settlement domain: closed vocabularies (`CryptoChain{Solana}`, `CryptoAsset{Sol,Usdc}`, `CryptoInvoiceStatus`×7, `CryptoError`×8, `SettlementOutcome`×5), integer quote math (`quote_amount_raw`, `RATE_MICROS_SCALE=1e6`), `CryptoQuote`, `ChainObservation`, pure `CryptoInvoice` state machine (`apply_observation`/`expire`/`cancel`), `CryptoSettlementAdapter` trait, `SolanaSettlementAdapter::from_config` (bs58 32-byte `pay_to` verification), `CryptoAdapterRegistry`. **12 unit tests.** |
| `crates/server/src/saas/crypto_billing.rs` | 5 tenant-scoped HTTP routes over `crypto_invoices` via `state.db` + `TenantScope` (RLS `bot_app` + `app.org_id`). **6 unit tests.** |

### Modified (working tree)
| File | Change |
|---|---|
| `crates/core/src/billing/mod.rs` | `pub mod crypto;` |
| `crates/core/src/billing/provider.rs` | `BillingProviderKind::Crypto` variant; `ALL` now `[;4]`; `as_str`→`"crypto"` |
| `crates/server/src/saas/mod.rs` | `pub mod crypto_billing;` + `.merge(crypto_billing::routes())` |
| `crates/server/src/saas/billing.rs` | fiat checkout match: `Crypto` ⇒ typed refusal (directs to crypto endpoint) |
| `crates/server/src/billing/provider_registry.rs` | fiat registry: `Crypto` ⇒ `NotConfigured` refusal |
| `crates/server/src/saas/payment_webhooks.rs` | `Crypto` ⇒ `SAAS_WEBHOOK_SECRET_CRYPTO` |
| `crates/server/src/api/openapi_billing.rs` | +6 schemas, +5 paths; `InvoiceView.provider` enum widened with `crypto` |
| `openapi/openapi.json`, `openapi/openapi.yaml` | regenerated artifact (206 paths, version 2.4.0) |

---

## 2. Design decisions

- **`Crypto` variant added to `BillingProviderKind` (revised from the provisional
  "no variant" plan).** The blast radius was verified contained: exactly three
  exhaustive-match sites (`saas/billing.rs`, `billing/provider_registry.rs`,
  `saas/payment_webhooks.rs`) were patched; `billing/provider_config.rs` defines its
  OWN separate enum (with `Test`) and is unaffected; the round-trip tests iterate
  `ALL` generically (no hardcoded count). The DB provider CHECK already permits
  `'crypto'` (0086). Clippy compiled every module crate cleanly, proving no other
  exhaustive match breaks.
- **Crypto is NOT a fiat `PaymentGateway`.** The fiat checkout and the fiat gateway
  registry both refuse `Crypto` fail-closed; on-chain settlement uses its own domain,
  trait and registry. No silent fallback to manual.
- **Integer money, frozen rate.** `rate_micros` = fiat cents per WHOLE asset ×1e6
  (1 USDC = 100 cents ⇒ `100_000_000`; $150/SOL ⇒ `15_000_000_000`).
  `amount_raw = ceil(cents × 1e6 × 10^decimals / rate_micros)` — rounded UP so the
  platform never under-charges. BIGINT money/rate fields are serialized as JSON
  **strings** (a JS client cannot round them past 2^53).
- **detected ≠ confirmed.** Credit requires `confirmations >= required`, an exact
  `amount_received_raw == amount_raw`, and a named `tx_signature`. Underpaid is never
  credited; overpaid is flagged for manual review; expired is terminal (a late payment
  is not auto-credited). Terminal states refuse further observation.
- **Fail-closed defaults.** Crypto off by default (`enabled=false`); a disabled config
  is a typed 409, an unverified config a 503. The live settlement intake (`observe`) is
  **owner-only** AND gated behind the configured `live_env` opt-in (default off). Nothing
  fabricates a chain read — the observation is supplied by the authenticated caller and
  applied by the pure state machine.
- **No new money path.** A `confirmed` settlement is recorded durably; activating the
  linked fiat invoice / entitlement is a downstream credit step deliberately NOT wired
  in this batch.

---

## 3. HTTP surface (all tenant-scoped; cross-tenant ⇒ 404, no existence oracle)

| Method | Path | Auth | Notes |
|---|---|---|---|
| POST | `/api/saas/crypto/checkout` | BillingManage | frozen quote → `awaiting_payment`; 409 disabled / 503 unverified / 503 no DB |
| GET | `/api/saas/crypto/invoices` | BillingRead | bounded (LIMIT 200); 503 no DB |
| GET | `/api/saas/crypto/invoices/{id}` | BillingRead | 404 missing/cross-tenant |
| POST | `/api/saas/crypto/invoices/{id}/cancel` | BillingManage | 409 already terminal |
| POST | `/api/saas/crypto/invoices/{id}/observe` | BillingManage + **OrgOwner** + `live_env` | live intake; 403 owner/live gate |

Reads run on `db.pool()` (the pool checkout hook installs `bot_app` + the task-local
`app.org_id` bound by `authorize_request`); writes run inside `TenantScope::begin`
(`SET LOCAL ROLE bot_app` + transaction-local `app.org_id`). Every query also embeds an
explicit `WHERE organization_id = $1` (defense in depth over RLS).

---

## 4. Gates actually executed (toolchain 1.100.0)

| Gate | Result |
|---|---|
| `cargo test -p bot-core --lib` | **855 passed / 0 failed** (+12 crypto) |
| `cargo test -p sniper-suite --lib` | **1028 passed / 0 failed** (+6 crypto_billing) |
| `cargo test -p sniper-suite --test openapi_router_conformance` | **3 / 0** (every documented path routed; secured ops refuse anonymous; operator surface closed) |
| `cargo test -p sniper-suite --test fresh_tenant_contract` | **11 / 0** (incl. `the_published_contract_is_served_and_current`) |
| `UPDATE_OPENAPI=1 cargo test -p sniper-suite --test openapi_artifact` | **7 / 0** (refs resolve, no orphan schema, artifact matches code) |
| `cargo test -p module-copy --lib` | **127 / 0** |
| `cargo test -p module-sniper --lib` | **255 / 0** |
| `cargo test -p module-telegram --lib` | **167 / 0** |
| `cargo clippy -p bot-core -p sniper-suite --lib --tests -- -D warnings` | **exit 0** (all module crates compiled clean) |
| `cargo fmt -p bot-core -p sniper-suite` | clean |
| `bash scripts/export-openapi.sh` | JSON 7/7 + YAML transcode; **206 paths**, version 2.4.0 |
| `bash scripts/verify-migration-graph.sh` | **87 contiguous** |
| `bash scripts/check-protocol-drift.sh` | **STATIC_OK** |
| `bash scripts/generate-stats.sh` + `python3 scripts/sync-doc-stats.py --check` | 16 keys; **0 stale markers** |
| `python3 scripts/regen-open-remaining.py` | 139 rows (DONE 77 / OPEN 12 / PARTIAL 34 / other 16) |
| mode-only diff | **61 intact** (the 2 extra mode changes are validation scripts with mode+content edits from prior batches) |

`docs/STATS.md` `test_attrs_*` are STATIC source counts of `#[test]`/`#[tokio::test]`,
**not** a test-run result, and are not quoted as one here.

### Env-race fix (recorded honestly)
The first full server-suite run reported 2 failures
(`billing::paddle_adapter::tests::paddle_handles_missing_url`,
`custody::kms::health::tests::probe_of_unreachable_kms_is_unavailable_with_dependency_named`).
Root cause: the new `live_gate` test mutated the process environment
(`std::env::set_var`/`remove_var`), which is not thread-safe and raced the existing
global-env tests under `--test-threads=2`. Fix: the gate logic was split into a pure
`live_gate_value_open(Option<&str>)` and the test exercises it with **no process-env
mutation**. Rerun: **1028 / 0**, conformance 3/0, fresh_tenant 11/0.

---

## 5. NOT_RUN / still open (no PASSED claim)

- **Live chain read / confirmation polling** — owner-only, `live_env`-gated, NOT wired;
  no fabricated confirmation. The `observe` intake applies a caller-supplied observation.
- **Real-PostgreSQL `crypto_invoices` CRUD / RLS** — no PG/docker in the sandbox;
  migration 0086 NOT applied. The durable SQL is exercised only by compile + the
  no-DB 503 path and the pure state-machine tests.
- **Downstream credit** — `confirmed` settlement does NOT yet activate the linked fiat
  invoice / entitlement (deliberately not a new money path in this batch).
- **Live rate discovery** — the quote rate is operator-supplied with provenance stamped
  from `billing.crypto.rate_source`; no live price feed is wired.
- Remaining server defects carried forward: onboarding funding staleness bound (GAP 110),
  module-control ambiguous write (GAP 124), additional data-plane surfaces.

---

## 6. Sandbox note

The sandbox restarted at the start of batch 9 (`cargo`/`~/.rustup`/`target/`/`/swapfile`
gone). Recovery: 6 GiB swap recreated, rustup minimal stable **1.100.0** reinstalled,
dependencies rebuilt from zero. Every gate above ran AFTER recovery on 1.100.0.

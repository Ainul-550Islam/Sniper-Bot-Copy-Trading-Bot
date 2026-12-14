# Batch 10 — control-store honesty, funding selection, live-validation harnesses & delivery hygiene

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc 1.100.0, `CARGO_INCREMENTAL=0 -j 2 --test-threads=2`.
Scope: GAP 124 (module-control ambiguous write outcomes) + GAP 110 (onboarding funding
snapshot selection), five live-validation harnesses, the funded-keypair gitleaks rules,
`verify-package-clean.sh`, two operator docs, a Grafana dashboard, and manifest/stat regen.

**Honesty rule throughout:** a local/unit pass is reported as a local pass; anything
requiring PostgreSQL, a funded keypair, a live RPC/CLOB, or a remote cluster is reported
**NOT_RUN** / **EXTERNAL_REQUIRED**, never as a pass. No live mainnet trade, fee collection,
latency figure, or revenue is claimed.

## 1. GAP 124 — module control ambiguous write outcomes (DONE, code + local tests)

`crates/server/src/trading_data_plane/module_control_store.rs`:
* `ControlStoreError::{Backend(String), OutcomeUncertain(String)}` + `Display`.
* `classify_write_error(sqlx::Error)`: `Database` / `PoolTimedOut` / `PoolClosed` → `Backend`
  (definitive rejection); every other error (Io/transport) → `OutcomeUncertain` (commit may
  have happened). Kill-switch `commit()` failure is always `OutcomeUncertain`.
* apply/clear error mapping uses `classify_write_error`.

`crates/server/src/trading_data_plane/module_controls.rs::control_store_unavailable`:
* 503 body keeps `error:"module_control_store_unavailable"`, `module`, `action`.
* `Backend` → `applied:false`, `outcome:"not_applied"`.
* `OutcomeUncertain` → `applied:null`, `outcome:"uncertain"`, detail instructs reconcile.
* Never a 200 on a failed control write; never a false "not applied" on an unprovable commit.

Tests (all pass): `write_errors_are_classified_by_certainty`,
`uncertain_outcome_display_never_claims_not_applied`,
`store_unavailable_response_is_honest_about_certainty`.

OpenAPI: `crates/server/src/saas/openapi.rs` adds `module_control_store_unavailable_response()`
(`applied` `["boolean","null"]`, `outcome` enum `not_applied|uncertain`) wired as the `503`
response on **both** `/api/modules/{name}/enable` and `/api/modules/{name}/disable`.

## 2. GAP 110 — onboarding funding snapshot selection (DONE, code + local test)

`crates/server/src/trading_data_plane/onboarding.rs`:
* `FUNDED_WALLET_SQL` = `EXISTS(tenant_bindings b … kind='wallet' AND active AND EXISTS(
  SELECT 1 FROM (SELECT DISTINCT ON (chain,address,asset) usd_value_exact, usd_value
  FROM balance_snapshots WHERE organization_id=$1 AND address=b.reference
  ORDER BY chain,address,asset,ts DESC,id DESC) latest
  WHERE COALESCE(usd_value_exact, usd_value::numeric, 0::numeric) > 0))`.
* `pub async fn tenant_has_funded_wallet(&PgPool, OrganizationId)`; handler Ok/Err match.
* Keys per `(chain,address,asset)`, deterministic `ts DESC, id DESC` tie-break, exact numeric
  preferred over float. **A staleness bound was deliberately NOT added.**

Structural test `funding_query_is_keyed_per_chain_address_asset_and_exact` passes (server lib).
PostgreSQL harness `crates/server/tests/onboarding_funding_pg.rs` (4 tests:
latest-per-key, deterministic id tie-break, active-binding requirement, exact-over-float)
is **NOT_RUN** here — `POSTGRES_URL` unset, no PostgreSQL in this sandbox.

## 3. Executed test results

| Suite | Result |
|---|---|
| server lib (`cargo test -p sniper-suite --lib`) | **1032 passed / 0 failed** (62.25s) |
| `module_control` filter | 10 passed / 0 failed |
| `onboarding` filter | 1 passed / 0 failed |
| `openapi_artifact` (`UPDATE_OPENAPI=1`) | 7 passed / 0 failed |
| `openapi_router_conformance` | 3 passed / 0 failed |
| `fresh_tenant_contract` | 11 passed / 0 failed |
| `onboarding_funding_pg` | 4 tests, all **NOT_RUN** (POSTGRES_URL unset) |

## 4. Five live-validation harnesses (compile clean; hermetic honesty proven)

`crates/server/tests/`: `live_latency_probe.rs`, `live_funded_preflight.rs`,
`live_pumpfun_roundtrip.rs`, `live_pumpswap_roundtrip.rs`, `live_polymarket_roundtrip.rs`.
All use `sniper_suite::ops::provider_contract::ProviderContract` (ctor = NOT_RUN).
`cargo test … --no-run` → **Finished, 0 errors, 0 warnings** (k256 added as a server
dev-dependency for the Polymarket signing leg).

Three honesty branches executed and proven:
* **Default (no env):** all five print `NOT_RUN: …` and pass without claiming anything.
* **Opt-in but missing refs** (`LIVE_PUMPFUN=1`, no RPC_URL/mint): `EXTERNAL_REQUIRED`,
  never `Pass`.
* **`REQUIRE_LIVE_LATENCY=1` with gate closed:** hard **FAILED** (panic) — no local fallback.

Attestations emitted only on a real confirmed round-trip: latency `p50_ms=`/`p95_ms=`;
funded preflight `preflight_address=` (public key only, secret never printed);
pumpfun/pumpswap `buy_tx_signature=` + `sell_tx_signature=`; polymarket `order_id=0x…`
(non-marketable 1-cent limit, placed then cancelled). Pump/pumpswap dust default 100_000
lamports, hard-capped 1_000_000; owner-only target mint + budget.

`scripts/run-live-validation.sh all` (no live env): **all 10 categories NOT_RUN**, evidence
written to `evidence/live/*.json`. The polymarket gate was aligned to the harness's full ref
set so a partial credential config records NOT_RUN, not a misleading FAILED. PASSED still
requires a captured attestation; an unattested success is FAILED (`missing_attestation`).

## 5. Funded-keypair gitleaks rules (`.gitleaks.toml`)

Two custom rules added: `solana-keypair-json-array` (64-byte JSON array) and
`funded-keypair-env-assignment` (base58 87–88-char or 64-hex secret assigned to a
key-shaped name). Verified with gitleaks 8.28.0:
* Fake fixtures (a 64-byte array + base58/hex secret assignments) → **3 findings**, rule IDs
  `solana-keypair-json-array` (×1) and `funded-keypair-env-assignment` (×2), exit 1.
* Full repository scan → **no leaks found**, exit 0. TOML validated (`tomllib`, 2 rules).

## 6. `scripts/verify-package-clean.sh` (read-only auditor)

Same content guards as `build-release-package.sh` (binaries, >5 MB, secrets-shaped paths,
forbidden trees, LICENSE) plus the gitleaks keypair layer; never writes; SKIPPED (not PASS)
when gitleaks is absent. Verified:
* Deliberately dirty package (keypair JSON, `.env`, ELF binary, MIT LICENSE, `target/`,
  `docs/archive/`) → **FAILED**, all six guards fired, exit 1.
* Real git-tracked shippable set (2183 files) with gitleaks on PATH → **CLEAN**, exit 0.

## 7. Operator docs & Grafana

* `docs/PLATFORM-FEE-MODEL.md` — assessment math (HALF-UP, u128, dust/disabled guards),
  self-transfer/invalid-vault fail-closed, intent-time policy freeze (0077), once-per-
  `(org,intent,surface)` revenue recognition (0081), paper≠live, operator-only revenue read.
* `docs/STAKING-KEY-ROTATION.md` — two-step admin rotation, upgrade-authority CLI rotation,
  mint authority NOT rotatable (PDA-bound), treasury NOT rotatable on-chain (fixed at
  Initialize), program-id via `staking-identity.sh`, compromise response. Honest about what
  is e2e-tested vs an unexercised operator CLI operation.
* `monitoring/grafana/sniper-suite-overview.json` — 19 panels; **all 26 metric references
  verified present in `crates/server/src/obs.rs`** (no fabricated series). Provisioning
  datasource + dashboard provider + README included.

## 8. Contract / integrity gates

| Gate | Result |
|---|---|
| `cargo clippy -p sniper-suite --tests -- -D warnings` | exit 0 (run twice; second covers the new OpenAPI helper) |
| `cargo fmt -p sniper-suite -- --check` | exit 0 |
| `scripts/export-openapi.sh` + `--check` | v2.4.0, **206 paths**, YAML current, exit 0 |
| `scripts/verify-migration-graph.sh` | 87 contiguous migrations, OK |
| `scripts/check-protocol-drift.sh` | STATIC_OK |
| `scripts/generate-stats.sh` | docs/STATS.md, 16 keys |
| `scripts/sync-doc-stats.py --check` | idempotent (0 updates on re-run), exit 0 |
| `scripts/regen-open-remaining.py` | 139 rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) |
| `scripts/regen-snapshot-manifest.sh` | SNAPSHOT-MANIFEST.sha256, 2188 files |
| `scripts/update-release-manifest.sh` | 2188 product files, 882 rust, 172 docs, 87 migrations (high water 0087); static `#[test]` count 2964 (a count, not a pass/fail claim) |

GAP-MISSING-FILES.md rows "Onboarding wallet funding snapshot selection" and "Module control
ambiguous write outcomes" moved OPEN → DONE; OPEN count fell 12 → 10.

## 9. Working-tree integrity

The 61 mode-only files remain mode-only (zero content changes). No `chmod` was performed;
all scripts run via `bash scripts/…`. No commit was made. The two scripts with both mode and
content changes (`run-live-validation.sh`, `run-external-validation.sh`) are legitimate
content edits, not spurious mode flips.

## 10. Explicitly NOT established here

* No PostgreSQL run of the funding harness (NOT_RUN).
* No live Solana/PumpFun/PumpSwap/Polymarket round-trip, no funded preflight, no latency
  measurement (all NOT_RUN / EXTERNAL_REQUIRED).
* No live fee collection, settlement, or revenue figure.
* No remote CI, no docker, no mainnet staking rotation.
* The Grafana dashboard is a visualization, not evidence of trading performance.

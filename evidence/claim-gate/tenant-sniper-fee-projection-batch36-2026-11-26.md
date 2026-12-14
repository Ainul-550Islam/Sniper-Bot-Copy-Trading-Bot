# Batch 36 — the sniper entry direct-curve seam projects the tenant's fee

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the sniper half of the projection-journal gap that batches
32–35 closed for copy. The sniper entry already assessed an atomic platform fee
and froze the intent-time rate (`freeze_sniper_fee_policy`, 0077), but NO
execution path wrote the acting tenant's immutable fee PROJECTION
(`platform_fee_projections`, 0076): a tenant's snipes were assessed fees while
its own per-surface fee statement stayed empty. The entry direct-curve
(PumpCurve) seam now records it under the acting organization, exactly as the
copy entry seam does (batch 32).

**Scope:** the entry direct-curve route only. The PumpSwap/Jupiter sniper routes
and the sniper exit seam are a later batch.

---

## 1. The gap

`build_sniper` (the tenant module factory) bound only the position/execution
sink (`RepoExecutionSink`); it bound no fee-projection sink. The sniper entry's
PumpCurve arm appended the atomic fee instruction and froze the intent-time
policy, then broadcast — but never recorded the tenant's projection. The
projection store (0076) and the intent-link (0078) existed and were tested in
isolation, and the copy surface was wired (batches 32–35), but the sniper
surface's `platform_fee_projections` stayed empty for every tenant snipe.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-sniper/src/platform_fee.rs` (new) | The `SniperFeeProjection` trait + `FeeProjectionStatus` audit vocabulary, the deterministic `build_sniper_fee_charge` (`sniper-fee:{intent}` identity, policy mirroring `freeze_sniper_fee_policy`, surface `Sniper`, venue pump.fun), and `project_tenant_sniper_fee` — the entry-seam terminal that stamps the acting organization onto the charge, hands it to the bound sink, and audits the closed-vocabulary outcome. No-op without a tenant context or a bound sink. Two hermetic unit tests (charge identity/policy/surface; out-of-bound rate refused). |
| `crates/module-sniper/src/lib.rs` | `Sniper` gains a `fee_projection` field, `with_fee_projection` / `set_fee_projection`, the `None` init in `new`, and the field in the exit-sweeper fork literal (so the sweeper carries the same bound sink). |
| `crates/module-sniper/src/entry.rs` | The PumpCurve arm calls `project_tenant_sniper_fee` AFTER the fee instruction is appended and the intent-time policy frozen, BEFORE broadcast. Best effort: a refusal is audited, never fails the snipe. |
| `crates/module-sniper/src/tenant_executor.rs` | `TenantSniperExecutor::with_fee_projection` attaches the sink to the inner sniper. |
| `crates/server/src/module_runtime/tenant_sniper_fee_projection.rs` (new) | `TenantSniperFeeProjection` — the PostgreSQL adapter over `TenantIntentFeePolicyStore` (0077) + `TenantFeeProjectionStore` (0076/0078), bound to ONE tenant's `TenantWriteScope`. Org-asserts the charge, freezes the intent policy (idempotent), records the projection (`record_for_intent`), meters failures (`sniper_fee_projection_errors_total`). The exact shape of the copy adapter (batch 32). |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `build_sniper` binds `TenantSniperFeeProjection` (via `with_fee_projection`) before the execution sink, using a clone of the tenant write scope. |
| `crates/server/src/module_runtime/mod.rs` | Registers the new adapter module. |

No new migration; the projection contract is unchanged. A projection is NOT
revenue (the realized ledger 0081 is untouched); operator mode (no tenant context
/ no bound sink) is byte-for-byte unchanged.

### Why this is safe

* The sink owns the acting organization: it refuses a charge attributed to
  another organization before any SQL, and the repositories org-assert each row
  again under the tenant write scope (RLS-forced table). A projection can never
  be written under another tenant.
* The charge id is derived from the snipe intent (`sniper-fee:{intent}`), so a
  replayed detection or post-crash retry maps onto the SAME projection
  (idempotent), never a second charge.
* `project_tenant_sniper_fee` returns early without a tenant context OR a bound
  sink — operator mode projects nothing even if a sink is present (proven by the
  operator-mode test).
* Writes are best effort: a failed freeze/record is logged + metered and reported
  as `Refused`; it never fails the snipe.

## 3. Regression suite (new `sniper_fee_projection_pg.rs`, 4 tests)

Real PostgreSQL, factory-built tenant sniper engines, paper mode, configured 1%
fee into a vault that is never the payer, fresh (non-graduated) curve so the
snipe routes through PumpCurve:

1. `a_factory_snipe_projects_the_tenants_fee_under_its_own_organization` — one
   snipe records ONE projection (surface sniper, mode paper, asset SOL, **venue
   pump.fun**, positive fee, charge id `sniper-fee:{intent}` linked to the snipe
   intent); the intent-time policy is frozen under the SAME tenant (fee_bps 100,
   surface sniper); per-surface totals agree (`FeeSurface::Sniper`); another
   organization sees none of it;
2. `a_replayed_snipe_does_not_double_project` — a fresh engine over the same
   shared state replays the SAME launch; the authoritative launch dedup
   (`mark_launch_seen`) suppresses the snipe, so no second projection is written
   (the charge id is stable);
3. `a_disabled_fee_projects_nothing` — default config (bps 0 / empty vault)
   assesses no fee, so the snipe confirms and books a position but projects
   nothing;
4. `an_operator_snipe_with_a_bound_sink_projects_nothing` — a plain (non-tenant)
   sniper with a fee-projection sink bound and a real assessed fee still projects
   nothing: the entry seam is a no-op without a tenant context (operator mode
   unchanged).

Two new hermetic unit tests in `module-sniper::platform_fee` (charge identity /
policy / surface; out-of-bound rate refused). module-sniper lib grows 256 → 258.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b36-inverted-witness.log`. Runner:
`/home/user/run-b36-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — unbound factory sink | the `executor.with_fee_projection(...)` binding removed from `build_sniper` (the factory sniper projects nothing) | **RED** exit 101 — the two positive tests fail (no projection exists, expected 1). The disabled-fee and operator-mode tests stay green (they expect no projection). |
| restored | binding in place | **GREEN** — PG 4/0 |

W1 is the honest "before" witness: with the factory's sink unbound, the sniper
entry assesses and freezes the fee but never projects it — the unproven state the
residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::sniper_fee_projection_pg` (new) | **4 / 0** |
| `sniper-suite::tenant_module_factory_pg` | 6 / 0 |
| `sniper-suite::copy_fee_projection_pg` (batch 35) | 9 / 0 |
| `module-sniper::pipeline` | 15 / 0 |
| `module-sniper::concurrency` | 4 / 0 |
| `module-sniper::exit_sweeper` | 5 / 0 |
| `module-sniper::tenant_execution` | 6 / 0 |
| `bot-core::platform_fee_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_frozen_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_intent_policy_pg` | 1 / 0 |
| `bot-core::platform_fee_surfaces` | 5 / 0 |
| `module-copy::copy_platform_fee` | 12 / 0 |
| `module-sniper` lib | 258 / 0 |
| `sniper-suite` lib | 1107 / 0 |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 156 / 0 |

All 16 invocations exited 0 (`run-b36-targeted.sh`). The existing sniper entry /
sweeper / tenant-execution and copy/factory/platform-fee suites still pass — no
regression from the new field/binding. Log: `/home/user/b36-targeted.log`. No
`NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch (the sniper entry seam + factory binding), so
the **whole integration surface was re-run**: `run-b36-full-coverage.py` builds
one target, runs it, records the real result and deletes the binary before the
next (disk-bounded), with `POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL`
and `REDIS_URL` set and every live-venue variable removed.

**Result: 243 targets · 1444 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are recorded
as NOT_RUN, never as passes. The target count grows by one versus batch 35
(242 → 243) — the new `sniper_fee_projection_pg` suite is a new integration target
(4 tests).

Workspace lib tests (`run-b36-lib.sh`): **3495 passed · 0 failed** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 258, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
**4939**.

Release gates (`run-b36-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2305 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 955, product
2303, migrations 91, test_count 3209.

Logs: `/home/user/b36-full-coverage.tsv`, `/home/user/b36-coverage-raw.log`,
`/home/user/b36-lib.log`, `/home/user/b36-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Only the entry direct-curve (PumpCurve) route is wired.** The PumpSwap and
  Jupiter sniper entry routes, and the sniper exit seam (sweeper / manual sell),
  are NOT projection-wired in this batch — a later batch.
* **A projection is NOT revenue.** The realized-revenue ledger (0081) is
  untouched; sniper fee RECOGNITION from a verified leg (GAP row 111) remains
  open. Paper projections are non-cash.
* **The proof is paper mode against a scripted mock node.** No live chain or
  venue was contacted; no funded wallet; no verified fee leg.
* **The factory is still not wired into `main.rs` startup.** This batch proves
  the factory-built tenant sniper engine, not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory engines
  over the same PostgreSQL rows in one test binary.
* **Projection writes are best effort.** The global ledger stays
  deployment-scoped; the Telegram / Polymarket fee surfaces remain open.

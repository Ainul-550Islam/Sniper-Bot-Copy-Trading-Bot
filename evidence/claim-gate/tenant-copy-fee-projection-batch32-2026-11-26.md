# Batch 32 — the tenant's fee projection journal is execution-wired (copy entry)

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch narrows GAP row 114 (*"Platform fee immutable tenant projection
journal — real PG regression; projection still not execution-wired"*).
Investigating it confirmed a real wiring gap, not just a missing test.

---

## 1. The defect

The tenant fee PROJECTION journal (`platform_fee_projections`, migration 0076)
is the tenant's own per-surface fee statement: an immutable, idempotent
projection of the fee a trade is assessed, tied to the intent-time policy
(0077). It is explicitly NOT revenue — paper/simulate rows are non-cash
(`Adjustments`), and a live projection is still only a projection until the
verified leg recognizes revenue in the separate realized ledger (0081).

The store (`TenantFeeProjectionStore`) existed and was tested in isolation
(`platform_fee_projection_pg`, `platform_fee_frozen_projection_pg`,
`platform_fee_intent_policy_pg` — all green), but **no execution path called
it**: `grep` for `TenantFeeProjectionStore` / `record_for_intent` outside tests
returned nothing. A tenant's copy mirrors were assessed platform fees
(`direct_fee_instruction`), the rate was frozen (`freeze_direct_fee_policy`),
and the verified leg recognized platform revenue — yet the tenant's own
`platform_fee_projections` stayed EMPTY. Its per-surface fee statement had
nothing to show.

(The "real-PG regression still open" half of the row was already stale: the
three PG projection suites exist and pass. The live residual was the missing
execution wiring.)

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/platform_fee.rs` | `CopyFeeProjection` trait + `FeeProjectionStatus` (projected / identical_replay / skipped / refused); `build_direct_fee_charge` (deterministic `copy-fee:{intent_id}` charge, policy mirrors the freeze exactly, fail-closed on an out-of-bound rate); `project_tenant_direct_fee` (no-op without a tenant context or bound sink; re-binds the charge to the acting org; audits the outcome; never fails the mirror). |
| `crates/module-copy/src/lib.rs` | `CopyBot.fee_projection: Option<Arc<dyn CopyFeeProjection>>` + `with_fee_projection` / `set_fee_projection`. `None` = operator mode, unchanged. |
| `crates/module-copy/src/mirror.rs` | the entry direct-curve seam calls `project_tenant_direct_fee` right after the rate freeze, inside the `fee_ix.is_some()` branch. |
| `crates/module-copy/src/tenant_executor.rs` | `TenantCopyExecutor::with_fee_projection` forwards to the bot. |
| `crates/server/src/module_runtime/tenant_copy_fee_projection.rs` (new) | `TenantCopyFeeProjection` implements `CopyFeeProjection` over `TenantIntentFeePolicyStore` (freeze, idempotent) + `TenantFeeProjectionStore::record_for_intent` under the acting tenant's `TenantWriteScope`. Best-effort: a failed freeze/record is logged + metered (`copy_fee_projection_errors_total{op}`) and reported `Refused`, never failing the mirror. Refuses a charge attributed to another organization before SQL. |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `build_copy` binds `TenantCopyFeeProjection` (after the durable journal, before the sink). |
| `crates/server/src/module_runtime/mod.rs` | declares `tenant_copy_fee_projection`. |

No migration: `platform_fee_projections` (0076) and `platform_fee_intent_policy`
(0077) already exist and are tenant-local + RLS-forced. This batch wires the
existing schema into execution; it adds no table.

### Why this is safe

* Every write binds the acting organization through the tenant's
  `TenantWriteScope`; the repositories additionally org-assert each row, and the
  adapter refuses a foreign charge before SQL. A projection can never be written
  under another tenant (proved by the cross-tenant PG assertion).
* The charge id is `copy-fee:{intent_id}` and the intent id is deterministic per
  leader event, so a replayed feed event or a post-crash retry maps onto the SAME
  projection — `record_for_intent` is idempotent (identical replay) and a changed
  payload for the same key is a conflict, never an overwrite.
* The projection is tied to the frozen intent policy: the adapter freezes the
  rate first (idempotent), then `record_for_intent` verifies the charge matches
  that snapshot (surface/mode/asset/bps/cap/minimum) before inserting.
* It is a PROJECTION, not revenue: paper/simulate entries are non-cash
  (`Adjustments`); recognizing platform revenue remains the separate,
  confirmation-gated realized ledger (0081), untouched here.
* Operator mode (no tenant context) and a factory that binds no projection are
  byte-for-byte unchanged: the seam is a no-op without both.

## 3. Regression suites (new)

### Hermetic — `module-copy/src/platform_fee.rs` `#[cfg(test)]` (2 new tests)

1. `a_direct_fee_charge_carries_the_intent_identity_policy_and_surface` — the
   charge id is `copy-fee:{intent}`, surface Copy, asset SOL, venue pump.fun,
   policy bps/minimum mirror the config, fee math exact (0.5 SOL @ 1% = 5_000
   micros), and the same intent always maps to the same charge id;
2. `an_out_of_bound_rate_is_refused_not_wrapped` — a rate beyond the u16 policy
   bound refuses fail-closed.

### `crates/server/tests/copy_fee_projection_pg.rs` — 3 tests, real PostgreSQL

Factory-built engines, paper mode, a configured fee (1% into a vault that is
never the payer). No projection store is passed by the test — the factory binds
it.

1. `a_factory_mirror_projects_the_tenants_fee_under_its_own_organization` — one
   mirror assesses one fee projection under the acting org (surface copy, mode
   paper, asset SOL, positive fee, charge id derived from the intent); the
   intent-time policy is frozen under the same tenant matching the fee;
   `totals_by_surface` agrees; another organization sees none of it;
2. `a_replayed_mirror_does_not_double_project` — a fresh engine over the same
   durable journal replays the SAME leader event; the durable dedup suppresses
   the mirror, so the projection count stays 1 with the same charge id;
3. `a_disabled_fee_projects_nothing` — bps 0 / empty vault ⇒ no fee instruction ⇒
   no projection.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b32-inverted-witness.log`. Runner:
`/home/user/run-b32-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B32 shape | the `with_fee_projection(TenantCopyFeeProjection…)` binding removed from `build_copy` | **RED** exit 101 — the own-org projection test fails (0 projection rows) and the replay test fails (0 rows). The disabled-fee test stays green (it expects no projection either way, as it must). |
| restored | batch 32 binding in place | **GREEN** — PG 3/0 |

W1 is the honest "before" witness: with the binding reverted, the projection
journal is never written by execution — the pre-B32 behaviour the residual
described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_fee_projection_pg` (new) | **3 / 0** |
| `sniper-suite::copy_durable_journal_pg` (batch 30) | 3 / 0 |
| `sniper-suite::copy_cold_restart_book_pg` (batch 31) | 4 / 0 |
| `sniper-suite::copy_tenant_fill_accounting_pg` (batch 27) | 4 / 0 |
| `sniper-suite::copy_policy_snapshot_pg` (batch 28) | 5 / 0 |
| `sniper-suite::tenant_module_factory_pg` | 6 / 0 |
| `module-copy::copy_platform_fee` | 12 / 0 |
| `module-copy::tenant_entry_fill_restart` | 3 / 0 |
| `bot-core::platform_fee_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_frozen_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_intent_policy_pg` | 1 / 0 |
| `bot-core::platform_fee_surfaces` | 5 / 0 |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib (incl. the 2 new charge tests) | 154 / 0 |
| `sniper-suite` lib | 1107 / 0 |

All 15 invocations exited 0 (`run-b32-targeted.sh`). The existing copy/factory
and platform-fee suites still pass with the projection bound — no regression.

Log: `/home/user/b32-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b32-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 242 targets · 1434 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are
recorded as NOT_RUN, never as passes. That is +1 target and +3 integration
tests versus batch 31 (241 / 1431) — the new `copy_fee_projection_pg` suite.

Workspace lib tests (`run-b32-lib.sh`): **3491 passed · 0 failed** across bot-core 902,
module-copy 154 (incl. the 2 new charge tests), module-polymarket 185,
module-sniper 256, module-telegram 297, saas-sdk 34, sniper-suite 1107,
solana-kit 556. Combined integration + lib = **4925**.

Release gates (`run-b32-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2298 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 952, product
2296, migrations 91, test_count 3205.

A first gates run caught a test-only lint in the new PG suite (orphaned doc
comments left when unused scaffold helpers were pruned, `clippy -D warnings`
"empty line after doc comment"); the comments were removed and the gates
re-run to a clean 13/13. No product behaviour changed.

Logs: `/home/user/b32-full-coverage.tsv`, `/home/user/b32-coverage-raw.log`,
`/home/user/b32-lib.log`, `/home/user/b32-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Only the copy ENTRY direct-curve seam is wired.** The copy EXIT seam
  (`exit.rs::sell_position`, a free function shared by the mirror-exit and the
  sweeper) still freezes the rate and recognizes realized revenue but does not
  record a tenant projection; wiring it requires threading the projection sink
  through its callers. The Jupiter copy route and the sniper / Telegram /
  Polymarket surfaces (rows 111/112) remain open.
* **The factory is still not wired into `main.rs` startup.** This batch makes
  every factory-built copy engine project its entry fee (the tested and intended
  tenant path), not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The replay test is a fresh
  factory engine over the same PostgreSQL rows in one test binary.
* **Projection writes are best effort.** A failed freeze/record is logged +
  metered and reported `Refused`; it never fails the mirror, so a sustained
  backend outage would leave gaps in the projection journal.
* A projection is NOT revenue and NOT a confirmed transfer: paper/simulate rows
  are non-cash, and a live projection is only confirmed by the separate realized
  ledger (0081). The global ledger stays deployment-scoped; copy fill `fee`
  remains 0.0 (the platform fee is journaled separately).

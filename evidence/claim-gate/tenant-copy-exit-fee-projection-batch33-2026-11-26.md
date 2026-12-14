# Batch 33 — the copy EXIT seam projects the tenant's fee too

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the first limit batch 32 recorded: *"Only the copy ENTRY
direct-curve seam is wired. The copy EXIT seam (`exit.rs::sell_position`, a free
function shared by the mirror-exit and the sweeper) still freezes the rate and
recognizes realized revenue but does not record a tenant projection."*

---

## 1. The defect

Batch 32 wired the tenant fee PROJECTION journal (`platform_fee_projections`,
0076) at the copy ENTRY direct-curve seam (`mirror.rs`). The EXIT seam was left
open: `sell_position` → `sell_on_curve` assessed the exit fee
(`direct_fee_instruction`) and froze the intent-time rate
(`freeze_direct_fee_policy`), but never recorded the tenant's projection. So a
tenant's mirrored EXIT incurred an assessed platform fee that its own
per-surface fee statement did not show — only the entry did.

The exit seam is a free function shared by THREE callers, all `CopyBot`
methods: the mirror-exit (`event.rs::mirror_exit`), the background exit sweeper
(`exit.rs::ExitSweeper`, a separate struct with its own executor), and
reconciliation (`lib.rs::reconcile_exit`). The projection sink had to be
threaded through all of them, and the sweeper needed its own bound sink.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/exit.rs` | `sell_position` and `sell_on_curve` take `fee_projection: Option<&Arc<dyn CopyFeeProjection>>`; the exit direct-curve seam calls `project_tenant_direct_fee` right after the rate freeze (same helper as the entry). `ExitSweeper` gains a `fee_projection` field + `set_fee_projection`, and its `sell_position` call passes it. |
| `crates/module-copy/src/event.rs` | `mirror_exit` passes `self.fee_projection.as_ref()` into `sell_position`. |
| `crates/module-copy/src/lib.rs` | `reconcile_exit` passes `self.fee_projection.as_ref()`; `CopyBot::run` binds the sweeper's sink (`sweeper.set_fee_projection(self.fee_projection.clone())`). |

No new adapter and no migration: the exit reuses batch 32's
`TenantCopyFeeProjection` (already bound by `build_copy`) and the existing
0076/0077 schema. The charge is the same deterministic `copy-fee:{intent_id}`
shape; the exit intent id differs from the entry's, so the exit projection is a
distinct, idempotent row tied to its own frozen intent policy.

### Why this is safe

* The exit projection uses the SAME acting-organization write scope, the SAME
  fail-closed adapter (foreign charge refused, best-effort, metered) and the
  SAME frozen-policy linkage as the entry. A projection can never be written
  under another tenant.
* It is a PROJECTION, not revenue: paper/simulate rows are non-cash; realized
  revenue stays the separate confirmation-gated ledger (0081), untouched.
* Operator mode (no tenant context / no bound sink) is byte-for-byte unchanged:
  `project_tenant_direct_fee` is a no-op without both, and the sweeper's sink is
  `None` unless the bot bound one.
* The sweeper builds its own executor and task; binding its sink mirrors the
  existing tenant-guard attach, so there is no tenant-boundary hole.

## 3. Regression suites (new tests in `copy_fee_projection_pg.rs`)

The suite grows from 3 to **5** tests (real PostgreSQL, factory engines, paper
mode, configured fee). No projection store is passed by the test — the factory
binds it.

1. `a_mirror_exit_projects_the_tenants_exit_fee` — END TO END: the entry mirrors
   and projects one fee; the leader then sells, the mirror-exit path sells
   through the same `sell_position` → `sell_on_curve` seam, and a SECOND,
   distinct projection is recorded for the exit intent (surface copy, mode
   paper, positive fee, charge id derived from the exit intent), its intent-time
   policy frozen under the same tenant; another organization sees none of it;
2. `a_disabled_fee_exit_projects_nothing` — bps 0 / empty vault ⇒ neither the
   entry nor the exit assesses a fee ⇒ no projection.

The three batch-32 tests (own-org entry projection, replay no double, disabled
entry fee) still pass unchanged.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b33-inverted-witness.log`. Runner:
`/home/user/run-b33-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B33 shape | the `project_tenant_direct_fee` call removed from the exit seam (`sell_on_curve`) | **RED** exit 101 — `a_mirror_exit_projects_the_tenants_exit_fee` fails (only the entry projection exists, expected 2). The other four tests stay green (the entry projection and the disabled-fee tests do not depend on the exit seam). |
| restored | batch 33 call in place | **GREEN** — PG 5/0 |

W1 is the honest "before" witness: with the exit call reverted, the exit fee is
assessed and frozen but never projected — the pre-B33 behaviour the residual
described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_fee_projection_pg` (3 + 2 new) | **5 / 0** |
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
| `module-copy` lib | 154 / 0 |
| `sniper-suite` lib | 1107 / 0 |

All 15 invocations exited 0 (`run-b33-targeted.sh`). The existing copy/factory
and platform-fee suites still pass with the exit projection wired — no
regression. Log: `/home/user/b33-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b33-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 242 targets · 1436 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are
recorded as NOT_RUN, never as passes. That is +2 integration tests versus batch
32 (242 / 1434) — the two new exit tests in the existing suite (no new target).

Workspace lib tests (`run-b33-lib.sh`): **3491 passed · 0 failed** across bot-core 902,
module-copy 154, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
**4927**.

Release gates (`run-b33-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2299 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 952, product
2297, migrations 91, test_count 3205.

Logs: `/home/user/b33-full-coverage.tsv`, `/home/user/b33-coverage-raw.log`,
`/home/user/b33-lib.log`, `/home/user/b33-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Only the direct-curve copy routes are wired (entry + exit).** The Jupiter
  copy route (entry `jupiter_fee_request` and exit `sell_via_jupiter`) uses a
  different fee mechanism (a WSOL token-account fee leg) and is NOT
  projection-wired; the sniper / Telegram / Polymarket surfaces (rows 111/112)
  remain open.
* **The sweeper projection is wired but not separately exercised end to end.**
  The sweeper shares the exact `sell_position` → `sell_on_curve` seam the
  mirror-exit test proves, and its sink is bound in `CopyBot::run`; a
  TP/SL-triggered sweeper exit was not driven in a dedicated PG test (the
  mirror-exit is the deterministic proof of the shared seam).
* **The factory is still not wired into `main.rs` startup.** This batch makes
  every factory-built copy engine project its exit fee (the tested and intended
  tenant path), not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory
  engines over the same PostgreSQL rows in one test binary.
* **Projection writes are best effort.** A failed freeze/record is logged +
  metered and reported `Refused`; it never fails the exit.
* A projection is NOT revenue and NOT a confirmed transfer. The global ledger
  stays deployment-scoped; copy fill `fee` remains 0.0 (the platform fee is
  journaled separately).

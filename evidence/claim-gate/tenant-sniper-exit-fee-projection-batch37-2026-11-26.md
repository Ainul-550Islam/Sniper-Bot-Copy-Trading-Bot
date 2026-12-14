# Batch 37 — the sniper exit direct-curve seam projects the tenant's fee

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch continues the sniper fee-projection wiring begun in batch 36 (entry
direct-curve). The sniper EXIT direct-curve seam (`sell_on_curve`) assessed an
atomic platform fee on the sale proceeds but never recorded the acting tenant's
immutable fee PROJECTION (`platform_fee_projections`, 0076): a tenant's sniper
exits were assessed fees while its own per-surface fee statement stayed empty.
The exit now records it under the acting organization, exactly as the entry
direct-curve seam does (batch 36) and the copy exit seam does (batch 33).

**Scope:** the exit direct-curve (PumpCurve) route only, driven end to end by the
sniper's own protective sweep. The other five exit seams (PumpSwap / Raydium×3 /
Jupiter) and the five remaining entry routes are a later batch.

---

## 1. The gap

The sniper exit path (`sell_position` → `sell_on_curve`) appended the atomic fee
instruction and persisted the closed position through the tenant position sink
(`persist_tenant_position`, already wired), but never wrote the tenant fee
projection. The entry seam was wired in batch 36; the exit seam was not. The
sniper's own protective sweeper (`Sniper::sweep_once`) is a method on the same
`Sniper` struct, so it already carries the factory-bound `fee_projection` sink —
but the exit sell seam never called it, and the tenant executor exposed no way to
drive the sweep.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-sniper/src/exit.rs` | `sell_on_curve` calls `project_tenant_sniper_fee` AFTER the fee instruction is appended, BEFORE the exit broadcast, on the sale-proceeds notional (`min_sol_output`). Best effort: a refusal is audited, never fails the exit. The tenant intent-time policy is frozen by the adapter under the tenant write scope (the same effective freeze the entry seam's tenant path uses). |
| `crates/module-sniper/src/tenant_executor.rs` | New `TenantSniperExecutor::sweep_once` delegator drives ONE protective-exit sweep on the inner sniper. The inner sniper already carries the tenant broadcast guard, position sink and fee-projection sink the factory bound, so the exit is tenant-scoped end to end (position persistence + fee projection included). The runtime drives this on its exit cadence; tests drive it directly. |

No new adapter, no new migration, no change to the projection contract: the exit
reuses the same `TenantSniperFeeProjection` sink the factory binds (batch 36), the
same acting-organization write scope, and the same `sniper-fee:{intent}` charge
identity (the exit intent is distinct from the entry intent). A projection is NOT
revenue (the realized ledger 0081 is untouched). Operator mode (no tenant context
/ no bound sink) is byte-for-byte unchanged — the projection call is a no-op
without a tenant context, and no operator-mode freeze was added.

### Why this is safe

* The sink owns the acting organization and org-asserts each row under the tenant
  write scope (RLS-forced table); a projection can never be written under another
  tenant.
* The exit charge id is derived from the exit intent (`sniper-fee:{exit_intent}`),
  distinct from the entry charge, so entry and exit are two immutable projections.
* `project_tenant_sniper_fee` returns early without a tenant context OR a bound
  sink — operator mode projects nothing.
* Writes are best effort: a failed freeze/record is logged + metered and reported
  as `Refused`; it never fails the exit. The exit's position persistence
  (`persist_tenant_position`) is unchanged.

## 3. Regression suite (`sniper_fee_projection_pg.rs`, 4 → 6 tests)

Real PostgreSQL, factory-built tenant sniper engines, paper mode, configured 1%
fee into a vault that is never the payer, fresh curve. Two new tests:

1. `a_sweeper_stop_loss_exit_projects_the_tenants_curve_fee` — a factory snipe
   records projection #1 (the entry); a deterministic stop-loss is armed on the
   open position (`stop_loss = 1e9`, so any positive mark fires `StopLoss`); the
   tenant executor's `sweep_once` marks from the curve, fires stop-loss and sells
   through `sell_on_curve`, recording a SECOND, distinct projection (**venue
   pump.fun**, surface sniper, mode paper, positive fee, charge id
   `sniper-fee:{exit_intent}`); the exit's intent-time policy is frozen under the
   same tenant (fee_bps 100, surface sniper); another organization sees none of it;
2. `a_disabled_fee_exit_projects_nothing` — default config (bps 0 / empty vault)
   assesses no fee on entry or exit, so the snipe and the exit run but project
   nothing.

The four batch-36 tests still pass unchanged. No new hermetic unit tests (the
change is wiring + proof); module-sniper lib stays **258**.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b37-inverted-witness.log`. Runner:
`/home/user/run-b37-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — exit call removed | the `project_tenant_sniper_fee(...)` call removed from `sell_on_curve` (the exit assesses a fee but never projects it) | **RED** exit 101 — the sweeper-exit test fails (only the entry projection exists, expected 2). The entry-only, disabled-fee and operator-mode tests stay green. |
| restored | call in place | **GREEN** — PG 6/0 |

W1 is the honest "before" witness: with the exit projection call removed, the
sniper exit assesses the fee but never projects it — the unproven state the
residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::sniper_fee_projection_pg` (4 + 2 new) | **6 / 0** |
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

All 16 invocations exited 0 (`run-b37-targeted.sh`). The existing sniper entry /
sweeper / tenant-execution and copy/factory/platform-fee suites still pass — no
regression from the exit call + sweep delegator. Log: `/home/user/b37-targeted.log`.
No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch (the exit seam + sweep delegator), so the
**whole integration surface was re-run**: `run-b37-full-coverage.py` builds one
target, runs it, records the real result and deletes the binary before the next
(disk-bounded), with `POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and
`REDIS_URL` set and every live-venue variable removed.

**Result: 243 targets · 1446 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are recorded
as NOT_RUN, never as passes. The target count is unchanged versus batch 36 (243);
the two new tests live in the existing `sniper_fee_projection_pg` suite.

Workspace lib tests (`run-b37-lib.sh`): **3495 passed · 0 failed** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 258, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
**4941**.

Release gates (`run-b37-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2306 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 955, product
2304, migrations 91, test_count 3209.

Logs: `/home/user/b37-full-coverage.tsv`, `/home/user/b37-coverage-raw.log`,
`/home/user/b37-lib.log`, `/home/user/b37-final-gates.log`.

### Transient flakes and clean retries (not a product change)

The coverage pass hit TWO transient failures unrelated to this batch, both under
the runner's concurrent compile+run load:

- `bot-core::distributed_integration::two_contexts_redis_claim_race_single_owner`
  panicked with `OwnershipUnavailable("… redis claim_acquire timed out")` — the
  same Redis ownership-claim timeout recorded in batch 35. Re-run in isolation the
  whole target passed **4/0 in 0.72s**.
- `bot-core::db_integration::pnl_is_replayable_from_persisted_fills` asserted
  `realized = 0`. The test clones the buy trade into the sell (`sell = buy.clone()`),
  so both fills carry the IDENTICAL timestamp, and `list_for_position` orders by
  `ts ASC` with no tie-break; under load the tie resolved sell-first, reconstructing
  zero realized PnL. Re-run in isolation the whole target passed **33/0 in 14.93s**
  (buy-first). This is a pre-existing test-design fragility in a bot-core
  reconciliation test — it touches no sniper/fee code.

The authoritative TSV rows record the clean retries (exit 0); the append-only raw
log retains the timed-out / mis-ordered first attempts for honesty. No product code
or test assertion was changed. The shared `leader_stats` table was also cleared of
accumulated synthetic scorecards before this pass, so `discovery_api` ran green
without recurrence.

## 7. Limits — what this does NOT prove

* **Only the exit direct-curve (PumpCurve) route is wired.** The PumpSwap,
  Raydium (V4 / CPMM / LaunchLab) and Jupiter exit seams, and the five remaining
  entry routes (PumpSwap / Raydium×3 / Jupiter), are NOT projection-wired — a
  later batch (pool fixtures / a scripted aggregator are needed to prove them).
* **A projection is NOT revenue.** The realized-revenue ledger (0081) is
  untouched; sniper fee RECOGNITION from a verified leg (GAP row 111) remains
  open. Paper projections are non-cash.
* **The proof is a deterministic stop-loss in paper mode.** A take-profit or
  trailing-stop trigger uses the same `check_exit` → `sell_position` seam but was
  not separately driven; the live-mode journal guard / unresolved-ambiguity latch
  branch is skipped in paper mode.
* **The factory is still not wired into `main.rs` startup.** This batch proves
  the factory-built tenant sniper engine's exit, not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory engines
  over the same PostgreSQL rows in one test binary; the sweep runs in-process.
* **Projection writes are best effort.** The global ledger stays
  deployment-scoped; the Telegram / Polymarket fee surfaces remain open.

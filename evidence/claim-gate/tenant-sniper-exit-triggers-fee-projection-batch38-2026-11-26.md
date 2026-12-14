# Batch 38 — the sniper's take-profit, trailing-stop and kill-switch exits project the tenant's fee

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This is a PROOF batch. Batch 37 projection-wired the sniper exit direct-curve seam
(`sell_on_curve`) and proved it with a deterministic stop-loss sweep, recording the
limit that the take-profit, trailing-stop and kill-switch triggers "use the same
`check_exit` → `sell_position` seam but were not separately driven." This batch
drives each of those three triggers end to end through the tenant sniper's own
protective sweep, closing that limit. **No product code changed** — the seam was
already wired; this batch only adds regression tests.

---

## 1. What this proves

`Sniper::sweep_once` marks each open position, asks `RiskEngine::check_exit` for a
decision, and sells through `sell_position` → `sell_on_curve`. Batch 37 added the
tenant fee projection inside `sell_on_curve`, so EVERY trigger that routes through
the curve exit projects the fee. The stop-loss trigger was proven in batch 37;
this batch proves the other three protective triggers:

* **Take-profit** — `check_exit` fires `TakeProfit` when `mark >= take_profit`;
* **Trailing-stop** — `check_exit` fires `TrailingStop` when the high-water mark is
  above entry and `mark <= hwm * (1 - trail_pct)`;
* **Kill-switch** — `check_exit` fires `KillSwitch` (flatten regardless of price)
  when the kill switch is engaged.

All three sell through the same `sell_on_curve` seam, so all three record the
acting tenant's immutable fee projection (0076) tied to the exit's frozen
intent-time policy.

## 2. What changed

**No product code.** Only `crates/server/tests/sniper_fee_projection_pg.rs` grew
from 6 to **9** tests (three new trigger proofs + one shared exit-projection
assertion helper). The `sell_on_curve` projection call (batch 37) and the
`TenantSniperExecutor::sweep_once` delegator (batch 37) are unchanged.

## 3. Regression suite (new tests)

Real PostgreSQL, factory-built tenant sniper engines, paper mode, configured 1%
fee into a vault that is never the payer, fresh curve. Each test snipes an entry
(projection #1), arms its trigger, calls `engine.sweep_once()`, and asserts a
SECOND, distinct projection (venue pump.fun, surface sniper, mode paper, positive
fee, charge `sniper-fee:{exit_intent}`) with its own frozen intent policy
(fee_bps 100, surface sniper) and cross-tenant emptiness:

1. `a_sweeper_take_profit_exit_projects_the_tenants_curve_fee` — arms
   `take_profit = entry * 0.5` (already reached, mark ≈ entry) and disables the
   stop; the default sell fraction 1.0 gives a full take-profit exit;
2. `a_sweeper_trailing_stop_exit_projects_the_tenants_curve_fee` — arms
   `trailing_high_water = 1e9` (far above the mark), `trailing_stop = 0.25`, and
   disables stop-loss / take-profit; the sweeper's mark update keeps the
   high-water at `max(current, mark) = 1e9`, so the trailing rule fires;
3. `a_sweeper_kill_switch_exit_projects_the_tenants_curve_fee` — engages the kill
   switch (`set_kill_switch(true)`); the sweeper flattens the position regardless
   of price (no mark needed) through the same curve seam.

The six batch-36/37 tests still pass unchanged. No new hermetic unit tests;
module-sniper lib stays **258**.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b38-inverted-witness.log`. Runner:
`/home/user/run-b38-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — exit call removed | the `project_tenant_sniper_fee(...)` call removed from `sell_on_curve` (the exit assesses a fee but never projects it) | **RED** exit 101 — ALL FOUR exit-projection tests fail (stop-loss + take-profit + trailing + kill-switch; only the entry projection exists, expected 2). The entry-only, replay, disabled-fee and operator-mode tests stay green. |
| restored | call in place | **GREEN** — PG 9/0 |

W1 is the honest "before" witness: with the exit projection call removed, none of
the protective exits projects its fee — the unproven state the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::sniper_fee_projection_pg` (6 + 3 new) | **9 / 0** |
| `sniper-suite::tenant_module_factory_pg` | **6 / 0** |
| `sniper-suite::copy_fee_projection_pg` (batch 35) | 9 / 0 |
| `module-sniper::pipeline` | **15 / 0** |
| `module-sniper::concurrency` | **4 / 0** |
| `module-sniper::exit_sweeper` | **5 / 0** |
| `module-sniper::tenant_execution` | **6 / 0** |
| `bot-core::platform_fee_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_frozen_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_intent_policy_pg` | 1 / 0 |
| `bot-core::platform_fee_surfaces` | 5 / 0 |
| `module-copy::copy_platform_fee` | 12 / 0 |
| `module-sniper` lib | **258 / 0** |
| `sniper-suite` lib | **1107 / 0** |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 156 / 0 |

All 16 invocations exited 0 (`run-b38-targeted.sh`). No product code changed, so no
regression is possible from this batch; the suites confirm the tree stays green.
Log: `/home/user/b38-targeted.log`. No `NOT_RUN` line in any of them.

Logging note (transparency): the runner was launched with an outer stdout redirect
onto the same file the script tees into, so the head of `b38-targeted.log` is
interleaved and the first two suites' full output was overwritten (their `EXIT=0`
lines survive, three copies). Those two suites were re-run cleanly into
`/home/user/b38-targeted-repair.log`: `sniper_fee_projection_pg` **9 / 0** and
`tenant_module_factory_pg` **6 / 0**, both EXIT=0. No test failed anywhere; this
was a log-capture artifact, not a code or test issue.

## 6. Full coverage and gates

No product code changed, but the **whole integration surface was re-run** to keep
the batch protocol uniform: `run-b38-full-coverage.py` builds one target, runs it,
records the real result and deletes the binary before the next (disk-bounded),
with `POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set
and every live-venue variable removed.

**Result: **243 targets · 1449 passed · 0 failed · 10 NOT_RUN · 1619s**.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are recorded
as NOT_RUN, never as passes. The target count is unchanged versus batch 37 (243);
the three new tests live in the existing `sniper_fee_projection_pg` suite.

Workspace lib tests (`run-b38-lib.sh`): ****3495 / 0**** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 258, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
****4944****.

Release gates (`run-b38-final-gates.sh`): ****13/13 EXIT=0**** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN 2307), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 955, product
2305, migrations 91, test_count 3209.

Logs: `/home/user/b38-full-coverage.tsv`, `/home/user/b38-coverage-raw.log`,
`/home/user/b38-lib.log`, `/home/user/b38-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Still only the exit direct-curve (PumpCurve) route.** The other five exit seams
  (PumpSwap / Raydium×3 / Jupiter) and the five remaining entry routes are NOT
  projection-wired — a later batch (pool fixtures / a scripted aggregator needed).
* **A projection is NOT revenue.** The realized-revenue ledger (0081) is untouched;
  sniper fee RECOGNITION from a verified leg (GAP row 111) remains open. Paper
  projections are non-cash.
* **Paper mode against a scripted mock node.** No live chain or venue; no funded
  wallet; no verified fee leg. The live-mode journal guard / unresolved-ambiguity
  latch branch is skipped in paper mode.
* **The factory is still not wired into `main.rs` startup.** This batch proves the
  factory-built tenant sniper engine's exits, not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory engines
  over the same PostgreSQL rows in one test binary; the sweep runs in-process.
* **Projection writes are best effort.** The global ledger stays
  deployment-scoped; the Telegram / Polymarket fee surfaces remain open.

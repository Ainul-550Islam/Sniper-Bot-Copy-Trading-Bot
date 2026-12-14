# Batch 35 — the background exit sweeper's TP/SL exit is proven to project the fee

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node
and a scripted mock Jupiter quote server.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes a limit batches 33 and 34 both recorded: *"the sweeper shares
the proven seam but was not driven by a dedicated TP/SL PG test."* The sweeper's
fee-projection sink was bound in `CopyBot::run` (batch 33) and its Jupiter exit
seam wired (batch 34), but no test exercised the background sweeper's own
protective exit end to end. This batch drives it.

---

## 1. The gap

`ExitSweeper` is a separate, self-contained struct with its OWN executor, risk
engine and Jupiter client; `CopyBot::run` spawns it on its own task. The
mirror-exit tests (batches 33–34) prove `sell_position` → `sell_on_curve` /
`sell_via_jupiter`, which the sweeper also calls — but the sweeper's own path
(mark the position from RPC, fire `check_exit`, claim ownership, sell) was never
driven in a test, and its Jupiter client was not injectable. So the claim "the
sweeper projects its exit fee" rested on shared-seam reasoning, not a direct
proof.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/lib.rs` | New `CopyBot::exit_sweeper()` async builder constructs the sweeper EXACTLY as `run` binds it — `ExitSweeper::new` + `with_journal_guard` + `set_fee_projection` + (tenant mode) `with_tenant_context`, fail closed on a guard wallet mismatch. `run` now calls this builder and spawns the result; the fail-closed stop behaviour is unchanged. |
| `crates/module-copy/src/exit.rs` | `ExitSweeper::set_jupiter` replaces the sweeper's Jupiter client (mirrors `CopyBot::set_jupiter`, batch 34), so the sweeper's mark + Jupiter exit can use a scripted quote server offline. Production default unchanged (`Jupiter::new()`). |

No new adapter, no migration, no change to the projection contract: the sweeper
reuses the same `TenantCopyFeeProjection` sink the factory binds, the same acting
organization write scope, and the same `sell_position` seam. The refactor of
`run` is behaviour-preserving (the existing copy suites and full coverage re-prove
it). `exit_sweeper` is the single source of truth for how the sweeper is bound, so
the test drives the real wiring rather than a hand-assembled approximation.

### Why this is safe

* `exit_sweeper` attaches the tenant broadcast guard to the sweeper's own executor
  and fails closed on a wallet mismatch — exactly the tenant-boundary protection
  `run` had. The builder returns `BotResult`, and `run` stops on `Err` as before.
* The fee-projection sink is the same bound sink; operator mode (no tenant context
  / no sink) still projects nothing.
* `set_jupiter` only swaps the quote/swap client; the default production client is
  the public Jupiter API, unchanged.

## 3. Regression suites (new tests in `copy_fee_projection_pg.rs`)

The suite grows from 7 to **9** tests (real PostgreSQL, factory engines, paper
mode, configured 1% fee). Each new test mirrors an entry (projection #1), arms a
deterministic stop-loss on the open position (`stop_loss = 1e9`, so any positive
mark the sweeper reads fires `StopLoss`), builds the sweeper via
`engine.bot().exit_sweeper()` — the real tenant wiring — and calls `sweep_once()`:

1. `a_sweeper_stop_loss_exit_projects_the_tenants_curve_fee` — the bonding-curve
   sweeper marks from the curve, fires stop-loss, sells through `sell_on_curve`,
   and a SECOND, distinct projection is recorded (**venue pump.fun**, surface
   copy, mode paper, positive fee, charge id derived from the exit intent), its
   intent-time policy frozen under the same tenant; another organization sees
   none of it;
2. `a_sweeper_stop_loss_exit_projects_the_tenants_jupiter_fee` — the graduated
   sweeper marks via its OWN injected Jupiter client, fires stop-loss, sells
   through `sell_via_jupiter`, and a SECOND, distinct projection is recorded
   (**venue jupiter**), its intent-time policy frozen; cross-tenant empty.

The seven batch-32/33/34 tests still pass unchanged. No new hermetic unit tests
(the change is wiring + proof); module-copy lib stays **156**.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b35-inverted-witness.log`. Runner:
`/home/user/run-b35-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — unbound sweeper | the `sweeper.set_fee_projection(self.fee_projection.clone())` binding removed from `exit_sweeper` (the sweeper projects nothing) | **RED** exit 101 — both sweeper tests fail (only the entry projection exists, expected 2). The other seven tests stay green (they do not use the sweeper). |
| restored | binding in place | **GREEN** — PG 9/0 |

W1 is the honest "before" witness: with the sweeper's sink unbound, its protective
exit assesses and freezes the fee but never projects it — the unproven state the
residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_fee_projection_pg` (7 + 2 new) | **9 / 0** |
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
| `module-copy` lib | 156 / 0 |
| `sniper-suite` lib | 1107 / 0 |

All 15 invocations exited 0 (`run-b35-targeted.sh`). The existing copy/factory
and platform-fee suites still pass with the `run` refactor — no regression. Log:
`/home/user/b35-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch (the `run` refactor + builder), so the **whole
integration surface was re-run**: `run-b35-full-coverage.py` builds one target,
runs it, records the real result and deletes the binary before the next
(disk-bounded), with `POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and
`REDIS_URL` set and every live-venue variable removed.

**Result: 242 targets · 1440 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are
recorded as NOT_RUN, never as passes. That is +2 integration tests versus batch
34 (242 / 1438) — the two new sweeper tests in the existing suite (no new target).

Workspace lib tests (`run-b35-lib.sh`): **3493 passed · 0 failed** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
**4933**.

Release gates (`run-b35-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2301 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 952, product
2299, migrations 91, test_count 3207.

Logs: `/home/user/b35-full-coverage.tsv`, `/home/user/b35-coverage-raw.log`,
`/home/user/b35-lib.log`, `/home/user/b35-final-gates.log`.

### Transient flake and clean retry (not a product change)

The coverage pass hit ONE transient failure unrelated to this batch:
`bot-core::distributed_integration::two_contexts_redis_claim_race_single_owner`
panicked with `OwnershipUnavailable("… redis claim_acquire timed out")`. That test
races two Redis ownership claims; under the coverage runner's concurrent
compile+run load the Lua `claim_acquire` round trip exceeded its timeout. It is a
bot-core Redis ownership test — it touches no copy/fee/sweeper code. Re-run in
isolation (no concurrent load) the whole target passed **4/0 in 0.72s**. The
authoritative TSV row for `distributed_integration` records that clean retry
(exit 0, 4 passed); the append-only raw log retains the timed-out first attempt
for honesty. No product code or test assertion was changed.

The shared `leader_stats` table was also cleared of accumulated synthetic
scorecards before this pass (the batch-34 test-isolation cleanup), so
`discovery_api` ran green (8/0) without recurrence.

## 7. Limits — what this does NOT prove

* **The sweeper proof is a deterministic stop-loss in paper mode.** A take-profit
  or trailing-stop trigger uses the same `check_exit` → `sell_position` seam but
  was not separately driven; the stop-loss rule is the representative protective
  exit. No live aggregator or chain was contacted.
* **The sweeper's live-mode journal guard / unresolved-ambiguity latch was not
  exercised** (paper mode skips that branch); the live fail-closed path remains
  proven only by the existing copy suites, not this batch.
* **The other surfaces are still open.** The sniper / Telegram / Polymarket fee
  surfaces (rows 111/112) are not projection-wired.
* **The factory is still not wired into `main.rs` startup.** This batch proves the
  factory-built tenant engine's sweeper, not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory engines
  over the same PostgreSQL rows in one test binary; the sweeper runs in-process,
  not on a separate spawned task as in production.
* **Projection writes are best effort** and a projection is NOT revenue or a
  confirmed transfer. The global ledger stays deployment-scoped; copy fill `fee`
  remains 0.0.

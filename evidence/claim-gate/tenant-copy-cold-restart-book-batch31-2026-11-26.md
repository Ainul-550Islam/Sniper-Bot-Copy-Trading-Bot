# Batch 31 — a cold restart rebuilds the tenant's copy book from its durable positions

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the first limit batch 30 recorded: *"a cold restart with an
empty operational book still needs that book reconstructed from the durable
ledger. That reconstruction is NOT implemented here and remains open."*
Investigating it confirmed a real gap, not just a missing test.

---

## 1. The defect

The operational position book (`AppState`, `bot_core::state::Shared`) is
in-process memory. Batches 29 and 30 made the restart path work **when the book
still held the mirrored position**: the projection re-seeds the mirror
signature from `state.position(id)` (batch 29), and the link journal that names
the position is durable in PostgreSQL (batch 30). But after a REAL process
restart the book is empty, and nothing rebuilt it:

* `state.position(id)` answered `None`, so the batch-29 signature re-seed
  claimed nothing;
* worse, the engine's exit path resolves a leader sell through
  `state.find_open(BotModule::Copy, mint)` (`crates/module-copy/src/event.rs`).
  With an empty book that is `None`, so the pipeline refuses the sell with
  `RejectReason::NoPositionToExit` — the tenant keeps holding a mirrored token
  it can no longer manage, even though its own durable `positions` row says it
  is open.

The only restore helpers in the tree (`PositionRepo::list_open`,
`persist::restore`) are **deployment-scoped**: they bind
`deployment_organization_id()`, so using them for a tenant would load the
deployment organization's book into a tenant's state. No tenant-scoped
operational-book restore existed.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/server/src/module_runtime/tenant_copy_restore.rs` (new) | `tenant_position_to_core` — a fail-closed converter from the acting tenant's durable `TenantPosition` row to a core `Position`: unknown source/venue/mode/status labels, non-finite figures and negative entry latency refuse THAT ROW (logged + metered `copy_book_restore_errors_total{op}`), never a guessed default. `restore_tenant_copy_book` — reads `TenantPositionRead::list_open` under the acting organization's `TradingQueryScope`, keeps only `source == "copy"` rows, skips any id the process already holds, and inserts the rest via `state.restore_positions`. A failed read restores nothing (returns 0) and changes no behaviour. |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `build_copy` calls `restore_tenant_copy_book(&self.db, &state, organization)` **before** the executor is built, so the journal/sink projection and the engine both start from the restored book. |
| `crates/server/src/module_runtime/mod.rs` | declares `tenant_copy_restore`. |

No migration: the tenant `positions` table (tenant-local, org-asserted) already
holds every field the converter needs. This batch wires the existing schema
into the operational book; it adds no table.

### Why this is safe

* The read is `TenantPositionRead::list_open` under
  `TradingQueryScope::new(organization)` — the SAME acting organization the
  factory binds everywhere else; the repository additionally org-asserts every
  row. Another tenant's positions can never enter this book (proved by the
  cross-tenant PG tests).
* Only `source == "copy"` rows are restored: a tenant's sniper or manual
  positions are not this executor's book.
* A row already present in the operational state is NEVER overwritten —
  `restore_positions` is a plain `map.insert`, so the restore function itself
  skips ids the process holds. A live in-process record is fresher than its
  durable projection; clobbering it would undo a concurrent fill (proved by the
  warm-clobber PG test).
* `Position.version` is the in-process optimistic-concurrency token, never a
  column: a restored record starts a fresh local lineage (`version = 0`).
* Fail-closed: an unknown label or poisoned figure refuses that row (metered),
  and a failed read restores nothing — the executor then behaves exactly as it
  did before this batch, instead of acting on a partial answer.

## 3. Regression suites (new)

### Hermetic — `tenant_copy_restore.rs` `#[cfg(test)]` (3 tests, sniper-suite lib)

1. `a_copy_row_restores_its_identity_figures_and_mirror_signature` — identity,
   figures, `copied_wallet`, the mirror `entry_signature` the batch-29 re-seed
   needs, and `version == 0` all survive the conversion;
2. `an_unknown_identity_label_is_refused_not_defaulted` — unknown
   source/venue/mode/status each refuse the row;
3. `a_poisoned_figure_or_negative_latency_is_refused` — NaN qty, infinite
   cost basis, NaN realized PnL and negative entry latency each refuse the row.

### `crates/server/tests/copy_cold_restart_book_pg.rs` — 4 tests, real PostgreSQL

The "cold restart" is a FRESH empty operational state (`cold_state()`), the
same durable tenant rows, and a factory-built engine over them. No deployment
restore helper is used anywhere.

1. `a_cold_restart_restores_the_tenants_own_copy_position` — after the first
   engine mirrors an entry and is dropped, a cold restart restores the
   tenant's own open COPY position with its mirror signature; another
   organization's cold restart restores nothing of A's book and its durable
   book stays empty;
2. `a_cold_restart_mirrors_the_leaders_exit_into_tenant_history` — END TO END:
   entry mirrored and booked (1 tenant trade row), engine dropped, cold
   restart, leader sells → the engine still holds the restored position and
   mirrors the exit (`CopyStage::ExitMirrored`, no refusal), the exit fill is
   booked beside the entry (2 tenant trade rows, the exit row against the
   restored position id with the engine's figures), and the durable open link
   closes (batch 30's `close_link`);
3. `a_different_tenants_cold_restart_exits_nothing` — a tenant that holds
   nothing refuses the leader's sell with `NoPositionToExit` and books nothing
   under its organization;
4. `a_live_position_is_never_clobbered_by_its_durable_projection` — a concurrent
   live fill resized the in-process record AFTER the durable projection was
   written; a warm re-build must not roll it back.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b31-inverted-witness.log`. Runner:
`/home/user/run-b31-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B31 shape | the `restore_tenant_copy_book` call removed from `build_copy` | **RED** exit 101 — `a_cold_restart_restores_the_tenants_own_copy_position` fails ("the cold restart must restore this tenant's own open copy position") and `a_cold_restart_mirrors_the_leaders_exit_into_tenant_history` fails (the leader's exit is refused, not `ExitMirrored`). The cross-tenant and warm-clobber tests stay green (they hold nothing / hold a live record either way, as they must). |
| restored | batch 31 call in place | **GREEN** — PG 4/0 |

W1 is the honest "before" witness: with the call reverted, the operational book
stays empty across a restart — the pre-B31 behaviour the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_cold_restart_book_pg` (new) | **4 / 0** |
| `sniper-suite::copy_durable_journal_pg` (batch 30) | 3 / 0 |
| `sniper-suite::copy_entry_fill_restart_pg` (batch 29) | 2 / 0 |
| `sniper-suite::copy_tenant_fill_accounting_pg` (batch 27) | 4 / 0 |
| `sniper-suite::tenant_module_factory_pg` | 6 / 0 |
| `module-copy::tenant_entry_fill_restart` | 3 / 0 |
| `module-copy::crash_recovery` | 3 / 0 |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 152 / 0 |
| `sniper-suite` lib (incl. the 3 new restore tests) | 1107 / 0 |

All 10 invocations exited 0 (`run-b31-targeted.sh`). The existing factory suites
(batch 27/29/30) still pass with the restore in place — no regression.

Log: `/home/user/b31-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b31-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 241 targets · 1431 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are
recorded as NOT_RUN, never as passes. That is +1 target and +4 integration
tests versus batch 30 (240 / 1427) — the new `copy_cold_restart_book_pg` suite.

Workspace lib tests (`run-b31-lib.sh`): **3489 passed · 0 failed** across bot-core 902,
module-copy 152, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1107 (incl. the 3 new restore tests), solana-kit 556.
Combined integration + lib = **4920**.

Release gates (`run-b31-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2295 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 950, product 2292,
migrations 91, test_count 3203.

Logs: `/home/user/b31-full-coverage.tsv`, `/home/user/b31-coverage-raw.log`,
`/home/user/b31-lib.log`, `/home/user/b31-final-gates.log`.

## 7. Limits — what this does NOT prove

* **The factory is still not wired into `main.rs` startup.** The single-operator
  path is untouched by the tenant module layer; `recover_after_restart` is not
  called at startup. This batch makes every factory-built engine restore its
  book (the tested and intended tenant path), not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The "cold restart" is a
  fresh empty operational state plus a fresh factory engine over the same
  PostgreSQL rows in one test binary, not a separate host or a killed process.
* **The restore is best-effort and one-shot at build time.** A failed read
  restores nothing (metered); positions opened by ANOTHER replica after this
  engine was built are not picked up until the next build. There is no
  periodic re-sync of the operational book.
* **Journal writes stay best effort** (batch 30): a sustained backend outage
  would leave gaps in the journal and in the durable positions the restore
  reads.
* The adapter's `TenantCopyRead::open_links` is still truncating (no page-walk);
  the global ledger stays deployment-scoped; the shared-pump `trades.id`
  contention limit (batch 27) and the shared-book single-mirror-per-mint rule
  are unchanged. Paper mode against a mock node: no broadcast, no venue-proven
  fees; a copy fill's `fee` remains `0.0`.

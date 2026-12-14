# Batch 30 — the tenant copy journal is durable in PostgreSQL, bound by the factory

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the production wiring limit that batch 29 recorded: *"the
factory does not yet bind a durable `CopyStore` … end-to-end cold-restart
wiring in `main.rs` is still open."* Investigating it confirmed a real gap, not
just a missing test.

---

## 1. The defect

Batch 29 made a restarted tenant copy executor re-attribute its own entry
fills by re-seeding the mirror signature from the position book when it claims
a journaled link. But that re-seeding reads the **link journal** — and the
tenant module factory (`build_copy`) attached the accounting sink
(`RepoCopySink`) while **never calling `with_copy_store`**. The engine therefore
fell back to the in-process `MemoryCopyStore`: leaders, processed events and
the leader↔follower position links lived only for the lifetime of the process.

A real restart lost the link journal entirely, so the batch-29 re-seeding had
nothing durable to read. The only durable `CopyStore` in the tree
(`crate::recon::DbCopyStore`) is **deployment-scoped** (legacy reconciliation);
the `with_copy_store` contract explicitly requires the **tenant's own** journal,
because a shared journal would make ownership shared again. No tenant-scoped
durable journal existed.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/server/src/module_runtime/tenant_copy_store.rs` (new) | `TenantCopyStore` implements `module_copy::recovery::CopyStore` over the TENANT-SCOPED copy repositories (`TenantCopyWrite`, `TenantCopyRead`, `TenantCopyEventRepo`) under the acting tenant's `TenantWriteScope`. Every write binds the acting organization; every read is scoped to it. Best-effort writes (logged + metered `copy_journal_errors_total`, return `false`, never fail the trade); reads answer `None` when the backend is unavailable. A `u64` slot/sequence that does not fit `i64` is refused fail-closed, never truncated. |
| `crates/core/src/trading_repository/copy/write.rs` | `TenantCopyWrite::close_link` — guarded `UPDATE … WHERE organization_id = $1 AND position_id = $2 AND status = 'open'`, transitioning an open link to `closed`/`orphaned`/`mismatch`. Zero rows (foreign/absent/already-terminal) → `Ok(false)`, never a second transition; a non-terminal status is a `Validation` error. |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `build_copy` now binds `TenantCopyStore` via `with_copy_store` **before** `with_copy_sink`, so the projection the sink spawns seeds ownership from the tenant's PostgreSQL journal, not the in-process default. |
| `crates/server/src/module_runtime/mod.rs` | declares + exports `tenant_copy_store`. |

No migration: `copy_leaders`, `copy_leader_events`, `copy_events`, `copy_links`
are already tenant-local (composite PK `(organization_id, …)`, migration 0029).
This batch wires the existing schema into the engine; it adds no table.

### Why this is safe

* Every journal write attaches the SAME acting organization from the write
  scope, and the repositories additionally enforce it (`TenantMismatch` on a
  foreign row); reads are scoped to the same organization. A record can never
  be written or read under another tenant.
* The store is bound BEFORE the sink, so the ownership projection seeds from
  the durable journal. A test that overrides the store afterwards (batch 29's
  shared-journal harness) still works, because `with_copy_sink` re-spawns the
  projection against whatever store is current.
* Writes stay best effort: a journal failure is logged + metered and returns
  `false`; it never fails the trade, matching the `DbCopyStore` contract.

## 3. Regression suites (new)

### Hermetic — `tenant_copy_store.rs` `#[cfg(test)]` (4 tests, sniper-suite lib)

1. a link round-trips (`CopyLinkRecord` → tenant row → `CopyLinkRecord`) and is
   stamped with the acting organization;
2. an event round-trips and is stamped with the acting organization;
3. a slot/source-sequence beyond `i64` is refused, not truncated;
4. two organizations never share a stamped row.

### `crates/server/tests/copy_durable_journal_pg.rs` — 3 tests, real PostgreSQL

NO in-memory store is shared or passed anywhere; the factory binds the
PostgreSQL journal itself.

1. `a_factory_engine_persists_its_link_journal_to_postgres` — a factory engine
   mirrors (no-op sink); the link is durable in `copy_links` under the acting
   organization, carries the LEADER's entry signature, and another org sees no
   row; no tenant trade row exists yet (the crash window);
2. `a_restarted_factory_engine_rebooks_its_entry_fill_from_the_durable_journal`
   — END TO END: the first engine mirrors with a no-op sink (link durable, no
   tenant trade row); a SECOND, fresh factory engine re-seeds from the
   PostgreSQL journal and re-books the entry fill into the acting tenant's
   `trades` with the mirror signature and the engine's figures; another org
   sees nothing;
3. `a_different_tenants_factory_engine_rebooks_nothing_from_another_tenants_journal`
   — a different tenant's fresh factory engine reads its OWN (empty) journal
   and re-books nothing; its journal stays empty.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored byte-for-byte
(sha256 verified). Log: `/home/user/b30-inverted-witness.log`. Runner:
`/home/user/run-b30-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B30 shape | the `with_copy_store(TenantCopyStore…)` binding removed from `build_copy` | **RED** exit 101 — the durability test fails (0 link rows in PostgreSQL) and the end-to-end restart test fails (0 trade rows, expected 1). The cross-tenant test stays green (it books nothing either way, as it must). |
| restored | batch 30 binding in place | **GREEN** — PG 3/0 |

W1 is the honest "before" witness: with the binding reverted, the journal is
in-process only, so it is neither durable nor readable by a restarted engine —
the pre-B30 behaviour the residual described.

## 4b. A pre-existing test-isolation flake found and fixed during coverage

The full-coverage runs surfaced TWO pre-existing test-isolation flakes, both
unrelated to this batch (neither test touches `build_copy` or any copy code):

* `sniper-suite::leader_discovery_pg::ranked_is_eligible_only_and_deterministic`
  (`b30-coverage-first-run-flake.tsv` / `.log`);
* `sniper-suite::discovery_api::the_ranked_feed_serves_persisted_scorecards_with_provenance`.

Both assert on a global TOP-N `ranked` query over `leader_stats` with a FIXED
`method_version` (`leader-score-v1`). The shared test database had accumulated
116 eligible rows scoring `>= 500` in the 7-day window, so the `LIMIT 100`
cutoff pushed the freshly-seeded `a` (score 500) out of the ranked page and
`.expect("a ranked")` panicked. They passed in batch 29 only because fewer rows
had accumulated then. (`copy_discovery_pg` uses the same query but seeds scores
of 9000/9500, so its rows always sit at the top and it is not affected.)

Fix: each test now seeds and ranks under a **per-run unique `method_version`
namespace**, so the only rows ranked are the ones it seeds. The ordering and
eligible-only assertions are unchanged and still fully exercised. Re-runs:
`leader_discovery_pg` **2/0**, `discovery_api` **8/0**.

A third, timing-sensitive flake then surfaced on a later run:
`sniper-suite::global_risk_reservation_renewal_pg::an_expired_reservation_stops_consuming_capacity_and_is_purged`
asserted the durable reservation window `(expires_at - created_at)` was within
**0.01 s** of the configured 1.0 s TTL. But `expires_at` is computed app-side
(`Utc::now() + ttl`) while `created_at` defaults to the database `now()` at
INSERT, so the measured window is the TTL minus the app→DB round-trip; under
load it read 0.966 s and the tight tolerance panicked. It had passed in batch 29
and the earlier batch-30 runs. This is also unrelated to the copy journal. Fix:
the sanity-check tolerance was widened to 0.5 s (the actual expiry behaviour is
proved by the wait-loop that follows, not by this tolerance). Re-run: **10/0**.

All three are test-only fixes; no product behaviour changed. With them in place
the integration surface is fully green (section 6).

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_durable_journal_pg` (new) | **3 / 0** |
| `sniper-suite::copy_entry_fill_restart_pg` (batch 29) | 2 / 0 |
| `sniper-suite::copy_tenant_fill_accounting_pg` (batch 27) | 4 / 0 |
| `sniper-suite::copy_policy_snapshot_pg` (batch 28) | 5 / 0 |
| `sniper-suite::tenant_module_factory_pg` | green |
| `module-copy::tenant_entry_fill_restart` | 3 / 0 |
| `module-copy::crash_recovery` | green |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 152 / 0 |
| `sniper-suite` lib (incl. the 4 new adapter tests) | 1104 / 0 |

All 10 invocations exited 0 (`run-b30-targeted.sh`). The existing factory suites
(batch 27/28/29) still pass with the durable journal bound — no regression.

Log: `/home/user/b30-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b30-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 240 targets · 1427 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN
are the five live-gated targets (two lines each): no funded wallet and no live
venue exists here, so they are recorded as NOT_RUN, never as passes. That is +1
target and +3 integration tests versus batch 29 (239 / 1424) — the new
`copy_durable_journal_pg` suite. The three pre-existing flakes (section 4b) were
fixed and their targets re-run to green via the runner's resume path; the final
`b30-full-coverage.tsv` records every one of the 240 targets passing. The
first-run flake evidence is preserved in `b30-coverage-first-run-flake.tsv/.log`.

Workspace lib tests (`run-b30-lib.sh`): **3486 passed · 0 failed** across
bot-core 902, module-copy 152, module-polymarket 185, module-sniper 256,
module-telegram 297, saas-sdk 34, sniper-suite 1104 (incl. the 4 new adapter
tests), solana-kit 556. Combined integration + lib = **4913**.

Release gates (`run-b30-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2292 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 948, product 2290,
migrations 91, test_count 3200.

Logs: `/home/user/b30-full-coverage.tsv`, `/home/user/b30-coverage-raw.log`,
`/home/user/b30-lib.log`, `/home/user/b30-final-gates.log`.

## 7. Limits — what this does NOT prove

* **The operational book must still be available.** The batch-29 re-seeding
  reads the position book; this batch makes the LINK JOURNAL durable, but a
  **cold restart with an empty operational book** still needs that book
  reconstructed from the durable ledger. That reconstruction is NOT implemented
  here and remains open.
* **The factory is still not wired into `main.rs` startup.** The single-operator
  path is untouched by the tenant module layer; `recover_after_restart` is not
  called at startup. This batch makes every factory-built engine durable (the
  tested and intended tenant path), not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The "restart" is a fresh
  factory engine over the same PostgreSQL journal in one test binary, not a
  separate host or a killed process.
* **Journal writes are best effort.** A failed write is logged + metered and
  returns `false`; it never fails the trade. A sustained backend outage would
  therefore leave gaps in the journal (the engine meters them).
* The global ledger stays deployment-scoped; the shared-pump `trades.id`
  contention limit (batch 27) and the shared-book single-mirror-per-mint rule
  are unchanged. Paper mode against a mock node: no broadcast, no venue-proven
  fees; a copy fill's `fee` remains `0.0`.

# Batch 29 — a restarted tenant copy executor re-books its OWN entry fills

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the copy crash-restart residual that B24, B27 and B28 each
recorded as a limit: *"ownership is in-process state … no crash/restart
end-to-end PostgreSQL witness."* Investigating it found a real defect in the
restart path, not just a missing test.

---

## 1. The defect

Batch 27 made the tenant sink owe an accounting row per owned fill, and seeded
**position** ownership from the tenant-scoped link journal at startup
(`spawn_tenant_projection`). But an **entry** fill is booked BEFORE the position
exists: `mirror.rs` builds the entry `Trade` with `position_id: None` and the
follower's mirror signature, publishes it, and only then creates the position.
So an entry fill is owned **only by its mirror signature**, never by a position
id (`OwnedBook::owns_fill`).

On restart the projection claimed the positions named by the link journal but
**never re-seeded the mirror signatures**. A restarted executor could therefore
re-project exits (owned by position) while silently dropping its own entry
fills — precisely the fills most likely to be in flight when the process
stopped between the broadcast and the tenant write. The tenant's entry-fill
accounting was lost on restart, even though the B27 recovery model says the
fill "is re-offered in a fresh process."

Note the link's own `entry_signature` field cannot serve here: it records the
**leader's** signature (the event being mirrored, pinned by
`event_pipeline.rs` / `intent_execution.rs`), not the follower's mirror
signature. The follower's signature lives on the **position**
(`position.entry_signature`, set in `mirror.rs`), so that is where the restart
must read it.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/tenant_executor.rs` | `spawn_tenant_projection`, when seeding from `open_links()`, now also reads each owned position from the position book and claims its `entry_signature` (non-empty) as an owned mirror signature, so the reconcile pass can re-attribute this executor's own entry fills. A position absent from the book seeds no signature (fail-closed: the projection waits for this process's own outcomes rather than guessing). |

No migration, no schema change, no new ledger posting. The durable write itself
(`RepoCopySink::record_fill` → `TenantTradeRepo::append`) is unchanged from
batch 27; this batch fixes which fills a restarted executor recognizes as its
own.

### Why this is safe

* The link journal is **tenant-scoped** (`with_copy_store` binds the tenant's
  own store), so `open_links()` returns only this tenant's positions. Reading
  each position's `entry_signature` and claiming it cannot cross-attribute:
  the signature belongs to this tenant's own mirror.
* The sink still checks the context against its own write scope before any
  database write (defense in depth), and `TenantTradeRepo::append` is
  idempotent on `trade.id` and refuses a trade id another organization owns.
* A position not present in the book seeds nothing — the projection does not
  invent ownership.

## 3. Regression suites (new)

### `crates/module-copy/tests/tenant_entry_fill_restart.rs` — 3 tests, hermetic

Real issued tenant contexts, the real staged pipeline against the scripted mock
node, a tenant-capable risk oracle. A first executor mirrors with a no-op sink
(the fill lands in the operational book + link journal, but no tenant row — the
crash window); a SECOND, fresh executor over the SAME state and journal is the
restart:

1. `a_restarted_executor_rebooks_its_own_entry_fill` — the restart re-books
   exactly the entry fill, for the bound organization, carrying the mirror
   signature that owns it;
2. `a_different_tenant_restarting_over_shared_state_books_nothing` — a
   different tenant restarting over the same shared state with its OWN empty
   journal claims no signature and books nothing;
3. `reattaching_a_sink_does_not_reoffer_an_already_booked_fill` — the ownership
   book's projected set keeps a re-attached sink from re-offering the fill.

### `crates/server/tests/copy_entry_fill_restart_pg.rs` — 2 tests, real PostgreSQL

1. `a_restarted_executor_rebooks_its_entry_fill_into_tenant_history` — **end to
   end**: live runtime row + signer binding + a `TenantModuleFactory`-built
   engine mirrors with a no-op sink (the tenant's `trades` history stays empty —
   the crash window); a second factory-built engine over the SAME state and
   journal, with the real repository sink, re-books the entry fill into the
   acting tenant's `trades` with the mirror signature and the engine's figures;
   another organization sees nothing;
2. `a_different_tenant_restarting_over_shared_state_books_nothing` — a
   different tenant's restart books nothing under its own organization.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored byte-for-byte
(sha256 verified). Log: `/home/user/b29-inverted-witness.log`. Runner:
`/home/user/run-b29-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B29 shape | the entry-signature re-seeding removed from `spawn_tenant_projection` | **RED** exit 101 — hermetic: the re-book and idempotence tests fail (`the restarted executor must re-book its own entry fill: []`); real PostgreSQL: the end-to-end re-book test fails (0 rows, expected 1). The cross-tenant tests stay green (they book nothing either way, as they must). |
| restored | batch 29 code in place | **GREEN** — hermetic 3/0, PG 2/0 |

W1 is the honest "before" witness: with the re-seeding reverted, a restarted
executor re-projects exits but drops its own entry fills — the pre-B29
behaviour the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `module-copy::tenant_entry_fill_restart` (new) | **3 / 0** |
| `module-copy::tenant_fill_accounting` | 5 / 0 |
| `module-copy::tenant_execution` | green |
| `module-copy::tenant_position_isolation` | green |
| `module-copy::crash_recovery` | green |
| `module-copy::event_pipeline` | green |
| `sniper-suite::copy_entry_fill_restart_pg` (new) | **2 / 0** |
| `sniper-suite::copy_tenant_fill_accounting_pg` | 4 / 0 |
| `sniper-suite::copy_policy_snapshot_pg` | 5 / 0 |
| `sniper-suite::tenant_module_factory_pg` | green |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 152 / 0 |
| `sniper-suite` lib | 1100 / 0 |

All 13 invocations exited 0 (`run-b29-targeted.sh`).

Log: `/home/user/b29-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b29-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 239 targets · 1424 passed · 0 failed · 10 NOT_RUN · 1675 s.**
The 10 NOT_RUN are the five live-gated targets (two lines each): no funded
wallet and no live venue exists here, so they are recorded as NOT_RUN, never
as passes. That is +2 targets and +5 tests versus batch 28 (237 / 1419) —
exactly the two new restart suites.

Workspace lib tests (`run-b29-lib.sh`): **3482 passed · 0 failed** across
bot-core 902, module-copy 152, module-polymarket 185, module-sniper 256,
module-telegram 297, saas-sdk 34, sniper-suite 1100, solana-kit 556.
Combined integration + lib = **4906**.

Release gates (`run-b29-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2289 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 946, product 2287,
migrations 91, test_count 3196.

Logs: `/home/user/b29-full-coverage.tsv`, `/home/user/b29-coverage-raw.log`,
`/home/user/b29-lib.log`, `/home/user/b29-final-gates.log`.

## 7. Limits — what this does NOT prove

* **The operational book must be available.** The re-seeding reads the position
  book and re-offers fills from the operational trade window. This is the B27
  recovery model (the fill "is in the operational book"). A **cold restart with
  an empty operational book** would additionally need that book reconstructed
  from the durable ledger/journal; that reconstruction is NOT implemented here
  and remains open. The factory also does not yet call `recover_after_restart`
  or bind a durable `CopyStore` at startup (the witness binds a shared journal
  explicitly), so end-to-end cold-restart wiring in `main.rs` is still open.
* **No multi-process / SIGKILL / partition proof.** The "restart" is a fresh
  executor over shared state and a shared journal in one test binary, not a
  separate host or a killed process.
* **The global ledger stays deployment-scoped** and the shared-pump
  `trades.id` contention limit (batch 27) is unchanged.
* **The shared-book single-mirror-per-mint rule** (batch 27/28) is unchanged.
* Paper mode against a mock node: no broadcast, no venue-proven fees; a copy
  fill's `fee` remains `0.0` ("not separately reported", not "proven free").

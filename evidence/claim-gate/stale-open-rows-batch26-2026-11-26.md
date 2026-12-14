# Batch 26 — re-verifying stale OPEN gap rows against the current tree

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, mock venues.
**No live chain, no live venue, no funded wallet.**

This batch adds **no product code**. It corrects the hand-off contract: four rows
in `GAP-MISSING-FILES.md` still described the tree as it was on 2026-11-09, and
two of them named defects that later batches had already fixed. A gap table that
understates what is closed is as misleading as one that overstates it.

Every status below was re-derived from the current source and a fresh run, not
copied from the old note.

---

## 1. Runs (all fresh, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `module-copy --test tenant_execution` | **13 passed / 0 failed** |
| `module-copy --test tenant_position_isolation` | **4 passed / 0 failed** |
| `bot-core --test risk_oracle_snapshot_pg` | **4 passed / 0 failed** |
| `module-polymarket --test builder_revenue_fills` | **8 passed / 0 failed** |
| `module-copy --test copy_platform_fee` | **12 passed / 0 failed** |

Log: `/home/user/b26-verify.log`. No `NOT_RUN` line appeared in any of them.
(`module-polymarket` has no `tenant_execution` target — that name belongs to
`module-copy`; the Polymarket tenant executor is exercised inside its own crate's
unit tests and `builder_revenue_fills`.)

## 2. Row: tenant copy shared-position projection isolation → **DONE**

**Old claim (2026-11-09):** two tenant executors sharing an in-memory `AppState`
send the same pre-existing copy position to two tenant sinks; `Position` has no
organization field and the production sink attributes it to the supplied context.

**What the tree shows now.** `Position` still has no organization column — that
part of the observation is unchanged. The leak is closed a different way: the
projection asserts **ownership** before forwarding.

* `crates/module-copy/src/tenant_executor.rs` keeps an `OwnedPositions` set.
  `claim_position` is called only where this executor produced the position id
  (`process_trade`), and both projection paths filter on `owns(&owned, &position.id)`
  — the event pump and the full-snapshot `persist_copy_positions`.
* On startup the set is seeded from the **tenant-scoped** link journal
  (`store.open_links()`); an unreadable journal seeds nothing rather than guessing.
* The Polymarket executor has the same structure, seeded from its tenant-scoped
  order journal (`store.open_orders()`), and claims ownership before its direct
  `record_position` call too.

**The old witness was inverted, not deleted.** The test that used to assert the
unsafe behaviour is now
`a_shared_app_state_position_is_projected_into_neither_tenant_sink` — a position
neither executor opened must reach **neither** sink. Its comment states the
inversion explicitly so a regression is legible.

Full two-tenant proof in `tenant_position_isolation.rs` (4/0):
`a_tenants_mirror_is_never_projected_into_anothers_book`,
`a_position_neither_executor_opened_is_projected_by_neither`,
`attaching_a_second_tenant_sink_does_not_adopt_the_first_tenants_book`,
`ownership_survives_a_restart_through_the_tenant_link_journal`.

**Residual, stated honestly:** ownership is an in-process set seeded from a
tenant-scoped journal, not a column on the position row. A store that returns
another tenant's links would seed foreign ownership; the isolation therefore
depends on the link/order journal being correctly tenant-scoped, which
`copy_cross_tenant_pg` and `tenant_scope_isolation` cover separately.

## 3. Row: risk oracle completeness and aggregate snapshot → **DONE**

**Old claim (2026-11-09):** completeness checks and the PnL aggregate use separate
statements/snapshots, so a concurrent incomplete projection can be missed.

**What the tree shows now.** `crates/core/src/db/claims.rs` reads today's realized
PnL from **one snapshot**: it opens a transaction and issues
`SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY` before any read, so
every statement in that transaction sees the snapshot taken at its first read.
Any failure to open or pin the snapshot fails closed rather than falling back to
autocommit reads. Proven by `risk_oracle_snapshot_pg` (4/0).

## 4. Row: requested copy `tenant_executor.rs` → **PARTIAL** (re-scoped)

**Old claim:** "OPEN … policy freeze and confirmed-fill ledger integration missing."

The file **exists** (737 lines) and is exercised by `tenant_execution` (13/0) and
`tenant_position_isolation` (4/0). The two named integrations were re-checked
against the source rather than assumed:

* **Policy freeze.** There is no `freeze`/`frozen`/`policy_snapshot` symbol in the
  file. What it does instead: `process_trade(trade, feed, cfg)` takes the config as
  a **per-call snapshot** and applies it (`sync_leaders(cfg)`) before evaluating,
  then passes the same `cfg` into `process_event`. The decision therefore cannot
  drift mid-call. This is equivalent in effect to a freeze, but it is **not** a
  persisted frozen-policy artifact like Polymarket's `OrderSignal`, so the original
  request is not literally satisfied.
* **Confirmed-fill ledger integration.** The tenant executor does not post fills
  itself. Fills are booked once by the shared engine
  (`mirror.rs` → `state.record_trade`), which is the accounting ledger
  (`copy_platform_fee` asserts on `state.ledger().events()` and
  `bot_core::accounting::EventKind`). A single posting path is deliberate — a second
  post from the tenant executor would double-count. There is, however, **no test
  that asserts a tenant-executed copy fill reaches the accounting ledger under the
  right organization**; that assertion is the missing piece.

Status stays PARTIAL with those two precise residuals instead of a vague "missing".

## 5. Row: requested Polymarket `tenant_executor.rs` reconciliation → **PARTIAL** (re-scoped)

The file **exists** (906 lines) with the same ownership-filtered projection.
`builder_revenue_fills` (8/0) proves exact rational maker/taker fee estimation and
per-fill comparison against a mock CLOB fill, attributed once.

**What is still missing:** `builder_revenue.rs` contains no posting path — no
`EventKind::Fee`, no recognition call. Builder revenue is **estimated and compared,
never recognized** in the accounting ledger. That matches the existing
`realized-revenue-batch4-2026-11-26.md` note: the realized-revenue poster (0081)
exists, but Polymarket has no proven builder-fee evidence path, so nothing is wired
to it. Closing this needs venue-proven builder fees, which is an external
dependency, not a code change.

## 6. Contract gates

Because **no product code changed**, the batch-25 full-coverage result still stands
(233 targets, 1400 passed / 0 failed, 10 NOT_RUN) and was **not** re-run here —
claiming a fresh full run would be false. What DID change is the documentation and
manifest surface, so those contracts were re-proved:

**Release gates** (`run-b26-final-gates.sh` → `b26-final-gates.log`): **13 / 13 exit 0**
— fmt, fmt --check, clippy `--workspace --all-targets -D warnings`, generate-stats,
sync-doc-stats, regen-open-remaining, regen-snapshot-manifest, update-release-manifest,
verify-package-clean, verify-migration-graph, audit-test-env-guards,
export-openapi --check, check-protocol-drift.

**Document / manifest contract suites**, re-run after the edits:

| Suite | Result |
|---|---|
| `batch6_transaction_readiness` | 12 / 0 |
| `release_manifest_integration` | 4 / 0 |
| `buyer_package_integration` | 3 / 0 |

Inventory after regeneration: **139 rows — DONE 82 / OPEN 3 / PARTIAL 38 / other 16**.
The three remaining OPEN rows are Helm/base image digests (external registry),
Polymarket builder order and revenue (external venue evidence), and exhaustive
repository review (not establishable from inside the repo).

## 7. What this batch does NOT establish

* It adds no product code and fixes no defect. Its value is that the gap table now
  matches the tree.
* "DONE" above means the named defect is closed **and re-proven locally**. It does
  not mean the surrounding feature is exhaustively verified.
* The tenant-isolation proof is still in-process with mock sinks plus a real
  database for the journal scoping; there is no multi-host or live-tenant proof.
* Polymarket builder revenue recognition remains blocked on an external venue
  evidence path, and no amount of local testing substitutes for it.
# Claim gate — Part A batch 22 (money-path correctness), 2026-11-26

Scope: the last six PART-A gaps — **A026** (platform revenue ledger),
**A027** (risk-oracle snapshot atomicity), **A029** (global reservation
renewal), **A045** (tenant copy position isolation), **A046** (copy buy
pre-broadcast fencing), **A051** (builder revenue from fills), **A124**
(platform revenue API), **A125** (journal append failure), **A126**
(ambiguous module-control write), **A127** (HA startup readiness) — plus an
executed re-confirmation of **A113 / A114 / A128 / A130 / A131**.

Tree: `d9891d6`, no commits. Every number below comes from a command that was
actually run in this workspace. Nothing is inferred from a file existing, and
no env-gated suite is reported as passed unless its `NOT_RUN` line was absent
under `--nocapture`.

Environment for every gate:

```sh
. "$HOME/.cargo/env"
export CARGO_INCREMENTAL=0 RUST_MIN_STACK=16777216
export POSTGRES_URL="postgres://postgres:postgres@127.0.0.1:5432/bot_pg"
export REQUIRE_POSTGRES=1          # where the suite supports it
cargo test -p <crate> --test <name> -j 2 -- --test-threads=1 --nocapture
```

PostgreSQL 17 (cluster `postgresql-test-server-c2a9736c`), migration high water
**0090**. No live chain was contacted and no venue order was sent: every
broadcast in this batch went to a scripted local mock.

## 1. Result table

| ID | Harness | Result |
|---|---|---|
| A026 | `crates/core/tests/platform_revenue_ledger_pg.rs` | **6 / 0** (PG) + unit **7 / 0** |
| A027 | `crates/core/tests/risk_oracle_snapshot_pg.rs` | **4 / 0** (PG); `positions_cross_tenant_pg` **13 / 0** |
| A029 | `crates/server/tests/global_risk_reservation_renewal_pg.rs` | **5 / 0** (PG) |
| A045 | `crates/module-copy/tests/tenant_position_isolation.rs` | **4 / 0**; copy `tenant_execution` **13 / 0**, poly `--lib` **1 / 0** |
| A046 | `crates/module-copy/tests/copy_buy_prebroadcast_fencing.rs` | **8 / 0** |
| A051 | `crates/module-polymarket/tests/builder_revenue_fills.rs` | **8 / 0** |
| A124 | `crates/server/tests/platform_revenue_api.rs` | **8 / 0** (PG) |
| A125 | `crates/server/tests/persist_append_failure.rs` | **7 / 0** (hermetic, 3.67 s) |
| A126 | `crates/server/tests/module_control_ambiguous_write.rs` | **4 / 0** (PG, 0.48 s) |
| A127 | `crates/server/tests/ha_startup_readiness.rs` | **7 / 0** (0.10 s) |
| A113 | `crates/server/tests/token_detail_pg.rs` | **4 / 0** (PG, re-run) |
| A114 / A131 | `crates/server/tests/wallet_tracker_pg.rs` | **5 / 0** (PG, re-run) |
| A128 | `crates/server/tests/telegram_panel_port.rs` | **5 / 0** (PG, re-run) |
| A130 | `crates/server/tests/discovery_api.rs` | **8 / 0** (5 hermetic + 3 PG, re-run) |

Part A ledger after this batch: **DONE 167 · REFUSED 3 · RUN 1 = 171**, with
**0 MISSING and 0 PARTIAL** (`PART-A-REQUIREMENTS-LEDGER.md`, rendered from
`part_a_rows.json`). The three REFUSED entries (A059, A060, A066) stay refused
under repo rule 4 — unverified venue layout/endpoint, no owner credentials.
A159 remains an owner action.

## 2. Defects found and fixed in this batch

These are behaviour changes, not new tests over unchanged code.

**2.1 A026 — micro-unit rounding and INT8 decode.** `platform_revenue.rs`
mixed float micros with `SUM(fee_micros)` decoded as INT4. Added `db_micros()`
(chrono `round_subsecs(6)`) and an explicit `::bigint` cast, so a fee sum can
neither overflow nor lose sub-microsecond ordering.

**2.2 A027 — two snapshots for one decision.** `db/claims.rs` read
completeness and the realized sum in separate transactions; a fill landing
between them made an incomplete day look complete. Both reads now share one
`REPEATABLE READ READ ONLY` transaction. `opened_at` is immutable, which the
first draft of the harness got wrong — the test was rewritten rather than the
subject weakened.

**2.3 A029 — degraded latch.** `global_risk/engine.rs` now latches a degraded
state and writes a `journal_write_failed` audit instead of silently continuing
after a reservation-journal failure.

**2.4 A045 / limitation #22 — projection ownership.** Both tenant executors
(`module-copy`, `module-polymarket`) claim only the positions they opened and
seed that set from their own recovery; the projection pump forwards only claimed
ids. The inverted witness (ownership removed) reproduces the old
cross-attribution, so the passing assertions are not vacuous.

**2.5 A046 — guard vetoes were invisible in the tenant counters.** Both
`module-copy/src/tenant_executor.rs` and `module-sniper/src/tenant_executor.rs`
classified a tenant broadcast-guard veto by searching the rejection detail for
the prose `"tenant broadcast denied"`. **No producer emits that string any
more**: the guard returns `TenantBroadcastDeny::detail()`, which leads with a
stable machine label (`runtime_fenced:`, `signer_inactive:`, …). Every veto was
therefore counted as an ordinary rejection and `guard_denied` stayed **0**
forever — a security-relevant refusal hidden in the noise.

Fix: `solana_kit::tenant_broadcast_guard::is_tenant_broadcast_denial()` keyed on
the published `TENANT_DENY_LABELS`, used by both modules. Two new unit tests
guard the drift (`deny_labels_cover_every_variant` constructs every variant and
fails if a new one is not published; `ordinary_failures_are_not_guard_vetoes`
keeps the classifier from matching prose). Two previously **vacuous** negative
assertions (`solana-kit/tests/tenant_signing_boundary.rs`,
`module-sniper/tests/tenant_execution.rs`) now use the classifier.

Regression after the fix: solana-kit guard unit **13 / 0**,
`tenant_signing_boundary` **11 / 0**, sniper `tenant_execution` **6 / 0**, copy
`tenant_execution` **13 / 0**.

## 3. What the new harnesses actually prove

**A046 — `copy_buy_prebroadcast_fencing` (8).** A live positive control really
reaches the mock node, so the refusals mean something. A PAPER pipeline
snapshot cannot broadcast through a LIVE executor, and a LIVE snapshot cannot
upgrade a PAPER deployment (the disagreement is produced deterministically by
passing the snapshot, not by racing a reload). An engaged kill switch refuses;
withdrawing `allow_live_trading` stops the broadcast and the resulting
simulation is never booked as live exposure. A runtime rotated *after* the
executor was constructed, and a signer binding revoked after construction, are
both refused at the last gate with a named `runtime_fenced` / `signer_inactive`
veto and a non-zero `guard_denied`; restoring the binding lets the next mirror
through. An unreachable fence is a refusal, never a pass.

**A051 — `builder_revenue_fills` (8).** Fills come from the real pipeline
against the mock CLOB (signed POST → status polling → durable fill journal).
Each confirmed fill is estimated once; re-polls and terminal re-polls add
nothing; a redelivered match keeps one identity; a duplicate or blank fill id
fails closed instead of inflating a total; a restart replay over the same
durable journal attributes nothing again; an unobserved fee stays
`MissingObservation`; an out-of-bounds observation is a `Mismatch`; the
liquidity role — not buy/sell — selects the rate, and out-of-program rates are
refused even through the public fields.

*Boundary, stated plainly:* the module **estimates and compares**; it does not
post a ledger entry, query the venue, verify settlement or prove payment. So
"revenue posted once" is proved as **attributed once / posted never** — the last
test asserts the fill path emits no posted/collected-revenue artifact and calls
no builder/payout endpoint. A posting ledger for builder fees does not exist and
is not claimed.

**A125 — `persist_append_failure` (7).** Real `JournalPump::spawn` on the real
event bus, temp-dir storage. A blocked journal parks the payload after 3
attempts with the OS error; the money row is parked separately while
`events.jsonl` stays intact; the pump keeps writing later records; an
8 000 + 512 event flood produces an explicit `gap` / `consumer_lagged` with
`skipped_events > 0` and **no fabricated row**; shutdown writes or parks its
last words; with both files unwritable the pump stays alive and recovers.

*Harness lesson:* `spawn` subscribes inside the spawned task, so publishing in
the same tick loses the event. Every spawn is followed by a 50 ms
`subscribed()` await. The dead-letter file is `journal-dead-letter.jsonl`
(`storage::DEAD_LETTER_FILE`), and `Store::load_events()` returns
`Vec<AppEvent>`, not JSON.

**A126 — `module_control_ambiguous_write` (4).** Commit-phase failure is
injected with a `DEFERRABLE INITIALLY DEFERRED` constraint trigger, so the write
fails exactly where a real commit would: the outcome is `OutcomeUncertain`
(`applied: null`, `uncertain`), **0 durable rows**, and removing the injection
lets a retry apply the pause. A statement-phase `BEFORE` trigger stays a
definite `not_applied`. An uncertain write never becomes a replayable
idempotent outcome: the claim goes `Fresh → InFlight → (release) Fresh → Replay`
verbatim, and a different fingerprint is a `Conflict`. A closed pool before the
write is a definite `Backend`, not uncertainty.

**A127 — `ha_startup_readiness` (7).** Real `router` + `sample_once` + `/ready`.
Proven recovery answers 200. An unreadable accounting journal, an unreadable
kill-switch journal, an unavailable HA store, an unexplained ledger gap, a
worker that never recovered, and invalid/pending journal events each answer
**503 naming the blocker**; every case returns to 200 once the cause is fixed,
so the gate is not permanently stuck.

## 4. Full regression after the batch (not just the new harnesses)

Batch 22 changed SHARED code — the tenant broadcast guard, both tenant
executors, `claims.rs`, `global_risk/engine.rs`, `platform_revenue.rs`,
`module-copy/src/lib.rs` — so the workspace was re-run, not only the new files.

| Gate | Result |
|---|---|
| `cargo test --workspace --lib` | **3467 passed · 0 failed · 0 ignored** (core 897, copy 144, poly 185, sniper 255, telegram 297, saas-sdk 34, server 1099, solana-kit 556) |
| Targeted integration, 28 harnesses | **214 passed · 0 failed** |
| `cargo fmt --all -- --check` | exit **0** |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit **0** (re-checked for `sniper-suite` after the last harness edit) |
| Packaging / contract gates (10) | **all exit 0** |

Packaging detail: snapshot manifest **2188 files**; product files **2266**
(rust 933, docs 182); `verify-package-clean` **CLEAN** over 2267 files (no
binaries, oversized files, secrets, forbidden trees or licence problems);
migration graph **90 contiguous**, high water **0090**; env-guard audit **OK**
(88 guarded); `export-openapi --check` current, **213 paths**, contract tests
**7/0**; `check-protocol-drift` **STATIC_OK**.

The 28 integration harnesses: core `platform_revenue_ledger_pg` 6,
`risk_oracle_snapshot_pg` 4, `positions_cross_tenant_pg` 13,
`accounting_reconcile_offsetting_pg` 3, `db_integration` 33; solana-kit
`tenant_signing_boundary` 11; copy `tenant_execution` 13,
`tenant_position_isolation` 4, `copy_buy_prebroadcast_fencing` 8,
`crash_recovery` 3, `event_pipeline` 7; sniper `tenant_execution` 6; poly
`builder_revenue_fills` 8, `order_lifecycle` 11, `reconciliation` 8,
`crash_recovery` 7; server `ha_startup_readiness` 7, `persist_append_failure` 7,
`module_control_ambiguous_write` 4, `module_control_idempotency_pg` 6,
`platform_revenue_api` 8, `global_risk_reservation_renewal_pg` 5,
`telegram_panel_port` 5, `wallet_tracker_pg` 5, `token_detail_pg` 4,
`discovery_api` 8, `kill_switch_flow` 8, `user_session_management` 2.

Scripts: `run-b22-gates.sh`, `run-b22-packaging.sh`; full logs
`b22-lib.log`, `b22-integration.log`, `b22-gates.log`, `b22-packaging.log`
(workspace root, outside the shipped tree).

### 4.1 Why the integration run is targeted, stated plainly

`cargo test --workspace --tests` was attempted first and **stopped**: this
sandbox has 228 integration targets whose debug binaries are 50–125 MB each,
against ~2 GB of free disk and ~2 GB of RAM. Building them all cannot fit. The
attempt was aborted before the disk filled, 37 stale test executables were
removed to reclaim 1.34 GB, and the run was narrowed to every harness that
touches code this batch changed, plus the PostgreSQL suites and the server
control/session flows. **The remaining integration targets were not run in
this batch** and no claim is made about them.

### 4.2 A second real defect the regression found: the A029 suite was not re-runnable

On the full re-run, `global_risk_reservation_renewal_pg` failed **3 passed / 2
failed** — the same suite that had passed 5/0 earlier in the batch. Both
failures were `assert_eq!(engine.restore().await, 0)` returning **1**.

Cause: `restore()` restores **kill switches**, not reservations, and the plane
is deployment-wide. The kill-switch test engages a durable operator stop and
then `release()`s it — but release clears the flag and **keeps the row**. The
first run therefore left a row that the *next* run restored, so the suite
passed once and failed forever after against the same database.

Fix: `reset_switch_plane()` brings the durable plane to a known-empty state at
the start of the two tests that assert a clean plane, and the kill-switch test
clears it again at the end, so the suite leaves the database as it found it.
This does not weaken the proof — the tests that need a persisted stop still
engage one themselves and prove it survives a restart. Verified by running the
suite **twice in a row against the same database: 5/0 and 5/0**.

## 5. Full integration coverage — every target, not a sample

The targeted run in §4 was a disk concession, not a stopping point. A
disk-bounded runner (`run-b22-full-coverage.py`) then built **one target at a
time, ran it, recorded the real result and deleted its binary** before moving
on, so peak disk stayed at one extra binary. **All 228 integration targets
ran.**

| | |
|---|---|
| Integration targets | **228 / 228** |
| Tests passed | **1382** |
| Tests failed | **0** |
| `NOT_RUN` lines | **10**, in 5 live-gated targets (see below) |
| Workspace library suite | **3467 / 0 / 0** |
| Combined | **4849 passing assertions, 0 failures** |

Raw per-target output: `b22-coverage-raw.log`; machine-readable table:
`b22-full-coverage.tsv` (crate, target, exit, passed, failed, ignored, NOT_RUN
count, seconds). Both live outside the shipped tree.

Services were brought up to the repo's CI convention rather than skipping what
needed them: **Redis 8.0.2** was installed and started (so `redis_integration`
20/0, `distributed_integration` 4/0, `claim_stress` 12/0 and
`redis_saas_integration` 5/0 really ran), and PostgreSQL gained the roles the
suites document — `sniper` (LOGIN, may CREATE DATABASE), `sniper_app`
(member of `bot_app`, NOBYPASSRLS) and `sniper_system` (member of `bot_system`,
BYPASSRLS), with `bot_app`/`bot_system` kept **NOLOGIN** group roles, plus a
dedicated empty `bot_migrations` database for the clean-migration contract.

**Live-gated targets stayed refused.** `live_funded_preflight`,
`live_latency_probe`, `live_polymarket_roundtrip`, `live_pumpfun_roundtrip` and
`live_pumpswap_roundtrip` each printed two `NOT_RUN` lines and are recorded as
such — never as passes. `SOLANA_KEYPAIR`, `RPC_URL`, `LIVE_POLYMARKET`,
`VAULT_TOKEN`, `VAULT_TRANSIT_KEY` and `PROTOCOL_DRIFT_LIVE` were deliberately
**unset** for the whole sweep, so nothing in it could reach a public network.

### 5.1 What full coverage found that sampling had missed

Four targets failed. None was a defect in the batch-22 feature code; all four
were staleness or isolation problems that selective gates had never reached.

1. **`batch6_transaction_readiness` — the docs pin was 13 documents behind.**
   The contract pins `ls docs/*.md` at **169**; the tree has **182** after
   batches 19–22. The file's own convention is that bumping the pin is "the
   deliberate act of acknowledging the new document set", with a dated note.
   Bumped to 182 with that note. This test had been failing unnoticed since the
   pin was last touched on 2026-11-09.
2. **`batch6_transaction_readiness` — two work items were glued into one table
   row.** `GAP-MISSING-FILES.md` had two physical lines each holding TWO rows
   joined by ` || ` (the first row lost its trailing pipe, the second its
   leading one). `scripts/regen-open-remaining.py` un-glues them and counted
   **139** work items; the contract test counts physical rows and counted
   **137**, so the inventory's "সব 139 টি সারি" appendix could never match.
   The **source table** was repaired (two proper rows), not either checker:
   both now agree on 139, and the inventory was regenerated.
3. **`rls_coverage` / `rls_isolation` — environment, not code.** `rls_coverage`
   asserts `bot_app`/`bot_system` are NOLOGIN group roles; an earlier setup step
   in this session had made them LOGIN. Restored to NOLOGIN. `rls_isolation`
   asserts the base connection role is `sniper` (it checks that `SET LOCAL ROLE`
   resets on commit); it now runs with `POSTGRES_URL` naming that role. Both
   pass: 1/0 and 1/0.
4. **`strategy_lifecycle` — the same isolation class as A029.**
   `BacktestWorker::run_once` claims the **deployment-wide** queue, so queued
   rows left by earlier runs were claimed too and `processed` was **3** where
   the test asserted **1**. The harness now retires pre-existing queued rows
   (status → `cancelled`, nothing deleted) before creating its own run.
   Verified re-runnable: **2/0 and 2/0** on consecutive runs against the same
   database.

After the fixes every one of the 228 targets is green, and the two isolation
fixes were each proved by running the suite twice in a row.

## 6. Limits that remain open

* **No live chain, no live venue.** Every broadcast here went to a scripted
  mock. Live Solana / Polymarket execution stays `NOT_RUN` (limitations #59,
  #60, #61).
* **Local database only.** PostgreSQL 17 on localhost proves the repository and
  RLS contracts; it does not establish a buyer production cluster.
* **Limitation #22** is now EXECUTED locally, but the core `Position` still has
  no tenant column: any *other* consumer of a shared position-bearing
  `AppState` must enforce its own scope.
* **Limitation #44** is EXECUTED locally for snapshot atomicity; the lifecycle
  sink still cannot report a write failure, separator-based intent ids remain
  ambiguous, and historical durable rows are not repaired.
* **Builder-fee posting** does not exist (see §3, A051). No payout, settlement
  or cash-collection claim is made anywhere in this batch.

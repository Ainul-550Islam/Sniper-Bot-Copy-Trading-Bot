# Claim gate — Part A batch 21 (money-path correctness), 2026-11-26

Scope: **A028** (offsetting accounting mismatches flagged), **A035**
(speculative fills never booked; version-guarded copy marks), **A111**
(module-control idempotency token + read-back).

Tree: `d9891d6`, no commits. Every number below comes from a command that was
actually run in this workspace; nothing is inferred from a file existing.

## 0. What changed about the evidence itself

Previous batches reported the PG-gated harnesses as `NOT_RUN` because the
sandbox had no PostgreSQL. This batch **installed PostgreSQL 17.12**
(`apt-get install postgresql-17`, cluster started with
`postgres -D /var/lib/postgresql/17/main -c port=5432`) and ran them for real.

That immediately falsified a claim the static gates had been making: the
migration chain **could not be applied at all**. Six defects were found and
fixed (§4). Live-chain execution remains `NOT_RUN` — no transaction was
broadcast and no venue was contacted.

## 1. A028 — offsetting mismatches

**Gap.** The quantity comparison is per aggregate scope
`(module, venue, wallet, strategy, asset, quote, mode)`. Two module positions
inside ONE scope whose errors are equal and opposite leave that total
unchanged: +50 on one, −50 on the other, Σ 200 on both sides. `quantity_mismatch`
stayed silent while both positions were wrong. The word "offsetting" appeared
nowhere in the codebase.

**Implementation.** `crates/core/src/accounting/reconcile.rs`
* new closed-set kind `AccountingFindingKind::OffsettingMismatch`
  (`offsetting_mismatch`), `ALL` grown 8 → 9, `as_str`/`parse`/`Display` covered;
* `ledger_qty_by_position()` replays inventory-moving events per `position_id`
  using the SAME kinds, the SAME default side and the SAME sell clamp as
  `PositionBook::apply`, in journal (slice) order — re-sorting by timestamp
  would reorder same-instant events and clamp a sell against the wrong running
  quantity;
* `offsetting_in_scope()` runs only when the scope total already agrees,
  requires ≥ 2 candidate positions and a net delta within tolerance, and emits
  one finding per position with its counterparts named. A one-sided error, or
  deltas that do not cancel, stay with the aggregate check so one fact is never
  counted twice. `action = "reported"`; nothing is repaired.
* `crates/core/migrations/0089_offsetting_mismatch_kind.sql` widens the 0015
  CHECK from eight kinds to nine, discovering the constraint by column
  (attnum) as 0086 does. Without it the INSERT is rejected and the finding
  would exist only in one replica's RAM.

**Unit proof.** `cargo test -p bot-core --lib accounting::reconcile`
```
test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 868 filtered out
```
7 new tests in `offsetting_tests`, including the oversell-clamp witness and
"two wallets' offsetting pairs keep four distinct journal identities".

**Real PostgreSQL proof.** `POSTGRES_URL=… cargo test -p bot-core --test accounting_reconcile_offsetting_pg -- --test-threads=1 --nocapture`
```
running 3 tests
test a_one_sided_error_still_journals_the_aggregate_mismatch ... ok
test an_in_sync_scope_journals_no_offsetting_finding ... ok
test offsetting_positions_are_flagged_and_journaled_to_postgres ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```
Read back with `psql`, not with the store's cache:
```
        kind         | count
---------------------+-------
 offsetting_mismatch |     2
 quantity_mismatch   |     1

      id      |        kind         |  pos   | expected | actual |  action
--------------+---------------------+--------+----------+--------+----------
 acf_f2c8845a | offsetting_mismatch | f810-a |      150 |    100 | reported
 acf_71d36e02 | offsetting_mismatch | f810-b |       50 |    100 | reported

 accounting_recon_findings_kind_check | CHECK ((kind = ANY (ARRAY[
   'missing_ledger_entry','duplicate_ledger_entry','position_mismatch',
   'quantity_mismatch','fee_mismatch','pnl_mismatch','orphan_accounting_event',
   'unresolved_financial_event','offsetting_mismatch'])))
```
The harness also asserts a second reconcile run reports the same two findings
but journals **no** new row (`seen_findings` dedup), and that exactly one row
exists per finding identity.

## 2. A035 — version-guarded marks, no speculative auto-exit

**Gap 1.** `crates/module-copy/src/exit.rs` read a position, spent an RPC round
trip in `mark_price_sol`, then `upsert_position`ed the whole pre-RPC snapshot
with the new mark attached — restoring the OLD `qty`, `cost_basis` and `status`
over whatever a mirrored fill, a partial exit or the reconciler had committed.

**Gap 2.** `crates/module-copy/src/reconcile.rs` gated `MirrorExit` on an
ambiguous previous EXIT but not on an ambiguous ENTRY, so a position whose
entry was still live in the execution ledger (`EntryFate::Unknown`) could be
market-sold for tokens the chain may never have delivered.

**Implementation.**
* `Position.version` (in-process optimistic token, `#[serde(default)]`, not a
  persisted column) advanced by every state write: `upsert_position`,
  `with_position`, `Position::close`;
* `AppState::mark_position_versioned(id, expected_version, mark) -> PositionMark`
  compares and writes under ONE lock. Variants: `Applied`, `Stale(live)`,
  `Closed(live)`, `NotFound`, `Invalid`. `trailing_high_water` is
  `max(live, mark)`; a terminal position is never re-marked; a non-finite or
  non-positive price is refused without advancing the version. The
  `PositionUpdate` event is published after the lock is released, exactly as
  `upsert_position` does;
* `exit.rs` uses the guard, rebases ONCE onto the live version, decides on the
  live record, and `continue`s when the position closed mid-flight;
* `reconcile.rs` computes `ambiguous_entry` from `ledger_by_sig` and requires
  `auto_exit && !unresolved_exit && !ambiguous_entry` before suggesting
  `MirrorExit`.

**Proof.**
```
cargo test -p bot-core --lib state::mark_version_tests
test result: ok. 7 passed; 0 failed; 0 ignored; 889 filtered out

cargo test -p module-copy --lib reconcile
test result: ok. 9 passed; 0 failed; 0 ignored; 135 filtered out
```
The 7 core tests pin: applied-on-current-version, stale-refused-and-unchanged,
rebase-preserves-the-concurrent-fill, high-water-never-falls,
closed-never-re-marked, missing/invalid-refused-without-version-bump, and
every-state-write-advances-the-version. The 3 new copy tests pin
ambiguous-entry-blocks-auto-sell, confirmed-entry-still-mirrors, and
both-ambiguities-block.

## 3. A111 — idempotency token + authoritative read-back

**Gap.** `module_controls.rs` had zero hits for `idempot|read.?back|token`.
Every retry of a timed-out pause was a NEW write: `version` advanced again,
`updated_at`/`updated_by` were restamped, and the audit trail showed several
operator actions where the operator performed one.

**Implementation.**
* `crates/core/migrations/0090_module_control_idempotency.sql` —
  `tenant_module_control_idempotency (organization_id, module, token)` PK,
  `request_fingerprint`, nullable `outcome` + `completed_at` with
  `CHECK ((outcome IS NULL) = (completed_at IS NULL))`, token length 1–128,
  RLS enabled AND forced, grants to `bot_app`/`bot_system`;
* store: `claim_control_token` (INSERT … ON CONFLICT DO NOTHING RETURNING, then
  a fingerprint/outcome read), `record_control_token`, `release_control_token`
  (only an in-flight row is ever removed). Memory mode keeps the same state
  machine and `is_durable()` still reports the truth;
* `module_controls.rs`: `idempotency_token(headers, body)` (header wins; a
  present-but-unusable value becomes `""` so it is refused, never ignored),
  `validate_idempotency_token` (1–128 visible ASCII), `action_fingerprint`
  (SHA-256 of kind + reason, excluding actor/time so a retry is the same
  intent), claim → write → read-back → record ordering, `replayed_response`,
  `409 idempotency_token_reused`, `409 idempotency_action_in_flight`,
  `409 module_control_state_changed`;
* `read_back_control()` re-reads the authoritative row and compares it with the
  intent; every response carries `control_result.read_back` and `confirmed`.
  A read-back error keeps `applied: true` but `confirmed: false` with an
  explicit UNCONFIRMED detail; a disagreement is a 409, not a clean success.
  GAP 124's `applied: false` / `applied: null` distinction is unchanged;
* all three handlers (`sniper.rs`, `copy.rs`, `polymarket.rs`) extract and pass
  the token; OpenAPI documents the header, the body field, the 409s and the
  `read_back`/`idempotency` objects.

**Proof.**
```
cargo test -p sniper-suite --lib module_controls
test result: ok. 10 passed; 0 failed; 0 ignored; 1089 filtered out

POSTGRES_URL=… cargo test -p sniper-suite --test module_control_idempotency_pg -- --test-threads=1 --nocapture
running 6 tests
test a_retry_replays_the_outcome_without_a_second_write ... ok
test an_in_flight_claim_blocks_a_second_writer_until_released ... ok
test the_migration_refuses_a_claim_that_pretends_to_be_complete ... ok
test the_read_back_returns_the_committed_row ... ok
test the_same_token_with_a_different_action_is_a_conflict ... ok
test tokens_are_scoped_per_tenant_and_per_module ... ok

test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```
The central assertion is durable: after a replayed retry
`SELECT version FROM tenant_module_controls` is still `1`, while an untokened
second write advances it to `2`. `psql` after the run:
```
   module   |       token        | recorded | completed
------------+--------------------+----------+-----------
 copy       | conflict-…         | t        | t
 copy       | conflict-other-…   | f        | f
 copy       | shared-…           | f        | f
 polymarket | flight-…           | t        | t

 claims | recorded
--------+----------
     14 |        6
```
In-flight claims are visibly in flight; nothing pretends to be complete.

## 4. Defects the real database exposed (all fixed)

| # | Defect | Why static gates missed it | Fix |
|---|---|---|---|
| 1 | `0085_leader_stats.sql` used `window` as a column name. `WINDOW` is reserved, so the whole `CREATE TABLE` was a syntax error and **the migration chain could not be applied to any real database**. | `verify-migration-graph.sh` checks numbering and two table names, never parses SQL; every PG harness was skipping. | Column renamed `stat_window` (API field stays `window`); `db/leader_stats.rs` INSERT/ON CONFLICT/SELECT/WHERE updated. |
| 2 | `row_to_stats` decoded `sample_size`, `min_samples`, `win_count`, `loss_count`, `wash_excluded` as `i64`, but 0085 declares them `integer` (INT4). sqlx refuses the mismatch, so **every `ranked()` / `get()` call failed** against a real database. | The decode is only exercised by PG-gated harnesses. | Decoded as `i32`; BIGINT columns stay `i64`. |
| 3 | `market_trade_legs_pg.rs` raw SQL ended `…"numeric')""#` — a stray quote produced `unterminated quoted identifier`. | The harness never ran. | Removed the stray quote. |
| 4 | `wallet_tracker` wrote a nanosecond `Utc::now()` into `timestamptz` (microsecond resolution), so a caller comparing the cursor it wrote with the one it read saw two values for one fact. | Memory-mode tests never round-trip through SQL. | `cursor_instant()` truncates to whole microseconds before the write; the harness builds cursors at storage resolution. Ordering is unaffected (the cursor advances on `slot`). |
| 5 | `token_detail_pg.rs` gave a gap placeholder a real bucket's high/low range, which `Candle::validate` correctly refuses; and its paging expectation was globally descending while the contract is page-ascending with a backwards walk. | The harness never ran. | Helper makes a gap flat; expectation is `[3,4] → [1,2] → [0]` plus a uniqueness assertion. |
| 6 | `telegram_panel_port.rs` still asserted the pre-batch-20 "every view refuses" shape after batch 20 wired the read views; and its referral code was 33 characters against `^[A-Z0-9_-]{4,32}$`. | The suite was `POSTGRES_URL`-gated and had never run. | Test renamed `read_views_serve_real_state_while_unwired_capabilities_refuse` and asserts the real contract (reads `Ok`, no-OMS `open_orders` `Unavailable`, custody/control/billing refuse); code truncated to 29 characters. |

## 5. Full gate run (final state)

Library suites — `cargo test --workspace --lib -- --test-threads=2`,
`RUST_MIN_STACK=16777216`:

| Crate | Passed | Failed |
|---|---|---|
| bot-core | 896 | 0 |
| module-copy | 144 | 0 |
| module-polymarket | 185 | 0 |
| module-sniper | 255 | 0 |
| module-telegram | 297 | 0 |
| saas-sdk | 34 | 0 |
| sniper-suite | 1099 | 0 |
| solana-kit | 554 | 0 |
| **Total** | **3464** | **0** |

(bot-core 882 → 896 = +7 offsetting +7 mark; module-copy 141 → 144 = +3
reconcile; sniper-suite 1093 → 1099 = +6 module-controls.)

Integration harnesses, all with `POSTGRES_URL` set — **81 tests, 0 failures**:

| Harness | Tests |
|---|---|
| core `accounting_reconcile_offsetting_pg` | 3 |
| core `accounting_retry_postgres` | 1 |
| core `copy_discovery_pg` | 3 |
| core `market_candles_pg` | 4 |
| core `broadcast_reservation_sweep_pg` | 2 |
| core `migrations_apply_clean` | 1 |
| server `module_control_idempotency_pg` | 6 |
| server `tenant_kill_switch_pause_pg` | 1 |
| server `leader_discovery_pg` | 2 |
| server `discovery_refresh_pg` | 3 |
| server `market_trade_legs_pg` | 4 |
| server `wallet_tracker_pg` | 5 |
| server `token_detail_pg` | 4 |
| server `discovery_api` | 8 |
| server `multi_replica_durable_state` | 13 |
| server `telegram_panel_port` | 5 |
| server `accounting_production_retry_postgres` | 1 |
| server `ledger_conflict_repair_postgres` | 2 |
| copy `dedup_journal_postgres` | 1 |
| copy `intent_journal_identity_pg` | 2 |
| copy `crash_recovery` | 3 |
| copy `event_pipeline` | 7 |

`migrations_apply_clean` requires a **separate disposable** database and
refuses `POSTGRES_URL` by design; it was run with
`POSTGRES_MIGRATION_URL=…/bot_mig_clean` and passed.

Static and contract gates:

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `scripts/export-openapi.sh` | contract **2.4.0**, **213 paths** |
| `scripts/check-rls-coverage.sh` | **PASS** — local PostgreSQL 17, 99 tenant tables FORCE RLS, **migrations applied twice** (previously `NOT_RUN`) |
| whole chain `0001`–`0090` via `psql -v ON_ERROR_STOP=1` | applies cleanly, 131 tables |

## 6. What is NOT proven

* **Live chain / venue execution: `NOT_RUN`.** No transaction was broadcast,
  no RPC endpoint was traded against, no venue order was placed. The mark
  guard is proven against concurrent in-process writers, not against a real
  Solana round trip.
* **Cross-replica marks.** `Position.version` is process-local by design; two
  replicas can still mark the same position. Cluster convergence is
  reconciliation's job (KNOWN-LIMITATIONS #60).
* **Offsetting detection needs `position_id` on the events.** An event
  journaled without one stays in the scope total only (#59).
* **Abandoned idempotency claims.** A writer that dies between claim and
  record leaves an in-flight row; there is no reaper, so an operator must
  prune it or the client must use a fresh token (#61).
* The remaining ~60 PG-gated harnesses unrelated to this batch's surfaces were
  not run; no claim is made about them.

## 7. Ledger

A028, A035, A111 → **DONE**. Totals: **DONE 156 · MISSING 2 · PARTIAL 9 ·
REFUSED 3 · RUN 1 = 171**, work remaining **11**. Next: **B22** regression
harnesses (A026 A027 A029 A045 A046 A051 A124–A127).

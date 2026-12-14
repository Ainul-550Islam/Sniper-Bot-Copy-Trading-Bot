# Claim gate — batch 23: the fate of a reconciled entry, 2026-11-26

Scope: GAP row **107 "Sniper reconciled-failure entry fate"** (ledger **A067**),
from `evidence/claim-gate/source-review-batch-016-2026-11-09.txt`:

> sweeper classifies every Reconciled state as held without examining failure;
> prove downstream behavior and repair safely.

Tree: `d9891d6`, no commits. Every number below comes from a command that was
actually run in this workspace. No live chain was contacted and no venue order
was sent: every broadcast in this batch went to a scripted local mock.

Environment for every gate:

```sh
. "$HOME/.cargo/env"
export CARGO_INCREMENTAL=0 RUST_MIN_STACK=16777216
cargo test -p <crate> --test <name> -j 2 -- --test-threads=1 --nocapture
```

PostgreSQL 17 (`postgresql-test-server-c2a9736c`) and Redis 8.0.2
(`redis-test-service-bf4e5ecf`) were up for the workspace re-run; migration high
water **0090**. Live-gated env (`SOLANA_KEYPAIR`, `RPC_URL`, `LIVE_POLYMARKET`,
`VAULT_*`, `PROTOCOL_DRIFT_LIVE`) was never set.

## 1. The defect, stated precisely

`Reconciled` is a **verdict**, not an outcome. It means "the chain was asked
about this signature and answered"; the answer lives in the record's
`failure: Option<FailureClass>`. `ExecutionLedger::reconcile_signature(sig,
landed, detail)` writes `Reconciled` in both cases and sets
`FailureClass::LandedFailed` when `landed == false`.

Core already knew this — `ExecutionRecord::can_rearm()` read
`Reconciled => self.failure.is_some()`. Two other consumers did not:

| Site | Old rule | Consequence |
|---|---|---|
| `crates/module-sniper/src/exit.rs::entry_fate` | `Some(Reconciled) => Held` | the sweeper marks the phantom to market and sells tokens that were never received |
| `crates/module-copy/src/recovery.rs::entry_fate` | `Some(Reconciled) => Held` | recovery plans no `CleanupFailedEntry`, so the phantom survives every restart |
| `crates/module-copy/src/recovery.rs` (unbooked-fill review) | `Confirmed \| Reconciled` | an AMBIGUOUS journal event settled as *failed* was reconstructed into a holding |
| `crates/module-copy/src/reconcile.rs` (A035 guard) | only `Unknown` blocked `MirrorExit` | a leader exit auto-sold a position whose entry provably never landed |

Both `entry_fate` copies took `Option<ExecutionState>` — the failure class was
not even reachable from the call site. That is the shape of the bug: the
classifier could not see the answer.

## 2. The repair — one definition, three consumers

`crates/core/src/execution/mod.rs`:

```rust
pub fn provably_not_landed(&self) -> bool {
    match self.state {
        ExecutionState::Failed | ExecutionState::Expired => true,
        ExecutionState::Reconciled => self.failure.is_some(),
        _ => false,
    }
}

pub fn landed(&self) -> bool {
    match self.state {
        ExecutionState::Confirmed => true,
        ExecutionState::Reconciled => self.failure.is_none(),
        _ => false,
    }
}

pub fn can_rearm(&self) -> bool { self.provably_not_landed() }
```

`can_rearm` now **delegates**, so re-arming and position fate cannot drift apart
again. `entry_fate` in both modules takes `Option<&ExecutionRecord>` and asks
those two questions; nothing else in the workspace classifies entry fate.

Downstream behaviour:

* **sniper sweeper** — `EntryFate::Failed` ⇒ `cleanup_failed_entry`: qty and
  cost basis zeroed, position closed `Failed`, no sell, audit
  `sniper.exit.failed_entry_cleanup`. The close reason now reads
  `entry never landed (execution ledger: failed/expired/reconciled-as-failed)`.
* **copy recovery** — plans `CleanupFailedEntry` for the phantom, and the
  unbooked-fill review skips a record that `provably_not_landed()`.
* **copy reconciliation** — `absent_entry` joins `ambiguous_entry` and
  `unresolved_exit` as a veto on `MirrorExit`; the finding stays
  `leader_exited_we_hold` with action `Flag` and the detail "our entry never
  landed … recovery owns the cleanup", so reconciliation does not race recovery.

An **ambiguous** failure class on a reconciled row (`TransportAmbiguous`) is
still `Failed`: the reconciliation recorded a failure, so the chain's answer was
"not landed". Ambiguity that has *not* been reconciled stays `Unknown` and is
still held — that path is unchanged.

## 3. GREEN — the new witnesses

| Harness | Result |
|---|---|
| `crates/module-sniper/tests/reconciled_failure_fate.rs` (new, A067) | **2 / 0** |
| `crates/module-sniper/tests/exit_sweeper.rs` | **5 / 0** |
| `crates/module-sniper --lib exit::` | **5 / 0** |
| `crates/module-copy/tests/reconciliation.rs` | **10 / 0** |
| `crates/module-copy --lib recovery::` | **11 / 0** |
| `crates/core --lib execution::` | **39 / 0** |

Every new test is paired with its **landed control**, so a blanket "never sell /
never hold" regression cannot pass:

* `an_entry_reconciled_as_not_landed_is_retired_and_never_sold` ↔
  `an_entry_reconciled_as_landed_stays_a_managed_holding`
* `a_leader_exit_never_sells_an_entry_reconciled_as_not_landed` ↔
  `a_leader_exit_mirrors_when_the_entry_reconciled_as_landed`
* `a_reconciled_failure_plans_a_cleanup_not_a_holding` asserts the cleanup list
  is exactly `["phantom"]` while a reconciled-as-landed sibling is untouched;
  `a_reconciled_failure_never_reconstructs_a_position` asserts 0 reviews, then
  1 review for the same event with a landed verdict.
* `the_reconciled_verdict_is_decided_by_its_failure_class` walks all 8 states ×
  5 failure classes and pins `provably_not_landed`, `landed`, `can_rearm`, plus
  the invariant that no record is both landed and proven absent.

The integration tests drive the **production** `reconcile_signature` path against
the mock node — no hand-edited ledger rows — and assert on the broadcast counter
(`w.node.sends`) as well as the position status.

## 4. RED — the old rule re-injected

The state-only behaviour was restored in core (`Reconciled => false` in
`provably_not_landed`, `Reconciled => true` in `landed`) and the same commands
re-run. **4 tests fail across 3 harnesses:**

```
module-sniper::reconciled_failure_fate
  an_entry_reconciled_as_not_landed_is_retired_and_never_sold
  assertion `left == right` failed: a proven-absent entry must be retired, not managed
    left: StoppedOut   right: Failed
  … realized_pnl_quote: Some(-0.00806113), exit_signature: Some("tSf4usjotn…")

module-copy::reconciliation
  a_leader_exit_never_sells_an_entry_reconciled_as_not_landed
    left: MirrorExit { … }   right: Flag

module-copy --lib recovery::
  a_reconciled_failure_plans_a_cleanup_not_a_holding
  a_reconciled_failure_never_reconstructs_a_position
```

The first failure is the money consequence in one line: with the old rule the
bot **sold** an entry the chain said never landed and booked a realized loss of
`-0.00806113` SOL against tokens that never existed. The witness was then
reverted (`grep -c 'INVERTED WITNESS'` ⇒ 0) and all four harnesses re-run green
(§3 numbers are from that re-run).

## 5. Workspace re-verification

Because the verdict lives in core, every crate that reads the execution ledger
was re-proved, not just the two modules:

* `cargo test --workspace --lib -j 2 -- --test-threads=1` ⇒
  **3472 passed / 0 failed / 0 ignored** across 8 suites, exit 0
  (`/home/user/b23-lib.log`). B22's lib total was 3467; the +5 are the new unit
  tests (core 1, sniper 1, copy 3).
* Full integration coverage re-run with a **fresh** TSV so nothing is resumed
  from B22: `/home/user/run-b23-full-coverage.py` →
  `/home/user/b23-full-coverage.tsv`, raw log
  `/home/user/b23-coverage-raw.log`. **229 targets** (228 + the new
  `reconciled_failure_fate`), serial build → run → binary delete.

  **Final: 229 / 229 targets exit 0 — 1386 passed / 0 failed / 0 ignored**, with
  10 `NOT_RUN` lines across the 5 live-gated targets (`live_funded_preflight`,
  `live_latency_probe`, `live_polymarket_roundtrip`, `live_pumpfun_roundtrip`,
  `live_pumpswap_roundtrip`, each 1 pass + 2 `NOT_RUN`). Together with the lib
  run that is **4858 passing assertions, 0 failures**. Main pass elapsed 1997 s;
  free disk stayed above 6.3 GB throughout.

* Final gates **13 / 13 exit 0** (`/home/user/run-b23-final-gates.sh` →
  `/home/user/b23-final-gates.log`): fmt, fmt --check, clippy --workspace
  --all-targets -D warnings, generate-stats, sync-doc-stats,
  regen-open-remaining, regen-snapshot-manifest, update-release-manifest,
  verify-package-clean, verify-migration-graph, audit-test-env-guards,
  export-openapi --check, check-protocol-drift.

### 5.1 What the full re-run exposed (and how each was resolved)

The first pass ended `1380 passed / 6 failed` across 4 targets. None of the six
was the entry-fate change; all four were state or contract drift, and each was
fixed at its source and re-run:

1. **`bot-core::db_integration` — 3 audit-chain tests.** Batch 22's
   `rls_isolation` had failed partway (wrong base login role) and left its
   placeholder audit rows (`actor='rls-test'`, `prev_hash='previous'`,
   `hash='event'`) behind. Those rows sort before every real row, so
   `verify_chain()` reported tampering that the RLS test had written. Fixed in
   **both** suites: `rls_isolation` clears its own placeholders on entry, and
   the three `db_integration` chain tests call
   `clear_foreign_placeholder_rows()` after `setup()`. The predicate matches
   only those placeholders — never a real event. **Re-runnability proved by
   injection:** a placeholder row was inserted by hand
   (`id = -999999999`) and `audit_chain` still ran **3 / 0**, leaving 0
   placeholders behind. Full target then **33 / 0**.
2. **`bot-core::migrations_apply_clean`.** Its contract is to refuse a database
   that already holds objects, and the previous pass had migrated into
   `bot_migrations`. The runner now drops and recreates that database
   immediately before this target. **1 / 0**.
3. **`sniper-suite::batch6_transaction_readiness`.** `release-manifest.json`
   still said `rust_files = 933` while the tree now has 934 (the new A067
   harness). `update-release-manifest.sh` + `regen-snapshot-manifest.sh`
   re-measured it (product 2268, snapshot 2188). **12 / 0**.
4. **`sniper-suite::rls_isolation`.** It asserts that `SET LOCAL ROLE` resets to
   the base login role and names that role: the repo's CI convention is
   `sniper`, not the `postgres` superuser the other suites use. The runner now
   gives this target `POSTGRES_URL=…sniper:sniper…`. **1 / 0**.

## 6. Limits — what this does NOT establish

* No live chain, no real venue: "the chain answered" is the mock node's answer.
  The live round-trip suites remain `NOT_RUN` and are reported as such.
* The sniper sweeper's cleanup is still gated by `sniper.failed_entry_cleanup`
  (default `true`); with it off, a proven-absent entry is left in the book by
  design, and this batch did not change that switch.
* Copy's `CleanupFailedEntry` is a recovery action; this batch proves the plan
  and the reconciliation veto, not a crash-restart end-to-end against PG.
* The estimate-vs-confirmed fill question for *ambiguous* entries (GAP row 108,
  "concurrent exits, speculative fills and copy marks") is untouched and stays
  OPEN.

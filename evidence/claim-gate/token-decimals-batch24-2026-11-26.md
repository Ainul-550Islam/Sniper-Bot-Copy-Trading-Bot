# Batch 24 — token decimals, graduated-copy routing, unresolved-exit evidence

GAP row: **Concurrent exits, speculative fills and copy marks** (`docs/OPEN-REMAINING.md` #108).
Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: local mock Solana node + mock aggregator, PostgreSQL 17 on 5432, Redis on 6379.
**No live chain, no live venue, no funded wallet was used.** Every number below is a local run.

---

## 1. What was wrong

### 1.1 Six decimals was assumed, not read (money-sizing defect)

pump.fun bonding-curve mints have 6 decimals. **Graduated** mints do not have to: a
graduated token keeps whatever decimals its mint was created with, and Token-2022
mints in particular vary. Three places hard-coded `1_000_000`:

| Site | What it computed | Effect of a wrong assumption |
|---|---|---|
| `module-copy/src/exit.rs` `MARK_REFERENCE_RAW` | quote for "one whole token" | mark price per whole token wrong by `10^(d-6)` |
| `module-sniper/src/exit.rs` `MARK_REFERENCE_RAW` | same | same |
| `module-copy/src/exit.rs` sell sizing | `to_raw_amount(qty, 6)` | **sell order sized wrong by `10^(d-6)`** |
| `module-copy/src/mirror.rs` buy booking | `to_raw_amount(qty, 6)` | booked quantity wrong in raw units |

The mark error is not cosmetic: it feeds `RiskEngine::check_exit`. For a 9-decimal
mint the old code asked the aggregator to price **0.001** of a token and booked that
as the price of **one** token — a 1000× understatement. A healthy position reads as a
99.9% loss and the stop-loss fires immediately. For a 2-decimal mint the mark is
10⁴× too high and take-profit fires on a position that has not moved.

The sell error is worse than a bad mark: it moves money. A 2-whole-token holding in a
9-decimal mint is `2_000_000_000` raw. The old code asked the aggregator to sell
`2_000_000` — **0.1% of the holding** — and then booked the position as fully closed.

### 1.2 The graduated copy exit was unreachable (found while testing 1.1)

`PumpContext::load` is the **strict** loader: it returns `Err` when
`curve.refusal()` is `Some(Graduated)`. Both copy money paths called it and only
*then* branched on `ctx.curve.complete` to pick Jupiter:

- `module-copy/src/exit.rs` — `sell_position`
- `module-copy/src/mirror.rs` — the mirrored buy

So the aggregator branch could never run. A copy position in a graduated token
could not be sold at all; the sweeper retried a permanent error every round. This
was not visible before because no offline test drove a graduated mint through the
copy exit path — the harness's `install_pump_token` hard-codes a 6-decimal curve mint.

### 1.3 A rule-driven ambiguous exit left no durable evidence

When the sweeper's exit broadcast was unproven, `ExitSweeper` set an **in-process**
`AtomicBool` and nothing else. The code said so:

> `// Sweeper outcomes have no copy-event row. … this latch is not durable across restart.`

Reconciliation derives `FindingKind::UnresolvedExit` from the **copy journal**, not
from the execution ledger. A sweeper-originated ambiguity was therefore invisible to
it after a restart: no finding named the position and `reconcile_auto_exit` stayed armed.

**Correction to an earlier working hypothesis.** While investigating, the working
assumption was that this gap allowed a *double sale* after restart. **That was tested
and is false.** `sell_position` already refuses while the execution ledger holds a
live exit for the same wallet+mint, and `server/src/persist.rs::restore_execution_ledger`
rehydrates that ledger from `execution_lifecycle` at startup, keeping `Submitted`/
`Pending` rows live. An inverted witness with the journal write removed **still
blocked the second sale**. The real, proven consequences of 1.3 are the two in §2.3.

---

## 2. What changed

### 2.1 Decimals come from the chain

New core helper, `crates/core/src/maths.rs:71`:

```rust
pub fn one_whole_token_raw(decimals: u8) -> u64 { 10u64.saturating_pow(decimals as u32) }
```

Saturating, because `10^20` overflows `u64`; the helper is a *quote reference*, and a
saturated reference is still a wrong-but-huge number rather than a panic in a money
path. Callers that need exact sizing read the mint and fail closed instead (§2.2).

- **copy mark** (`exit.rs:451`): graduated ⇒ `rpc.token_decimals(&mint)` then
  `QuoteRequest::new(mint, WSOL, one_whole_token_raw(d))`. Curve ⇒ unchanged curve
  spot, **no quote at all**.
- **sniper mark** (`exit.rs:594`): same rule; an unreadable mint is
  `BotError::invalid("decimals unreadable; cannot mark the position")` — no fallback guess.
- Both `MARK_REFERENCE_RAW` constants deleted.

### 2.2 Sell sizing reads the mint, and fails closed

`exit.rs:469`:

```rust
async fn exit_base_decimals(rpc: &Rpc, mint: &Pubkey, curve_complete: bool) -> BotResult<u8> {
    if !curve_complete { return Ok(PUMP_CURVE_DECIMALS); }   // protocol invariant, named
    rpc.token_decimals(mint).await.map_err(...)              // unreadable ⇒ Err, no guess
}
```

`PUMP_CURVE_DECIMALS = 6` (`exit.rs:47`) is now a **named protocol invariant** used only
for the bonding-curve branch, where 6 is guaranteed by pump.fun, not an assumption
about arbitrary mints. The context load was moved **before** sizing so the branch is
known. The mirrored Jupiter buy (`mirror.rs:507`) reads the chain too and refuses to
book when the read fails; the curve buy uses the named constant (`mirror.rs:371`).

### 2.3 Graduated is a market state, not a load failure

Both copy paths now use `PumpContext::load_observed` and refuse only
`CurveRefusal::EmptyReserves` (no price exists):

- `exit.rs:631` — `sell_position`
- `mirror.rs:208` — mirrored buy

### 2.4 The unresolved sweeper exit is journaled

`exit.rs:492` `sweeper_exit_record()` writes a durable `copy_events` row:
`side="sell"`, `stage="AMBIGUOUS"`, `position_id=Some(..)`, `intent_id=Some(..)`,
`event_id="sweep-exit-{intent_id}"` (idempotent per attempt), `source="sweeper"`, and
**`leader=""` on purpose** — reconciliation matches leader activity on `leader`, so
this row feeds the unresolved-exit guard without impersonating a leader sale.

The write happens *before* the latch. A failed write bumps
`count_journal_error("record_event")` and records an operator-visible error saying the
guard will not survive a restart. The two proven effects:

1. a restarted reconciler reports `UnresolvedExit` naming the position (before: no
   finding at all);
2. the row is a durable input to the live-exit guard that is **independent of the
   execution-ledger restore**, which degrades open — `restore_execution_ledger` logs
   *"open rows unreadable — duplicate guard starts empty"* and continues.

---

## 3. Witnesses (each defect proven RED, then restored GREEN)

An inverted witness re-introduces the old behaviour, shows the new test failing for
the stated reason, and is then reverted. `grep -c 'INVERTED WITNESS'` over the tree is
**0** after restoration.

### 3.1 Mark reference — `crates/module-copy/tests/exit_decimals.rs`

Mock aggregator returns `outAmount = amount * 2` lamports and records the requested
`amount`, so the test observes both the mark **and** the raw reference actually sent.

| Mint | Quote `amount` sent | Mark (SOL / whole token) |
|---|---|---|
| 9 decimals | `1_000_000_000` | **2.0** |
| 6 decimals (control) | `1_000_000` | 0.002 |
| 2 decimals | `100` | 0.0000002 |
| curve (not graduated) | *no quote issued* | curve spot |

**RED** (reference forced back to `1_000_000`): 9-decimal mark **0.002** instead of 2.0
(1000× low) and the 2-decimal case fails; the 6-decimal control and the curve case
**still pass**. That selectivity is the point — the test is not a blanket rescale, it
detects the specific regression. **GREEN after restore: 5 passed / 0 failed.**

### 3.2 Witness A — sell sizing

`exit_base_decimals(...)` replaced by the constant `PUMP_CURVE_DECIMALS`:

```
the sell must be sized as 2 whole 9-decimal tokens (2e9 raw),
got [2000000, 2000000] — 2_000_000 is the six-decimal assumption
```

The aggregator was asked for **2_000_000** instead of **2_000_000_000**: 0.1% of the
holding, with the position then booked closed. 4 passed / 1 failed.

### 3.3 Witness B — graduated routing

`load_observed` reverted to the strict `load`, decimals fix left in place:

```
the sell must be sized as 2 whole 9-decimal tokens (2e9 raw), got []
```

**No quote was issued at all** — the exit never reached the aggregator. This isolates
the routing defect from the sizing defect: same test, different failure signature.
4 passed / 1 failed.

### 3.4 Witness C — durable unresolved-exit evidence

`crates/module-copy/tests/intent_execution.rs::sweeper_ambiguous_exit_is_reconcilable_after_a_restart`.
Live buy fills; `max_hold_secs=0` forces a sweeper exit; the node drops the send and
never confirms ⇒ `ExitOutcome::Ambiguous`. A **fresh bot** then shares only the durable
store (its latch is `false`).

With the journal write removed:

```
the unresolved sweeper exit must be journaled durably   left: 0  right: 1
```

and, with the row-shape assertions stood down so the run reaches the reconciliation
check:

```
a restarted reconciler must name the unresolved sweeper exit: []   left: 0  right: 1
```

**The no-second-sale assertion passed in both the RED and GREEN runs.** It is kept as
a regression check on the execution-ledger guard and is explicitly *not* attributed to
this change — see the correction in §1.3.

---

## 4. Runs

Targeted (all `--test-threads=1`, `-j 2`):

| Suite | Result |
|---|---|
| `module-copy --test exit_decimals` (new) | **5 passed / 0 failed** |
| `module-copy --test intent_execution` | **29 passed / 0 failed** (28 + 1 new) |
| `module-copy --lib` | 147 / 0 |
| `module-sniper --lib` | 256 / 0 |
| `bot-core --lib` | 899 / 0 |
| `bot-core --lib maths::` | 8 / 0 |
| `bot-core --test distributed_integration` | 4 / 0 |
| `module-sniper --test exit_sweeper` | 5 / 0 |

Copy regression sweep, 15 targets, after the routing change (`b24-copy-regression.log`):
`event_pipeline` 7, `reconciliation` 10, `policy_sizing` 4, `concurrency` 3,
`claim_stress` 12, `two_replica_mirror` 2, `crash_recovery` 3, `intent_execution` 28,
`copy_buy_prebroadcast_fencing` 8, `copy_platform_fee` 12, `leader_lifecycle` 4,
`dedup_ordering` 7, `copy_feed` 1, `geyser_feed` 2, `exit_decimals` 5 —
**108 passed / 0 failed**, no regressions.

Full integration coverage and the 13 release gates: see §6.

---

## 5. What this does NOT establish

- **No live chain or venue.** Every fill here is a mock. Nothing proves behaviour
  against real Jupiter routing, real Token-2022 transfer fees, or real slippage.
- **Transfer-fee mints are not handled.** `token_decimals` fixes the *scale*, not a
  transfer-hook or fee-on-transfer mint that delivers fewer tokens than the swap
  quotes. No claim is made about those.
- **Rolling upgrade and lease expiry are not proven end-to-end.** The exit claim key
  is unified (`exit:copy:{position_id}`) across all three callers (sweeper, mirror,
  manual) and exercised by `claim_stress` and `distributed_integration`, but a mixed-
  version fleet taking over an expired lease mid-broadcast was not simulated.
- **The copy crash-restart path still has no end-to-end PostgreSQL proof.** Witness C
  uses `MemoryCopyStore` as the durable stand-in and a fresh bot in the same process;
  it proves the journal contract, not a real process restart against PG.
- **`one_whole_token_raw` saturates above 19 decimals.** Such a mint gets a huge,
  wrong mark rather than a panic. Sizing does not saturate — it reads the mint and
  errors — but the mark path has no explicit upper-decimals refusal.

## 6. Totals

**Full integration coverage** (`run-b24-full-coverage.py` → `b24-full-coverage.tsv`,
raw in `b24-coverage-raw.log`): **230 targets, every one exit 0 — 1392 passed /
0 failed / 0 ignored**, elapsed 1940 s. **10 NOT_RUN lines across 5 live-gated
targets** are recorded as NOT_RUN, never as passes; no live-gated env var was set.

One target failed on the first pass and was repaired at the source, not in the test:
`batch6_transaction_readiness::release_manifest_counts_and_version_are_current`
asserted `rust_files` 934 against a tree of **935** — the new `exit_decimals.rs`
harness. `generate-stats.sh`, `sync-doc-stats.py` (29 markers),
`regen-snapshot-manifest.sh` and `update-release-manifest.sh` were run; the manifest
now reads product 2270 / rust 935 / docs 182 / migrations 90, and the target re-ran
**12 passed / 0 failed**.

**Workspace unit tests** (`cargo test --workspace --lib`, `b24-lib.log`):
**3473 passed / 0 failed / 0 ignored** across 8 suites — bot-core 899,
module-copy 147, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1099, solana-kit 556. (B23 was 3472; the one added test is
`maths::tests::one_whole_token_follows_the_mints_decimals`.)

**Combined: 4865 passing, 0 failing.**

**Release gates** (`run-b24-final-gates.sh` → `b24-final-gates.log`): 13 steps, each a
real command with its exit code recorded — **13 / 13 exit 0**:

```
cargo fmt --all                              EXIT=0
cargo fmt --all --check                      EXIT=0
clippy --workspace --all-targets -D warnings  EXIT=0
generate-stats                               EXIT=0
sync-doc-stats                               EXIT=0
regen-open-remaining                         EXIT=0
regen-snapshot-manifest                      EXIT=0
update-release-manifest                      EXIT=0
verify-package-clean                         EXIT=0
verify-migration-graph                       EXIT=0
audit-test-env-guards                        EXIT=0
export-openapi --check                       EXIT=0
check-protocol-drift                         EXIT=0
```

GAP inventory after regeneration: **139 rows — DONE 80 / OPEN 8 / PARTIAL 35 /
other 16**. Row 108 moved OPEN → **PARTIAL**, not DONE: rolling upgrade with lease
expiry and the end-to-end PostgreSQL crash-restart proof remain open (§5).
The Part A ledger is unchanged (167 DONE / 3 REFUSED / 1 RUN) — this batch closes a
GAP row, not a Part A requirement.
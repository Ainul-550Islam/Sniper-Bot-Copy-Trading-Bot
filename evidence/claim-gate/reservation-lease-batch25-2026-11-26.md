# Batch 25 — entry-risk reservation leases (renewal)

GAP row: **Global-risk reservations and switch durability** (`docs/OPEN-REMAINING.md` #4).
Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: mock Solana node, mock Polymarket CLOB/Gamma, **real PostgreSQL 17** on 5432.
**No live chain, no live venue, no funded wallet.** Every number below is a local run.

Scope chosen by the operator: **renewal RPC (a real lease), wired into all three
modules** — sniper, copy and Polymarket.

---

## 1. The defect

An accepted entry reserves aggregate risk capacity before any position or fill
projection exists. Across replicas that reservation is a row in
`global_risk_entry_reservations`, with `expires_at` set from
`global_risk.entry_reservation_ttl_secs` (**default 300 s**).

**Nothing renewed it.** `RiskStore` had `create_entry_reservation`,
`release_entry_reservation` and `active_entry_reservations` — no renew. The
expiry was a fixed deadline, and two readers acted on it:

* `GlobalRiskEngine::reserved_entry_usage` skips any entry with
  `expires_at <= now`, so an expired reservation stops consuming capacity;
* `DbRiskStore::active_entry_reservations` **`DELETE`s** expired rows before
  selecting, so the row is gone, not merely filtered.

Meanwhile the entry keeps the guard for its whole flight:

| Module | Holder | Spans |
|---|---|---|
| sniper | `Approved._reservation` (`entry.rs`) | approval → prepare → send → **confirmation wait** |
| copy | `RiskDecision` in `process_event` (`event.rs`) | approval → mirror buy → **confirmation wait** |
| polymarket | `RiskDecision` in `process_signal` (`pipeline.rs`) | approval → **`POST /order`** (not settlement) |

And the flight can outlive the window: `ExecPolicy::max_attempts` comes from
`execution.send_retries` clamped to **1..=5**, and `execution.confirm_timeout_ms`
defaults to **60 000 ms with no upper validation bound**. 5 × 60 s = 300 s — exactly
the default TTL — and a larger configured timeout exceeds it outright.

**Consequence:** the entry is still in flight, its lease expires, the row is
purged, and a second replica is admitted against capacity that is still
committed. Over-admission of the aggregate cap.

### RED witness (before any fix, real PostgreSQL)

`a_live_holder_keeps_its_capacity_past_the_original_ttl` — replica A accepts with a
1 s window and **keeps the guard alive** (nothing forgotten, nothing released);
after the window, replica B over the same database asks for a different asset:

```
a live in-flight entry must still hold its slot past the original TTL;
the second replica was admitted and the cap is now over-committed
```

## 2. Why this reverses a documented decision, and how the crash path survives

The existing suite said so explicitly: *"There is no renewal RPC: a reservation
that outlives its TTL must stop consuming capacity."* That is a deliberate
statement, so the change had to preserve what it protects — **a crashed worker
must not hold a slot hostage**.

The existing crash test simulates death with `std::mem::forget(reservation)`.
A detached background timer would defeat that model: `forget` never runs `Drop`,
so the leaked `Arc` would stay alive and a timer holding it would renew forever.

The design therefore makes renewal **holder-driven, with a heartbeat that cannot
outlive its holder**:

* `GlobalRiskReservation::with_heartbeat()` spawns a task holding only a
  **`Weak<ReservationLease>`**. Each tick upgrades; if the guard is gone the task
  exits. The heartbeat can never keep a reservation alive on its own.
* The returned `ReservationHeartbeat` **owns** the reservation and aborts the task
  on `Drop` and on `release()`.
* The core crash test never calls `with_heartbeat`, so it spawns no task at all
  and **passes unchanged** — expiry remains the crash and hang recovery path.

## 3. What changed

### 3.1 The renewal RPC

`RiskStore::renew_entry_reservation(id, expires_at) -> bool`. Default `true` for
stores that do not share reservations (there is no row to lose).
`DbRiskStore` implements it as a CAS on a **still-active** row:

```sql
UPDATE global_risk_entry_reservations
   SET expires_at = $3
 WHERE organization_id = $1 AND reservation_id = $2 AND expires_at > now()
```

`rows_affected() > 0` is the answer. The `expires_at > now()` predicate is the
whole point: a late renewal must **fail**, never resurrect a purged row, because
another replica may already have been admitted against that capacity.

### 3.2 The guard

`GlobalRiskReservation::renew()` extends the local book entry **and** the durable
row by one configured window. The local view is extended first, so this replica
keeps counting its own in-flight entry even if the durable write then fails.
A released lease is never renewed.

### 3.3 Losing the lease fails closed

A renewal that fails **while the lease is still held** means cluster capacity can
no longer be proved. New entries are refused with a new reason,
`GlobalRejectReason::ReservationLeaseLost` (`reservation_lease_lost`), mapped to
`RiskCode::GlobalUnavailable`. The in-flight entry itself is not cancelled — its
outcome is unknown — but the plane stops handing out capacity.

Metrics: `global_risk_reservation_renewed_total`,
`global_risk_reservation_renewal_lost_total`.

### 3.4 Wiring

All three entry paths now hold a `ReservationHeartbeat` instead of a bare
reservation. The Polymarket comment states the real scope: the guard lives until
`process_signal` returns and **does not span settlement**, which is driven
separately by polling / the user channel.

## 4. Witnesses

### 4.1 Durable lease contract — `global_risk_reservation_renewal_pg`, **9 / 0**

Four new tests beside the five existing ones (which pass unchanged):

| Test | Proves |
|---|---|
| `a_live_holder_keeps_its_capacity_past_the_original_ttl` | the heartbeat pushes `expires_at` forward and the second replica is refused |
| `a_late_renewal_never_resurrects_a_purged_lease` | a straggler renewal returns `false` and the purged row stays purged |
| `a_lost_renewal_refuses_new_entries_until_a_renewal_succeeds` | the refusal latches, names `ReservationLeaseLost`, and clears on the next successful renewal |
| `the_heartbeat_stops_when_the_entry_drops_its_guard` | dropping the guard releases the row and nothing re-extends it afterwards |

### 4.2 Module wiring — one end-to-end witness per module

Each drives the **real** entry path with a 1 s window and an entry that stays in
flight, then reads the engine's own `reserved_entry_usage` accounting.

| Module | In-flight mechanism | Result |
|---|---|---|
| sniper | broadcast lands, confirmation never arrives (`confirm_timeout_ms` 5 s) | 1 / 0 |
| copy | same, through the mirrored buy | 1 / 0 |
| polymarket | mock CLOB `POST /order` delayed 3 s (new `post_delay_ms` knob) | 1 / 0 |

**RED for each**, with only `.with_heartbeat()` removed from that module:

```
sniper: an in-flight entry must still hold its reservation past the original TTL; …
copy:   an in-flight mirror must still hold its reservation past the original TTL
poly:   an in-flight placement must still hold its reservation past the original TTL
```

Each also asserts the reservation is **released** when the entry finishes, so the
heartbeat strands no capacity. `grep -c 'INVERTED WITNESS'` over the tree is **0**
after restoration.

## 5. What this does NOT establish

* **No multi-process proof.** Two engines share one database in one test binary;
  there is no separate host, no `SIGKILL`, no network partition.
* **No live venue or chain.** The CLOB delay and the unconfirmed broadcast are
  mock behaviour, not observed Solana or Polymarket latency.
* **Polymarket settlement is not covered.** The guard ends when `process_signal`
  returns. A resting order's capacity is not reserved across settlement; that is
  a separate design question, not something this batch fixes.
* **No renewal cap.** A holder that keeps renewing keeps the capacity. That is
  deliberate — a risk reservation should hold while the outcome is unknown — and
  it is bounded in practice by the RAII guard and the weak heartbeat, but a
  genuinely leaked guard would hold capacity until its process exits.
* **The configured TTL can still be shorter than the flight** if an operator sets
  `confirm_timeout_ms` very high; renewal now covers that, but the first renewal
  only lands at `ttl/3`, so a TTL shorter than the scheduling granularity is not
  protected.

## 6. Totals

**Full integration coverage** (`run-b25-full-coverage.py` → `b25-full-coverage.tsv`,
raw in `b25-coverage-raw.log`): **233 targets, every one exit 0 — 1400 passed /
0 failed / 0 ignored**, elapsed 1815 s. **Zero failed targets on the first pass**:
the manifest/stat contracts were regenerated *before* the run this time, so
`batch6_transaction_readiness` passed 12/0 immediately instead of drifting on the
three new harness files. **10 NOT_RUN lines across 5 live-gated targets** are
recorded as NOT_RUN, never as passes; no live-gated env var was set.

**Workspace unit tests** (`cargo test --workspace --lib`, `b25-lib.log`):
**3473 passed / 0 failed / 0 ignored** across 8 suites — bot-core 899,
module-copy 147, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1099, solana-kit 556. Unchanged from batch 24: this batch
adds integration tests, and the one unit-test edit is the `GlobalRejectReason::ALL`
count pin (16 → 17) with classification assertions for the new reason.

**Combined: 4873 passing, 0 failing.**

**Release gates** (`run-b25-final-gates.sh` → `b25-final-gates.log`): **13 / 13 exit 0**.
The first gate run failed on `clippy --workspace --all-targets -D warnings` —
`unused_mut` on the world binding in the new sniper and copy `reservation_lease`
tests. Both were fixed (the bindings are only read and moved out of, never
mutated), both tests re-ran 1/0, and the full gate set then passed:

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

GAP inventory after regeneration: **139 rows — DONE 80 / OPEN 7 / PARTIAL 36 /
other 16**. The row moved OPEN → **PARTIAL**, not DONE: multi-process behaviour and
Polymarket capacity across settlement remain open (§5). The decision-identity and
kill-switch-durability halves of the row were already closed by earlier batches
(`decision_id(req, ts, seq, replica_id, org)`; `switch_journal_degraded`, A029) and
are re-cited, not re-implemented here. The Part A ledger is unchanged
(167 DONE / 3 REFUSED / 1 RUN) — this batch closes a GAP row.
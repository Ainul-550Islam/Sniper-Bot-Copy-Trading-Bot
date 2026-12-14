# Part A batch 15 — process-env test isolation (2026-11-26)

**Scope:** make env-touching tests deterministic across the whole workspace, and
write down what is *not* covered. No production behaviour changes; no money path
touched; no live/PG result invented.

---

## 1. What was wrong

`std::env` is process-wide. Batch 12 caught a real intermittent failure
(`paddle_handles_missing_url`: 1052/1 in a full run, 11/0 in isolation). Batch 13
guarded the billing family with `test_env::LIVE_BILLING`. Two problems remained:

1. **Two different locks.** The custody family used
   `custody::test_support::ENV_LOCK` (a `std::sync::Mutex`), the billing family
   used `test_env::LIVE_BILLING` (a tokio mutex). But
   `ops/network_policy.rs::ordinary_tests_prevent_accidental_live` clears
   `LIVE_BILLING` **and** `LIVE_CUSTODY` **and** `DEPLOYMENT_SMOKE_LIVE` **and**
   `STAKING_E2E`. Two mutexes cannot serialize one shared variable — the canary
   could still race a custody test.
2. **Mutation-only coverage.** The custody guards sat inside *helpers*
   (`health_for`, `provider_without_network`) and some were explicitly dropped
   before `.await` (`drop(_lock); // release the env lock before awaiting`). The
   lock was released before the test's assertions ran, so a neighbour could
   change the environment mid-test.

## 2. A second REAL flake, found by the audit

In `module-telegram` — not hypothetical, and not previously reported:

* `callbacks.rs::env_loading_accepts_hex_and_rejects_junk` sets
  `TELEGRAM_TRADE_SECRET` to `"zzzz"` (non-hex) and `"00ff"` (too short) to prove
  fail-closed parsing.
* Ten `ux.rs` tests build `Ux::new(..).unwrap()`; that constructor calls
  `UxSigner::from_env_or_random()`, which reads **the same variable** and returns
  `Err` on junk.

⇒ a neighbour's junk value makes those `unwrap()`s panic. Same defect class as
the batch-12 billing flake, in a different crate. Fixed with a crate-root
`test_env::PROCESS_ENV` held by the mutator **and all ten readers** (11 guards).

`ux_callback.rs` tests use `UxSigner::from_bytes` (no env read) → no guard needed.
`lib.rs:206`'s `Ux::new` is production polling code, not a test → untouched.

## 3. What changed

| Change | Count |
|---|---|
| `test_env::LIVE_BILLING` → unified `test_env::PROCESS_ENV` (server lib + bin roots) | 21 references renamed |
| `custody::test_support::ENV_LOCK` module **removed** (not aliased) | 1 module |
| Old helper-level / pre-`await` guard statements deleted | 77 lines + 9 `drop(_lock)` |
| New whole-body guards, server lib | 58 |
| New whole-body guards, `tests/custody_boundary.rs` / `live_stripe_mock.rs` / `vault_live_transit.rs` | 6 / 3 / 1 |
| New `module-telegram` lock + guards (1 mutator + 10 readers) | 11 |
| **Total guard statements now present** | **79 server lib + 10 integration + 11 telegram = 100** |

Design points:

* **One lock per test binary.** Each binary is its own process, so a crate-root
  lock is exactly the scope of the environment it guards. No cross-binary lock is
  needed or claimed. `tests/` files are separate binaries and cannot see a
  `#[cfg(test)]` lib item, so each declares a file-local `PROCESS_ENV`.
* **tokio mutex**, so an async test holds the guard across `.await` without
  tripping `clippy::await_holding_lock`; sync tests use `blocking_lock()`.
* **Whole body**, first statement of the test — not around the mutation.

## 4. Two audit traps that nearly caused a regression

* **Dynamic keys.** `with_env(&[("CUSTODY_PROVIDER", Some("vault"))], …)` mutates
  through a variable key. A `set_var("LITERAL")` regex misses it entirely.
* **Nested `fn`.** `with_env` contains `impl Drop for EnvGuard { fn drop }`, so
  "helper body ends at the next `fn`" truncated the body *before* its mutations.

Both were fixed (any-argument regex + brace matching). Had they not been,
`custody/provider_registry.rs`'s five tests would have lost their old `ENV_LOCK`
lines and gained nothing — **the refactor itself would have introduced the race
it was meant to remove.** Recorded because the audit tooling, not the code, was
the weak point.

The scan is now a script: `scripts/audit-test-env-guards.py --check`.

```
env-mutating tests:        103
  guarded (PROCESS_ENV):   88
  reviewed exceptions:     15
  NEW unreviewed gaps:     0
```

## 5. The 15 reviewed exceptions (not skipped — inspected)

| Test(s) | Reason no lock is needed |
|---|---|
| `intent_reservation_rls_postgres.rs` (2), `multi_replica_fault_injection.rs` (1) | Env keys unique per test (`SNIPER_RESV_*_{suffix}`, `SNIPER_FAULT_*_{suffix}`) — no shared key to race on. |
| `webhook_delivery.rs` (5) | `WEBHOOK_SECRET_ENCRYPTION_KEY` written once inside `Once::call_once` with the same constant; fixtures already serialize on `pg_advisory_lock`. |
| `strategy_lifecycle.rs` (1) | `ALLOW_SYNTHETIC_ENV`: one mutator in that binary, no other reader. |
| `module-polymarket/src/builder.rs` (1) | `BUILDER_CODE_ENV`: one mutator; other tests parse hex directly. |
| `solana-kit/src/signer.rs` (1) | Unique env name per test via `format!`, removed afterwards. |
| `module-sniper/tests/dataset_replay_determinism.rs` (1) | `ENV_MIN_RECORDS`: single mutator, saves/restores previous value. |
| `module-sniper/src/risk_intel/providers/mod.rs` (1) | `SNIPER_TEST_BIRDEYE_KEY`: test-only name, single mutator. |
| `core/src/redis_kv.rs` (1), `core/tests/redis_integration.rs` (1) | `TEST_REDIS_URL_*`: test-only names, one mutator each, different binaries. |

Also **not racers at all**: `core/src/config.rs` and the `ops/*` evidence/report
modules mention env names in assertion strings but never mutate. A name-only
grep reports ~57 fake racers in `config.rs` alone — that false positive is why
the first scan's "202 unguarded / 56 files" figure was wrong and is superseded by
the mutation-based count above.

## 6. Gate results (executed here)

| Gate | Result |
|---|---|
| `bot-core` lib | **863 passed / 0 failed** |
| `module-copy` lib | **141 / 0** |
| `module-telegram` lib | **169 / 0 ×3 consecutive runs** (determinism after the fix) |
| `sniper-suite` lib | **1061 / 0 ×3 runs** (A, B, C — no deadlock from the unified lock) |
| `cargo check --lib --bins --tests` | clean |
| clippy, 4 crates, `--lib --tests -D warnings` | **exit 0** |
| `cargo fmt --check`, 4 crates | clean |
| `openapi_router_conformance` | 3 / 0 |
| `fresh_tenant_contract` | 11 / 0 |
| `openapi_artifact` | 7 / 0 |
| `custody_boundary` / `live_stripe_mock` / `vault_live_transit` | 7 / 0, 4 / 0, 5 / 0 |
| OpenAPI `--check` | **exit 0**, v2.4.0, **208 paths**, current |
| `verify-migration-graph.sh` | **88** contiguous migrations |
| `check-protocol-drift.sh` | **STATIC_OK** (static pins only) |
| `generate-stats.sh` → `sync-doc-stats.py` | 16 keys; 7 markers updated, then **0**; `--check` **exit 0** (re-checked after manifests: 0) |
| `audit-test-env-guards.py --check` | **0 new gaps**, exit 0 |
| GAP inventory | **139** rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| `regen-snapshot-manifest.sh` | 2188 tracked files |
| `verify-package-clean.sh` | **2216 files, CLEAN, exit 0** (2213 before this batch; +doc +audit script +this evidence file) |
| git | HEAD **d9891d6**, **no commit made**; **61 mode-only** diffs unchanged (63 total mode changes include 2 scripts that also have content edits from earlier batches) |

## 7. NOT_RUN here — and a FAIL that is not a PASS

* **PostgreSQL harnesses: 15 tests, all NOT_RUN** (`POSTGRES_URL` unset), verified
  with `--nocapture` so the skip is visible rather than hidden inside "N passed":
  `market_trade_legs_pg` 4, `telegram_settings_store_pg` 3, `leader_discovery_pg` 2,
  `market_data_pump_pg` 3, `discovery_refresh_pg` 3.
* **`check-rls-coverage.sh` prints `FAIL: Docker or a local PostgreSQL
  installation with initdb/pg_ctl is required`.** That is an environment refusal,
  **not** a coverage pass. Recorded as **NOT_RUN**; RLS coverage still needs an
  owner/CI run with a real database.

## 8. Mid-work failures (reported, not hidden)

1. Removing the old guards left 9 orphaned `drop(_lock);` statements ⇒
   `E0425: cannot find value _lock` in 6 custody files. Fixed by deleting those
   lines (the whole-body guard must not be dropped before `.await`).
2. The file-local lock was first inserted after the last line *starting* with
   `use `, which landed inside a multi-line `use sniper_suite::custody::{…}`
   block ⇒ `expected identifier, found doc comment`. Fixed by brace/semicolon-aware
   placement after the complete `use` statement.
3. Two contract test targets were invoked under wrong names
   (`protocol_conformance`, `fresh_tenant_isolation`, `artifact_integrity`) and
   produced no output; re-run with the real names
   (`openapi_router_conformance`, `fresh_tenant_contract`, `openapi_artifact`).
4. The first audit pass under-counted (78 mutators) because of the two traps in
   §4; the corrected count is 103.

## 9. What this batch does NOT establish

* **No compile-time enforcement.** Nothing stops a new test from mutating the
  environment without the lock. `audit-test-env-guards.py --check` is a
  convention check and is **not wired into CI** by this batch.
* **Reader-only races need manual tracing.** The script counts *mutators*. The
  ten `ux.rs` readers were found by following `Ux::new → from_env_or_random` by
  hand. A new reader of a shared variable will not be flagged automatically.
* **The 15 exceptions are safe under today's code only.** If a second test starts
  reading one of those variables, the reason lapses and a lock becomes necessary.
* **Determinism is observed, not proven.** 3× telegram and 3× server-lib green
  runs are evidence, not a proof that no interleaving can fail.
* **Unchanged from batch 14:** no chain observer exists, so `market_trade_legs`
  and `leader_stats` remain empty and discovery reports `empty_observation`.
  No live chain read, no live billing, no live custody, no RLS proof.

# Process-env test isolation (Part A batch 15)

`std::env` is process-wide. A test that sets `LIVE_BILLING=1`, `VAULT_TOKEN=…` or
`CUSTODY_PROVIDER=vault` changes what every *other* test in the same binary
observes. Batch 12 caught this as a real intermittent failure
(`paddle_handles_missing_url`, 1052/1 in one full run, 11/0 in isolation).
Batch 13 guarded the billing family. Batch 15 audits the whole workspace and
unifies the rest.

## 1. The audit

Two scans over every `.rs` file under `crates/`:

1. **Which variables are mutated**, by `set_var`/`remove_var`, and in how many
   files. 30 distinct variables; the multi-file families are:
   * **billing** — `LIVE_BILLING`, `STRIPE_API_KEY`, `PADDLE_API_KEY`
   * **custody** — `LIVE_CUSTODY`, `CUSTODY_PROVIDER`, `VAULT_ADDR`,
     `VAULT_TOKEN`, `VAULT_TRANSIT_KEY`, `KMS_KEY_ID`, `KMS_REGION`,
     `KMS_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`,
     `AWS_SESSION_TOKEN`
   * **live canary** — `DEPLOYMENT_SMOKE_LIVE`, `STAKING_E2E` (cleared by
     `ops/network_policy.rs`)
   * **misc** — `PUBLIC_BASE_URL`, `DATABASE_URL`, `GEYSER_*`
2. **Which test functions actually mutate**, directly or through a helper.
   First pass (literal keys only): **78 mutator tests, 42 unguarded**. After
   fixing the two detection traps in §5 the honest total is **103 mutator
   tests** across the workspace.

A name-only scan is misleading: `core/src/config.rs` mentions dozens of these
variables in assertion strings but never mutates the environment, so its tests
are not racers. Only mutation (plus reading while a neighbour mutates) counts.

## 2. Why one lock, not one per family

The families are not independent. `ops/network_policy.rs::ordinary_tests_prevent_accidental_live`
clears `LIVE_BILLING` **and** `LIVE_CUSTODY` **and** `DEPLOYMENT_SMOKE_LIVE`
**and** `STAKING_E2E`. With the batch-13 billing lock and the older
`custody::test_support::ENV_LOCK` being *different* mutexes, that canary could
still race a custody test. Two locks cannot fix a shared variable.

So the server crate now has **one** test-only lock:

```rust
#[cfg(test)]
pub(crate) mod test_env {
    pub static PROCESS_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
}
```

* Declared in **both** crate roots (`lib.rs` and `main.rs`) because these modules
  compile into each. Each test binary is its own process, so each gets its own
  lock — exactly the scope of the environment it guards.
* A **tokio** mutex so an async test may hold the guard across `.await` without
  tripping `clippy::await_holding_lock`; sync tests use `blocking_lock()`.
* `custody::test_support::ENV_LOCK` is **removed**, not aliased: keeping two
  names for two mutexes is what caused the cross-family hole.

## 3. Whole-body coverage, not mutation-only

The old custody pattern locked inside a *helper* (`health_for`,
`provider_without_network`), so the lock was released before the test's
assertions ran — a neighbour could change the environment mid-test. Those
helper-level guards are deleted and replaced by a guard as the **first
statement of the test body**.

Coverage after this batch:

| Scope | Guards |
|---|---|
| server lib, renamed from batch 13 | 21 |
| server lib, newly guarded | 58 |
| `tests/custody_boundary.rs` | 6 |
| `tests/live_stripe_mock.rs` | 3 |
| `tests/vault_live_transit.rs` | 1 |
| `module-telegram` (1 mutator + 10 readers) | 11 |

Integration files under `tests/` are separate binaries and cannot see a
`#[cfg(test)]` item in the lib, so each declares a **file-local** `PROCESS_ENV`
static — again, exactly the process it protects.

## 3b. A second REAL flake, in a different crate

The audit was not only about the server. In `module-telegram`:

* `callbacks.rs::env_loading_accepts_hex_and_rejects_junk` sets
  `TELEGRAM_TRADE_SECRET` to `"zzzz"` (non-hex) and `"00ff"` (too short) to prove
  fail-closed parsing.
* Every `ux.rs` test builds `Ux::new(..).unwrap()`, and that constructor calls
  `UxSigner::from_env_or_random()`, which reads **the same variable**.

A neighbour's junk value makes the constructor return `Err`, so the `unwrap()`
panics. Ten `ux.rs` tests were exposed to it. This is the same defect class as
the batch-12 billing flake, found by the scan rather than by a lucky red run.

Fix: `module-telegram` gets its own crate-root `test_env::PROCESS_ENV`, held by
the one mutator **and all ten readers** (11 guards). `ux_callback.rs` tests use
`UxSigner::from_bytes`, so they never read the env and need no guard;
`lib.rs`'s `Ux::new` call is production polling code, not a test.

## 4. Deliberately left alone — with the reason for each

15 mutator tests are left unguarded. Each was inspected, not skipped:

| Test(s) | Why no lock is needed |
|---|---|
| `server/tests/intent_reservation_rls_postgres.rs` (2), `multi_replica_fault_injection.rs` (1) | Env keys are **unique per test** (`SNIPER_RESV_APP_URL_{suffix}`, `SNIPER_FAULT_…`). No shared key exists to race on — isolation by construction. |
| `server/tests/webhook_delivery.rs` (5) | `WEBHOOK_SECRET_ENCRYPTION_KEY` is written inside `Once::call_once` with the **same constant** every time, and the fixtures already serialize on a `pg_advisory_lock`. One idempotent write, identical value. |
| `server/tests/strategy_lifecycle.rs` (1) | `ALLOW_SYNTHETIC_ENV` is touched by exactly one test in that binary; no other test reads it. |
| `module-polymarket/src/builder.rs` (1) | `BUILDER_CODE_ENV`: one mutating test; the other tests parse hex directly and never call `from_env`. |
| `solana-kit/src/signer.rs` (1) | Builds a **unique** env name with `format!` per test and removes it after. |
| `module-sniper/tests/dataset_replay_determinism.rs` (1) | `ENV_MIN_RECORDS`: single mutator, saves/restores the previous value; the file itself documents that no other case reads it. |
| `module-sniper/src/risk_intel/providers/mod.rs` (1) | `SNIPER_TEST_BIRDEYE_KEY`: test-only name, single mutator. |
| `core/src/redis_kv.rs` (1), `core/tests/redis_integration.rs` (1) | `TEST_REDIS_URL_RESOLVE` / `TEST_REDIS_URL_OPEN`: test-only names, one mutator each, different binaries. |

Also not racers at all: `core/src/config.rs` and the `ops/*` evidence/report
modules mention variable names in assertion strings but never mutate the
environment. A name-only grep would have "found" ~57 fake racers in
`config.rs` alone.

## 5. Two detection traps worth recording

* **Dynamic keys.** `with_env(&[("CUSTODY_PROVIDER", Some("vault"))], …)` mutates
  through a variable key, so a regex looking for `set_var("LITERAL")` misses it.
  The final scan matches `set_var(` / `remove_var(` with any argument.
* **Nested `fn` inside a helper.** `with_env` contains an `EnvGuard` with
  `fn drop`, so "helper body ends at the next `fn`" truncated the body before its
  mutations. The final scan uses brace matching. Missing this would have left
  `custody/provider_registry.rs`'s five tests unguarded after their old
  `ENV_LOCK` lines were removed — a regression the audit itself nearly caused.

## 5b. Re-checking the convention

The scan is a script, not a paragraph:

```
python3 scripts/audit-test-env-guards.py --check
```

It reports every env-mutating test, and fails if one is neither guarded nor
listed in its `ALLOWED` table with a recorded reason. Current result:

```
env-mutating tests:        103
  guarded (PROCESS_ENV):   88
  reviewed exceptions:     15
  NEW unreviewed gaps:     0
```

The 88 are mutators; the ten `ux.rs` readers are guarded on top of that, because
a reader races just as badly as a writer. `ALLOWED` entries carry their reason
inline, and the script also prints when an exception stops applying (because the
test became guarded or disappeared), so the table cannot rot silently.

## 6. Verification status (honest)

* No production behaviour changes: every edit is inside `#[cfg(test)]` code or a
  `tests/` file.
* The suite is re-run repeatedly to check determinism (results in
  `evidence/claim-gate/test-env-isolation-batch15-2026-11-26.md`).
* **Not claimed:** that the 16 tests in §4 can never race. They are safe under
  today's code for the stated reasons (unique keys, single mutator, idempotent
  `Once`). If a second test starts reading one of those variables, it needs the
  lock — the reasons are recorded so that change is detectable.
* **Not claimed:** compile-time enforcement. Nothing in the type system stops a
  new test from mutating the environment without the lock. The rule is a
  convention backed by `scripts/audit-test-env-guards.py --check`, which is not
  wired into CI by this batch — running it is the reviewer's/owner's step.
* **Not claimed:** that a *reader-only* test is automatically covered. The script
  counts mutators; the ten `ux.rs` readers were found by following
  `Ux::new → from_env_or_random` by hand. A new reader of a shared variable needs
  the same manual tracing.

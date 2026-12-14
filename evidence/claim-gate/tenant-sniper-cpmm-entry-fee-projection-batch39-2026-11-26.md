# Batch 39 — the sniper's Raydium CPMM entry projects the tenant's fee under the CPMM venue

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This is a WIRING batch. Batches 36–38 projection-wired and proved the sniper's
direct-curve (PumpCurve) entry and exit seams across every protective trigger,
recording the limit that the other entry routes (PumpSwap / Raydium×3 / Jupiter)
were not projection-wired. This batch wires the **Raydium CPMM entry route**: the
CPMM arm already assessed the atomic platform fee and froze the intent-time policy
(exactly as the curve arm), but never recorded the tenant's immutable fee
projection. It now does, attributed to the venue the fee was actually assessed on.

---

## 1. What this proves

`Sniper::prepare` matches the loaded venue against the entry route. The
`(VenueData::RaydiumCpmm(pool), EntryRoute::RaydiumCpmmDirect)` arm quotes the pool,
builds the swap, appends the atomic platform-fee transfer and freezes the
intent-time rate (`freeze_sniper_fee_policy`, 0077). This batch adds, right after
the freeze, the same `project_tenant_sniper_fee` call the curve entry seam uses
(batch 36) — so a factory-built tenant sniper's CPMM snipe records the acting
tenant's immutable fee projection (0076) tied to its frozen intent policy, under
the **`raydium-cpmm`** venue (not `pump.fun`).

A projection is NOT revenue (the realized ledger 0081 is untouched); operator mode
(no tenant context / no bound sink) is byte-for-byte unchanged; the projection
write is best effort and never fails the snipe.

## 2. What changed

**Product code (3 files):**

* `crates/module-sniper/src/platform_fee.rs` — `build_sniper_fee_charge` and
  `project_tenant_sniper_fee` gain a `venue: &str` parameter. The charge builder no
  longer hardcodes `Venue::PumpFun`; it records the executing route's venue label.
  The deterministic charge id stays intent-derived (venue-agnostic), so one intent
  still maps to one charge. +1 hermetic unit test
  (`a_sniper_fee_charge_attributes_the_executing_route_venue`): the curve label is
  `pump.fun`, the CPMM label is `raydium-cpmm`, same intent → same charge id.
* `crates/module-sniper/src/entry.rs` — the CPMM entry arm records the projection
  after the fee + freeze, passing `Venue::RaydiumCpmm.as_str()`. The existing curve
  entry call (batch 36) now passes `Venue::PumpFun.as_str()` explicitly (unchanged
  behaviour).
* `crates/module-sniper/src/exit.rs` — the curve exit call (batch 37) now passes
  `Venue::PumpFun.as_str()` explicitly (unchanged behaviour).

**Tests:** `crates/server/tests/sniper_fee_projection_pg.rs` grows from 9 to **10**
tests (+ a CPMM pool fixture and one CPMM entry-projection test). module-sniper lib
258 → **259**.

The curve entry/exit projections are byte-for-byte unchanged (they still record
`pump.fun`); the six batch-36/37/38 curve tests pass unchanged.

## 3. The CPMM pool fixture (synthetic, reusable, no mainnet data)

The pool fixture reuses solana-kit's **public** synthetic encoders — no hand-rolled
account bytes:

* `SyntheticPoolState::encode()` for the pool state (token_0 = base mint,
  token_1 = WSOL, a SOL pair; 6 / 9 decimals; status 0 = swaps enabled), with
  `auth_bump = raydium_cpmm::pda::authority_pda().1` (the canonical authority bump,
  exactly as the solana-kit CPMM instruction fixtures set it, so the built swap is
  usable);
* `encode_synthetic_amm_config(...)` for the AMM config;
* two initialized 165-byte SPL token accounts for the base / quote vaults (1e6
  whole base tokens, 30 SOL quote reserve);
* the base mint and the WSOL mint (the CPMM route wraps/unwraps SOL, so the paper
  execution engine reads the WSOL mint when it settles the fill).

`sniper.trade_raydium_cpmm = true` routes CPMM launches directly;
`sniper.simulate_sell = false` skips the honeypot sell probe (paper mode never
broadcasts). The launch event is the harness pump event with its protocol switched
to `RaydiumCpmm` and its pool set to the fixture pool, event id recomputed.

The test snipes one CPMM entry and asserts ONE projection: surface sniper, mode
paper (non-cash), asset SOL, venue **raydium-cpmm**, positive fee, charge
`sniper-fee:{intent}`, frozen intent policy (fee_bps 100, surface sniper), and
cross-tenant emptiness.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b39-inverted-witness.log`. Runner:
`/home/user/run-b39-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — CPMM entry call removed | the `project_tenant_sniper_fee(...)` call removed from the CPMM entry arm (the CPMM entry assesses a fee + freezes the policy but never projects it) | **RED** exit 101 — the CPMM projection test fails (no projection row, expected 1). The other nine tests stay green (curve entry/exit, replay, disabled-fee, operator). |
| restored | call in place | **GREEN** — PG 10/0 |

W1 is the honest "before" witness: with the CPMM projection call removed, a CPMM
snipe assesses a fee but the tenant's projection journal stays empty — the unproven
state the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::sniper_fee_projection_pg` (9 + 1 new) | **10 / 0** |
| `sniper-suite::tenant_module_factory_pg` | **6 / 0** |
| `sniper-suite::copy_fee_projection_pg` (batch 35) | 9 / 0 |
| `module-sniper::pipeline` | **15 / 0** |
| `module-sniper::concurrency` | **4 / 0** |
| `module-sniper::exit_sweeper` | **5 / 0** |
| `module-sniper::tenant_execution` | **6 / 0** |
| `bot-core::platform_fee_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_frozen_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_intent_policy_pg` | 1 / 0 |
| `bot-core::platform_fee_surfaces` | 5 / 0 |
| `module-copy::copy_platform_fee` | 12 / 0 |
| `module-sniper` lib | **259 / 0** |
| `sniper-suite` lib | **1107 / 0** |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 156 / 0 |

All 16 invocations exited 0 (`run-b39-targeted.sh`). Log:
`/home/user/b39-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

The **whole integration surface was re-run** to keep the batch protocol uniform:
`run-b39-full-coverage.py` builds one target, runs it, records the real result and
deletes the binary before the next (disk-bounded), with `POSTGRES_URL`, the RLS
logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and every live-venue variable
removed.

**Result: **243 targets · 1450 passed · 0 failed · 10 NOT_RUN · 1756s**.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are recorded
as NOT_RUN, never as passes. The target count is unchanged versus batch 38 (243);
the new test lives in the existing `sniper_fee_projection_pg` suite.

Workspace lib tests (`run-b39-lib.sh`): ****3496 / 0**** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 259, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
****4946****.

Release gates (`run-b39-final-gates.sh`): ****13/13 EXIT=0**** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN 2308), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 955, product
2306, migrations 91, test_count 3210.

Logs: `/home/user/b39-full-coverage.tsv`, `/home/user/b39-coverage-raw.log`,
`/home/user/b39-lib.log`, `/home/user/b39-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Only the CPMM entry route is newly wired.** The other entry routes (PumpSwap,
  Raydium AMM v4, Raydium LaunchLab, Jupiter) and the non-curve exit seams
  (PumpSwap / Raydium×3 / Jupiter) are still NOT projection-wired. The Jupiter
  entry assesses its fee only in the live/simulate branch (paper mode skips it) and
  uses a hardcoded client; the non-curve exit seams assess a fee but neither freeze
  nor project — later batches.
* **A projection is NOT revenue.** The realized-revenue ledger (0081) is untouched;
  sniper fee RECOGNITION from a verified leg (GAP row 111) remains open. Paper
  projections are non-cash.
* **Paper mode against a scripted mock node + a synthetic pool.** No live chain or
  venue; no funded wallet; no verified fee leg; the pool is a synthetic fixture,
  not a mainnet pool. The live-mode journal guard / ambiguity latch branch is
  skipped in paper mode; the honeypot sell probe is disabled in the fixture.
* **The factory is still not wired into `main.rs` startup.** This batch proves the
  factory-built tenant sniper engine's CPMM entry, not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The test is a factory engine
  over PostgreSQL rows in one test binary; the snipe runs in-process.
* **Projection writes are best effort.** The global ledger stays deployment-scoped;
  the Telegram / Polymarket fee surfaces remain open.

# Batch 40 — the sniper's Raydium LaunchLab entry projects the tenant's fee under the LaunchLab venue

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This is a WIRING batch. Batch 39 projection-wired the sniper's Raydium CPMM entry
route (venue-attributed), recording the limit that the remaining entry routes
(PumpSwap / Raydium AMM v4 / Raydium LaunchLab / Jupiter) were not
projection-wired. This batch wires the **Raydium LaunchLab entry route**: the
LaunchLab arm already assessed the atomic platform fee and froze the intent-time
policy (exactly as the curve and CPMM arms), but never recorded the tenant's
immutable fee projection. It now does, attributed to the venue the fee was
actually assessed on.

---

## 1. What this proves

`Sniper::prepare` matches the loaded venue against the entry route. The
`(VenueData::RaydiumLaunchLab(market), EntryRoute::RaydiumLaunchLabDirect)` arm
quotes the bonding curve (`quote_buy` with the pool's platform/creator fee rates),
builds the swap, appends the atomic platform-fee transfer and freezes the
intent-time rate (`freeze_sniper_fee_policy`, 0077). This batch adds, right after
the freeze, the same `project_tenant_sniper_fee` call the curve (batch 36) and
CPMM (batch 39) entry seams use — so a factory-built tenant sniper's LaunchLab
snipe records the acting tenant's immutable fee projection (0076) tied to its
frozen intent policy, under the **`raydium-launchlab`** venue (not `pump.fun`).

A projection is NOT revenue (the realized ledger 0081 is untouched); operator mode
(no tenant context / no bound sink) is byte-for-byte unchanged; the projection
write is best effort and never fails the snipe.

## 2. What changed

**Product code (2 files):**

* `crates/module-sniper/src/entry.rs` — the LaunchLab entry arm records the
  projection after the fee + freeze, passing `Venue::RaydiumLaunchLab.as_str()`.
  No other arm changed.
* `crates/module-sniper/src/platform_fee.rs` — doc comments updated for the new
  route label; +1 hermetic unit test
  (`a_sniper_fee_charge_attributes_the_launchlab_route_venue`): the LaunchLab
  label is `raydium-launchlab`, the charge id stays intent-derived (same intent →
  same charge id as the curve label). The venue parameter itself is batch 39's —
  no signature change this batch.

**Tests:** `crates/server/tests/sniper_fee_projection_pg.rs` grows from 10 to
**11** tests (+ a LaunchLab pool fixture and one LaunchLab entry-projection
test). module-sniper lib 259 → **260**.

The curve and CPMM projections are byte-for-byte unchanged; the ten
batch-36/37/38/39 tests pass unchanged.

## 3. The LaunchLab pool fixture (synthetic, reusable, no mainnet data)

The pool fixture reuses solana-kit's **public** synthetic encoders — no
hand-rolled account bytes:

* `SyntheticPoolState::encode()` for the pool state: **Fund status** (the curve
  is open, not migrated — `decide_route` maps Fund → Curve, so the direct route
  is honest), the default fresh constant-product virtual reserves
  (virtual_base ≈ 1.073e15, virtual_quote ≈ 30.05 SOL), base = the mint,
  quote = WSOL, 6 / 9 decimals, with
  `auth_bump = raydium_launchlab::pda::auth_pda().1` (the canonical vault
  authority bump — the adapter derives the authority from the stored bump, so a
  wrong bump refuses the build);
* `encode_synthetic_global_config(RAYDIUM_LAUNCHLAB_CURVE_CONSTANT, &WSOL_MINT)`
  for the global config (constant-product curve);
* `encode_synthetic_platform_config(10_000, 0)` for the platform config (1%
  platform fee rate, no creator fee — the venue's own fee, separate from the
  tenant platform fee);
* two initialized 165-byte SPL token accounts for the pool vaults (the base
  vault holds the unsold 1e15 raw supply, the quote vault is empty — a fresh
  curve prices from the virtual reserves), authority = the canonical LaunchLab
  vault authority;
* the base mint and the WSOL mint (the LaunchLab route wraps/unwraps SOL, so the
  paper execution engine reads the WSOL mint when it settles the fill).

`sniper.trade_raydium_launchlab = true` routes LaunchLab launches directly;
`sniper.simulate_sell = false` skips the honeypot sell probe (paper mode never
broadcasts). The launch event is the harness pump event with its protocol
switched to `RaydiumLaunchLab` and its pool set to the fixture pool, event id
recomputed.

The test snipes one LaunchLab entry and asserts ONE projection: surface sniper,
mode paper (non-cash), asset SOL, venue **raydium-launchlab**, positive fee,
charge `sniper-fee:{intent}`, frozen intent policy (fee_bps 100, surface sniper),
and cross-tenant emptiness.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b40-inverted-witness.log`. Runner:
`/home/user/run-b40-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — LaunchLab entry call removed | the `project_tenant_sniper_fee(...)` call removed from the LaunchLab entry arm (the LaunchLab entry assesses a fee + freezes the policy but never projects it) | **RED** exit 101 — the LaunchLab projection test fails (no projection row, expected 1). The other ten tests stay green (curve entry/exit, CPMM entry, replay, disabled-fee, operator). |
| restored | call in place | **GREEN** — PG 11/0 |

W1 is the honest "before" witness: with the LaunchLab projection call removed, a
LaunchLab snipe assesses a fee but the tenant's projection journal stays empty —
the unproven state the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::sniper_fee_projection_pg` (10 + 1 new) | **11 / 0** |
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
| `module-sniper` lib | **260 / 0** |
| `sniper-suite` lib | **1107 / 0** |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 156 / 0 |

All 16 invocations exited 0 (`run-b40-targeted.sh`). Log:
`/home/user/b40-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

The **whole integration surface was re-run** to keep the batch protocol uniform:
`run-b40-full-coverage.py` builds one target, runs it, records the real result and
deletes the binary before the next (disk-bounded), with `POSTGRES_URL`, the RLS
logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and every live-venue variable
removed.

**Result: **243 targets · 1451 passed · 0 failed · 10 NOT_RUN · 1694s**.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are recorded
as NOT_RUN, never as passes. The target count is unchanged versus batch 39 (243);
the new test lives in the existing `sniper_fee_projection_pg` suite.

Workspace lib tests (`run-b40-lib.sh`): ****3497 / 0**** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 260, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
****4948****.

Release gates (`run-b40-final-gates.sh`): ****13/13 EXIT=0**** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN 2309), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 955, product
2307, migrations 91, test_count 3211.

Logs: `/home/user/b40-full-coverage.tsv`, `/home/user/b40-coverage-raw.log`,
`/home/user/b40-lib.log`, `/home/user/b40-final-gates.log`.

## 7. Limits — what this does NOT prove

* **Only the LaunchLab entry route is newly wired.** The remaining entry routes
  (PumpSwap, Raydium AMM v4, Jupiter) and the non-curve exit seams (PumpSwap /
  Raydium×3 / Jupiter) are still NOT projection-wired. The Jupiter entry assesses
  its fee only in the live/simulate branch (paper mode skips it) and uses a
  hardcoded client; the non-curve exit seams assess a fee but neither freeze nor
  project — later batches. PumpSwap and AMM v4 have no public synthetic pool
  encoder (a hand-encoded fixture is needed).
* **Only the Fund-status (open curve) LaunchLab pool is proven.** A migrated
  (Trade-status) pool routes to the migration target / Jupiter fallback; that
  hand-off is not projection-wired here.
* **A projection is NOT revenue.** The realized-revenue ledger (0081) is
  untouched; sniper fee RECOGNITION from a verified leg (GAP row 111) remains
  open. Paper projections are non-cash.
* **Paper mode against a scripted mock node + a synthetic pool.** No live chain
  or venue; no funded wallet; no verified fee leg; the pool is a synthetic
  fixture, not a mainnet pool. The live-mode journal guard / ambiguity latch
  branch is skipped in paper mode; the honeypot sell probe is disabled in the
  fixture.
* **The factory is still not wired into `main.rs` startup.** This batch proves
  the factory-built tenant sniper engine's LaunchLab entry, not the legacy
  startup path.
* **No multi-process / SIGKILL / partition proof.** The test is a factory engine
  over PostgreSQL rows in one test binary; the snipe runs in-process.
* **Projection writes are best effort.** The global ledger stays
  deployment-scoped; the Telegram / Polymarket fee surfaces remain open.

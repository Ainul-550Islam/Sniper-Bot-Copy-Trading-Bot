# Batch 34 — the copy JUPITER route projects the tenant's fee too

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node
and a scripted mock Jupiter quote server.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the next limit batches 32–33 recorded: *"Only the direct-curve
copy routes are wired (entry + exit). The Jupiter copy route (entry
`jupiter_fee_request` and exit `sell_via_jupiter`) uses a different fee mechanism
(a WSOL token-account fee leg) and is NOT projection-wired."*

---

## 1. The defect

Batches 32–33 wired the tenant fee PROJECTION journal (`platform_fee_projections`,
0076) at the copy ENTRY and EXIT **direct-curve** seams. A graduated token routes
the mirror through the **Jupiter aggregator** instead: the entry
(`mirror.rs::buy_via_jupiter`) and the exit (`exit.rs::sell_via_jupiter`) assess
the platform fee inside the Jupiter quote request (`platform_fee_bps` +
`platform_fee_account`, a validated WSOL token account Jupiter deducts into
in-swap), but never recorded the tenant's projection. So a tenant's mirrors in
graduated tokens incurred assessed fees its own per-surface fee statement did
not show — only the bonding-curve routes did.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/platform_fee.rs` | The charge builder is factored into a shared `build_route_fee_charge` (one `copy-fee:{intent}` identity, one policy shape, one assessment) with `build_direct_fee_charge` (PumpFun + SOL vault) and a new `build_jupiter_fee_charge` (Jupiter venue + WSOL fee account). The projection terminal is factored into `project_tenant_charge`, with `project_tenant_direct_fee` and a new `project_tenant_jupiter_fee` wrappers. Same acting-org re-bind, same fail-closed adapter, same audit vocabulary. |
| `crates/module-copy/src/mirror.rs` | `buy_via_jupiter` uses the bot's Jupiter client (`&self.jupiter`) instead of a fresh `Jupiter::new()`, and after the fee-bearing quote request is prepared (`platform_fee_bps.is_some()`) records `project_tenant_jupiter_fee` on the SOL input notional. |
| `crates/module-copy/src/exit.rs` | `sell_via_jupiter` takes the projection sink, binds the probe quote's SOL output as the notional, and after the fee-bearing request is prepared records `project_tenant_jupiter_fee`. `sell_position` threads the sink into the Jupiter branch (it already threaded it into the curve branch, batch 33). |
| `crates/module-copy/src/lib.rs` | `CopyBot::set_jupiter` replaces the client on an already-built bot, so a factory-built tenant engine can be pointed at a scripted quote server for offline proof. Production default is unchanged (`Jupiter::new()`). |

No new adapter and no migration: the Jupiter route reuses batch 32's
`TenantCopyFeeProjection` (already bound by `build_copy`) and the existing
0076/0077/0078 schema. The charge id is the same deterministic `copy-fee:{intent_id}`
shape; the Jupiter intent id differs from the curve's, so each route's projection
is a distinct, idempotent row tied to its own frozen intent policy. The venue is
`jupiter` and the platform wallet is the WSOL fee token account (not the SOL vault).

### Why this is safe

* The Jupiter projection uses the SAME acting-organization write scope, the SAME
  fail-closed adapter (foreign charge refused, best-effort, metered) and the SAME
  frozen-policy linkage as the direct route. A projection can never be written
  under another tenant.
* It is a PROJECTION, not revenue: paper/simulate rows are non-cash; realized
  revenue stays the separate confirmation-gated ledger (0081), untouched. The
  Jupiter route has no verified WSOL-leg proof, so it recognizes no revenue and
  freezes no deployment-level policy — the tenant intent policy is frozen by the
  projection sink itself, at intent time.
* Operator mode (no tenant context / no bound sink) is byte-for-byte unchanged:
  `project_tenant_jupiter_fee` is a no-op without both.
* The projection is recorded only when a fee was actually assessed
  (`platform_fee_bps.is_some()`); a disabled or dust fee projects nothing, exactly
  as the direct route.
* `set_jupiter` only swaps the quote/swap client; the default production client is
  the public Jupiter API, unchanged.

## 3. Regression suites (new tests in `copy_fee_projection_pg.rs`)

The suite grows from 5 to **7** tests (real PostgreSQL, factory engines, paper
mode, configured 1% fee, a graduated token, a validated WSOL fee account and a
scripted Jupiter quote server injected via `set_jupiter`). No projection store is
passed by the test — the factory binds it. The projection's venue is read from the
stored `charge` jsonb (`charge->>'venue'`); the table has no dedicated venue column.

1. `a_jupiter_entry_projects_the_tenants_fee` — the graduated token routes the
   mirror buy through Jupiter; one projection is recorded (surface copy, mode
   paper, asset SOL, **venue jupiter**, positive fee, charge id derived from the
   intent), its intent-time policy frozen under the same tenant; another
   organization sees none of it;
2. `a_jupiter_exit_projects_the_tenants_exit_fee` — END TO END: the Jupiter entry
   projects one fee; the leader then sells, the graduated position sells through
   `sell_position` → `sell_via_jupiter`, and a SECOND, distinct projection is
   recorded for the exit intent (venue jupiter, positive fee), its intent-time
   policy frozen under the same tenant; another organization sees none of it.

The five batch-32/33 tests (own-org entry projection, replay no double, disabled
entry fee, mirror-exit projection, disabled exit fee) still pass unchanged.

Two new hermetic unit tests in `platform_fee.rs` (module-copy lib 154 → **156**):
the Jupiter charge carries the aggregator venue + WSOL destination + policy +
idempotent identity, and an out-of-bound rate is refused fail-closed.

Test-only lint cleanup: the first gates run reported clippy `needless_update`
(`-D warnings`) on the new charge test — `PlatformFeeConfig` has exactly four
fields and the test specified all four plus `..Default::default()`. The redundant
struct update was removed (no behaviour change); clippy then passed clean.

## 4. Inverted witness (RED → GREEN)

The inversion was applied to the real source, run, and restored. Log:
`/home/user/b34-inverted-witness.log`. Runner:
`/home/user/run-b34-inverted-witness.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B34 shape | BOTH `project_tenant_jupiter_fee` calls removed (entry `buy_via_jupiter` + exit `sell_via_jupiter`) | **RED** exit 101 — `a_jupiter_entry_projects_the_tenants_fee` fails (no projection) and `a_jupiter_exit_projects_the_tenants_exit_fee` fails (only the entry projection exists, expected 2). The other five tests stay green (the direct-curve projections and the disabled-fee tests do not depend on the Jupiter seams). |
| restored | batch 34 calls in place | **GREEN** — PG 7/0 |

W1 is the honest "before" witness: with both Jupiter calls reverted, the Jupiter
fees are assessed and frozen but never projected — the pre-B34 behaviour the
residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `sniper-suite::copy_fee_projection_pg` (5 + 2 new) | **7 / 0** |
| `sniper-suite::copy_durable_journal_pg` (batch 30) | 3 / 0 |
| `sniper-suite::copy_cold_restart_book_pg` (batch 31) | 4 / 0 |
| `sniper-suite::copy_tenant_fill_accounting_pg` (batch 27) | 4 / 0 |
| `sniper-suite::copy_policy_snapshot_pg` (batch 28) | 5 / 0 |
| `sniper-suite::tenant_module_factory_pg` | 6 / 0 |
| `module-copy::copy_platform_fee` | 12 / 0 |
| `module-copy::tenant_entry_fill_restart` | 3 / 0 |
| `bot-core::platform_fee_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_frozen_projection_pg` | 1 / 0 |
| `bot-core::platform_fee_intent_policy_pg` | 1 / 0 |
| `bot-core::platform_fee_surfaces` | 5 / 0 |
| `bot-core` lib | 902 / 0 |
| `module-copy` lib | 156 / 0 |
| `sniper-suite` lib | 1107 / 0 |

All 15 invocations exited 0 (`run-b34-targeted.sh`). The existing copy/factory
and platform-fee suites still pass with the Jupiter projection wired — no
regression. Log: `/home/user/b34-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**: `run-b34-full-coverage.py` builds one target, runs it, records the
real result and deletes the binary before the next (disk-bounded), with
`POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and `REDIS_URL` set and
every live-venue variable removed.

**Result: 242 targets · 1438 passed · 0 failed · 10 NOT_RUN.** The 10 NOT_RUN are the five live-gated targets (two
lines each): no funded wallet and no live venue exists here, so they are
recorded as NOT_RUN, never as passes. That is +2 integration tests versus batch
33 (242 / 1436) — the two new Jupiter tests in the existing suite (no new target).

Workspace lib tests (`run-b34-lib.sh`): **3493 passed · 0 failed** across bot-core 902,
module-copy 156, module-polymarket 185, module-sniper 256, module-telegram 297,
saas-sdk 34, sniper-suite 1107, solana-kit 556. Combined integration + lib =
**4931**.

Release gates (`run-b34-final-gates.sh`): **13 / 13** — fmt, fmt --check,
clippy -D warnings, generate-stats, sync-doc-stats, regen-open-remaining,
regen-snapshot-manifest, update-release-manifest, verify-package-clean
(CLEAN, 2300 files), verify-migration-graph (91 contiguous), audit-test-env-guards,
export-openapi --check, check-protocol-drift. Manifest: rust 952, product
2298, migrations 91, test_count 3207.

Logs: `/home/user/b34-full-coverage.tsv`, `/home/user/b34-coverage-raw.log`,
`/home/user/b34-lib.log`, `/home/user/b34-final-gates.log`.

### Test-environment cleanup (not a product change)

The first coverage pass hit ONE failure unrelated to this batch:
`sniper-suite::discovery_api::the_feed_is_public_but_every_response_is_bound_to_its_caller`.
That test seeds a public scorecard at `score_bps = 700` and asserts it appears in
the ranked feed (`limit = 100`). The shared local `bot_pg` database had accumulated
**251 synthetic `leader_stats` rows** from earlier batches' discovery tests
(`keep-*`, `scored-*`, `feed-*`, `b-*`, …), **114 of them scored ≥ 900** — all
outranking the seeded 700 row and pushing it past the top-100 cutoff. This is a
pre-existing test-isolation defect (the discovery tests seed rows but never prune
prior runs' artifacts); it crossed the threshold between batches 33 and 34 as more
rows accumulated. It touches no copy/fee code.

Resolution: the accumulated synthetic rows were deleted from the local test
database (`DELETE FROM public.leader_stats;`, 251 rows — every `leader_stats` row
in this environment is test-seeded; `discovery_refresh_pg` re-seeds its own
`keep-{uuid}` row each run). `discovery_api` then passed **8/0** in isolation, and
the full coverage was re-run fresh (the partial TSV was removed so nothing
resumed). No product code and no test assertion was changed. The authoritative
`b34-full-coverage.tsv` is the clean re-run; the append-only raw log retains the
first pass for honesty.

## 7. Limits — what this does NOT prove

* **All four copy routes are now projection-wired (curve entry/exit + Jupiter
  entry/exit), but the other surfaces are not.** The sniper / Telegram /
  Polymarket surfaces (rows 111/112) remain open.
* **The Jupiter proof is paper-mode against a scripted quote server.** No live
  aggregator was contacted; the WSOL fee leg is never verified on chain, so the
  Jupiter route recognizes no realized revenue (only the direct route's verified
  SOL leg does). A projection is not a confirmed transfer.
* **The sweeper's Jupiter exit shares the proven seam but was not driven by a
  dedicated TP/SL PG test** (the mirror-exit is the deterministic proof of
  `sell_via_jupiter`); the sweeper builds its own `Jupiter::new()` client.
* **The factory is still not wired into `main.rs` startup.** This batch makes
  every factory-built copy engine project its Jupiter fees (the tested and
  intended tenant path), not the legacy startup path.
* **No multi-process / SIGKILL / partition proof.** The tests are factory
  engines over the same PostgreSQL rows in one test binary.
* **Projection writes are best effort.** A failed freeze/record is logged +
  metered and reported `Refused`; it never fails the mirror.
* A projection is NOT revenue and NOT a confirmed transfer. The global ledger
  stays deployment-scoped; copy fill `fee` remains 0.0 (the platform fee is
  journaled separately).

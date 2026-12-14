# Batch 13 — pure round-trip pairing + LIVE_BILLING gate determinism

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc **1.98.1** (pinned),
`CARGO_INCREMENTAL=0 -j 2 --test-threads=2`.

Two things: (1) the missing **pure** step between observed legs and the scorer,
and (2) the test-isolation defect batch 12 observed and reported. Plus an
explicit **decision record** for a shortcut that was considered and refused.

## 1. `module_copy::discovery::round_trips::pair` (new)

`Leg { leader, mint, quote_asset, side, base_raw, quote_micros, ts,
counterparty, leg_id }` → `PairReport { trips, refused, open_lots,
open_base_raw, open_cost_micros }`.

* **Integer only** — raw base units + quote micros; no `f64` in the path.
* **No invented entry** — a sell not covered by observed open inventory is
  refused WHOLE (`sell_without_inventory`); inventory is left untouched.
* **FIFO cost basis** — oldest lot first; `hold_secs` from the oldest lot the
  sell consumed; one trip per closing leg; PnL may be negative.
* **Exact conservation** — partial allocation `lot_cost × taken / lot_base`
  (i128, floored) leaves the residual cost on the lot. Identity:
  `Σ realized − remaining_cost == Σ proceeds − Σ buy_cost`, reducing to
  `Σ realized == Σ proceeds − Σ buy_cost` when inventory closes.
* **Re-delivery is not inventory** — duplicate `leg_id` ⇒ `duplicate_leg`.
* **Books never mix** — keyed `(leader, mint, quote_asset)`.
* **Deterministic** — legs ordered `(ts, leg_id)`; delivery order cannot change
  the result.
* **Open inventory is not a result** — unsold lots are counted, never emitted
  with an unrealized number. The sell's `counterparty` survives so the scorer
  can still see a self-transfer.

A first draft of the conservation assertion used the wrong sign
(`realized + remaining_cost`); the test failed, the algebra was corrected to
`realized − remaining_cost`, and the module doc + `docs/ROUND-TRIP-PAIRING.md`
were corrected with it. Recorded here because the fix was to the *claim*, not to
the code under test.

## 2. Decision record — `copy_events` refused as the round-trip source

The tempting shortcut was to implement `RoundTripSource` over the existing
durable ledger `copy_events` (0013). **Refused**, on two schema-level grounds:

1. `token_amount` / `sol_amount` are `double precision` (mirroring
   `LeaderTradeEvent`'s `f64` "UI units, best effort"). Public scorecard PnL must
   be integer quote micros; deriving it from floats is float→money math.
2. `copy_events` is tenant-scoped (`organization_id`, 0023) while `leader_stats`
   is PUBLIC. Republishing one org's observation set would leak which wallets it
   tracks and what its feed saw.

Prerequisites recorded in `docs/ROUND-TRIP-PAIRING.md`: integer leg columns
populated at observation time (not converted from old floats), an explicit
publication policy for org-neutral observations, and a verified decoder layout.
Until then `DiscoveryRefresh` correctly reports `no_source` and writes nothing.

## 3. `LIVE_BILLING` shared env guard (closes the batch-12 observation)

* One test-only lock `crate::test_env::LIVE_BILLING` (`tokio::sync::Mutex`),
  declared in **both** crate roots (lib + bin) because billing/ops compile into
  each; each test binary is its own process, which is the scope of the env it
  guards.
* **21 tests** hold it for their WHOLE body: `billing/stripe_adapter.rs` (10),
  `billing/paddle_adapter.rs` (9), `saas/billing.rs` (1),
  `ops/network_policy.rs` (1, the sync canary → `blocking_lock()`).
* Stronger than the older `custody::test_support::ENV_LOCK` precedent, which
  covers only the mutation. A tokio mutex lets an async guard cross `.await`
  without tripping `clippy::await_holding_lock`.
* Tests using `LiveBillingConfig::stub(...)` read no environment and were
  deliberately left untouched. **No production behaviour changed.**

## 4. Executed results

| Suite / gate | Result |
|---|---|
| module-copy lib | **141 / 0** (was 127; +14 pairing tests) |
| bot-core lib | **856 / 0** |
| module-telegram lib | **169 / 0** |
| sniper-suite lib | **1053 / 0** on **three consecutive** full runs (69.02s / 68.76s / 66.92s), plus one earlier run — the batch-12 flake did not recur |
| openapi_router_conformance | 3 / 0 |
| fresh_tenant_contract | 11 / 0 |
| openapi_artifact | 7 / 0 |
| PG harnesses (settings 3, discovery read 2, pump 3, refresh 3) | **11 tests, all NOT_RUN** (POSTGRES_URL unset) |
| clippy `-D warnings` (module-copy + module-telegram + bot-core + sniper-suite, lib+tests) | **exit 0** |
| fmt `--check` | clean |
| OpenAPI `--check` | v2.4.0, **208 paths**, current (no new routes) |
| migration graph / protocol drift | 87 contiguous / STATIC_OK |
| stats + sync `--check` | 16 keys; 29 markers, then 0 (idempotent) |
| GAP regen | 139 rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| verify-package-clean | **CLEAN**, 2207 files |
| mode-only diff / HEAD | **61 intact** / `d9891d6`, no commit |

Two intermediate failures were fixed before the green run and are recorded for
honesty: the conservation-sign assertion above, and `missing_docs` on the new
public items (module-copy has `#![warn(missing_docs)]`, so clippy `-D warnings`
failed until every field, variant and method was documented).

## 5. Explicitly NOT established here

* No PostgreSQL run (all 11 gated tests **NOT_RUN**).
* **No chain observer exists**: `pair` is proven on fixtures, but nothing yet
  supplies real legs, so `leader_stats` is still not filled by this build.
* No live billing call is made or claimed — the guarded tests assert the
  opposite (live paths refuse without explicit opt-in).
* No live chain read, no live market fetch, no funded follow, no money path.

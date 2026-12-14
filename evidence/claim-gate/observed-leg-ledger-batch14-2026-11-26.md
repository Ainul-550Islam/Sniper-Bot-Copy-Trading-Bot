# Batch 14 — public observed-leg ledger (0088) + first real RoundTripSource

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc **1.98.1** (pinned),
`CARGO_INCREMENTAL=0 -j 2 --test-threads=2`.

> Environment note: the sandbox restarted again before this batch's gates (6th
> time). `~/.cargo`, `target/`, `/swapfile` and `/tmp` were wiped; the pinned
> toolchain, a 6 GiB swapfile and gitleaks 8.28.0 were reinstalled before any
> gate ran. No result below is carried over from a previous environment.

Batch 13 refused to derive public scorecards from `copy_events` and recorded the
prerequisites. Batch 14 satisfies the two **structural** ones and attaches the
first real `RoundTripSource`. The chain observer itself remains open.

## 1. Migration 0088 `public.market_trade_legs`

Follows the `market_candles` (0083) precedent, not a new policy:

* **No tenant column** (`organization_id`/`org_id`/`tenant_id` absent), so the
  table is outside the `tenant_org_isolation` set. Nothing is copied from a
  tenant's private rows — an observer writes public observations directly.
* **Integer only**: `base_raw bigint > 0`, `quote_micros bigint >= 0`, plus
  `base_decimals`/`quote_decimals smallint 0..18` on every row. No `real`,
  `double precision` or `numeric` column.
* **Immutable economics**: `leg_id` PRIMARY KEY; no UPDATE path anywhere.
* `side IN ('buy','sell')`, non-empty identity/source, `ts_ms >= 0`; indexes
  `(leader, mint, quote_asset, ts_ms)` and `(ts_ms)`.

## 2. `MarketTradeLegRepo`

* `upsert_batch`: validate-then-insert with `ON CONFLICT (leg_id) DO NOTHING`.
  Identical re-delivery ⇒ `duplicates`; **different economics ⇒
  `conflicting_redelivery` and the whole transaction aborts**, so a partial
  restatement cannot land. Returns `LegWriteReport { inserted, duplicates }`.
* `legs_since(since_ms, limit)`: ordered `(ts_ms, leg_id)`; limit 0 or
  > `MAX_LEG_READ_LIMIT` (10 000) refused.
* `prune_before(cutoff_ms)`: public-data retention.

## 3. `LedgerRoundTripSource` — first real `RoundTripSource`

* Reads the ledger through a `LegStore` trait (real impl on the repo, fake in
  tests) and pairs with the pure batch-13 `pair()`.
* **A truncated read is refused, never scored** — exactly `limit` rows ⇒ `Err`,
  because a partial book could mis-attribute a cost basis.
* **An unusable row is refused, not coerced**; refusals and open inventory are
  logged with counts. `name()` = `market_trade_legs`.
* `main.rs` now attaches it (`from_db(db, MAX_LEG_READ_LIMIT)`) instead of
  spawning the refresh job with no source.

**The chain observer that WRITES legs is still open.** Until it runs the ledger
is empty, the source returns no trips, and the job reports `empty_observation`
and writes nothing.

## 4. A real defect the tests caught

`an_unusable_row_is_refused_and_the_rest_still_pairs` failed on the first run.
Cause: `DateTime::from_timestamp_millis(-1)` is **valid** (a 1969 timestamp), so a
row with a negative epoch passed mapping and became a 1969 "buy" that took FIFO
priority over every real lot — silently corrupting the cost basis. The ledger
CHECK forbids negative `ts_ms`, but the source had no guard of its own. Fixed by
refusing `ts_ms < 0` in `to_leg`, with a comment explaining why the constructor
alone is not a guard. This was a product fix, not a test relaxation.

## 5. Executed results

| Suite / gate | Result |
|---|---|
| bot-core lib | **863 / 0** (was 856; +7 ledger tests) |
| module-copy lib | **141 / 0** |
| module-telegram lib | **169 / 0** |
| sniper-suite lib | **1061 / 0** (was 1053; +8 source tests) |
| openapi_router_conformance | 3 / 0 |
| fresh_tenant_contract | 11 / 0 |
| openapi_artifact | 7 / 0 |
| PG harnesses (5 files: legs 4, settings 3, discovery read 2, pump 3, refresh 3) | **15 tests, all NOT_RUN** (POSTGRES_URL unset) |
| clippy `-D warnings` (4 crates, lib+tests) | **exit 0** |
| fmt `--check` | clean |
| OpenAPI `--check` | v2.4.0, **208 paths**, current (no new routes) |
| migration graph | **88 contiguous** (was 87) |
| protocol drift | STATIC_OK |
| stats + sync `--check` | 16 keys; 64 markers, then 0 (idempotent) |
| GAP regen | 139 rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| `check-rls-coverage.sh` | **NOT_RUN** — the script requires Docker or a local PostgreSQL (`initdb`/`pg_ctl`), neither is present. It printed FAIL for that reason; this is an unmet external requirement, **not** a coverage pass. The equivalent properties are proved hermetically (see below) and asserted against `information_schema` in the PG harness. |
| verify-package-clean | **CLEAN**, 2213 files |
| mode-only diff / HEAD | **61 intact** / `d9891d6`, no commit |

Hermetic substitute for the unavailable RLS run:
`db::market_trade_legs::tests::the_migration_is_public_and_integer_only` strips
SQL comments and asserts the schema has no tenant column, no float type, and the
exact integer/side/PK constraints.

## 6. Intermediate failures, recorded not hidden

1. The FIFO defect in §4 (product fix).
2. `clippy::type_complexity` on an 11-tuple economic identity → replaced with a
   `same_economics(&self, other)` comparison; then again on the test's
   `Vec<(fn(...), Error)>` → a named `type Case` alias.
3. Two `&[row.clone()]` slices in the new harness → `std::slice::from_ref`.
4. **Two self-referential test traps**: a contract test asserting the file does
   not contain `DO UPDATE` found its own string literal (fixed by building the
   needle at runtime), and the migration test found `double precision` in the
   migration's explanatory **comment** (fixed by stripping comments and
   normalising whitespace before asserting).

## 7. Explicitly NOT established here

* No PostgreSQL run: all 15 gated tests **NOT_RUN**, and the RLS coverage script
  could not run at all.
* **No chain observer exists**, so neither `market_trade_legs` nor `leader_stats`
  is actually populated by this build. No live chain read, no verified decoder
  layout, no funded follow, no money path.

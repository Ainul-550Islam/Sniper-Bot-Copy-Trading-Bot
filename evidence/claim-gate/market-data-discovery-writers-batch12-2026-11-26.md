# Batch 12 — the writer halves: candle persistence pump + discovery refresh job

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc **1.98.1** (rust-toolchain pin),
`CARGO_INCREMENTAL=0 -j 2 --test-threads=2`.

> Environment note: the sandbox restarted before this batch's gates (5th time in
> this engagement) and wiped `~/.cargo`, `target/`, `/swapfile` and `/tmp`. The
> toolchain was reinstalled at the pinned 1.98.1, a 6 GiB swapfile recreated, and
> gitleaks 8.28.0 re-fetched to `/tmp` before any gate was run. No gate result
> below was carried over from a previous environment.

Scope: batch 11 shipped two READ surfaces over public tables that nothing was
filling. Batch 12 adds the two WRITER loops — `CandlePump` → `market_candles`
(0083) and `DiscoveryRefresh` → `leader_stats` (0085) — plus the config key the
pump needs. **No chain observer and no live tape adapter is invented.** Neither
writer is a money path.

## 1. `CandlePump` (`crates/server/src/market_data_pump.rs`)

* `OhlcAggregator` over `[market_data]`; ingress is a bounded non-blocking
  channel (`TickIngest::offer` → `Backpressure` / `Closed`, never a false
  "persisted").
* `CandleSink` trait; real impl on `MarketCandleRepo`. Every
  `flush_interval_secs` it drains `take_dirty()` and upserts.
* **Failed write ≠ success.** Because `take_dirty` clears dirty marks, drained
  candles are held in a bounded retry set (`MAX_PENDING_CANDLES` = 50 000) until
  the sink confirms the WHOLE batch. A partial confirmation is `write_unconfirmed`
  and retried (upsert is idempotent on `(mint, timeframe, bucket_start_ms)`).
* Retry-set overflow evicts oldest buckets and counts them (`pending_dropped`).
* Invalid ticks refused before aggregation; invalid candles refused before the
  write. `persist = false` / no db ⇒ `not_persisted`, never `candles_written`.
* Retention prune every 300 s in memory and (with a sink) in the store.
* `PumpStats` exposes every refusal, failure and drop.

## 2. `DiscoveryRefresh` (`crates/server/src/discovery_refresh.rs`)

* `RoundTripSource` is the seam for the (still open) chain observer; scoring uses
  the EXISTING pure `module_copy::discovery::score_all` — realized PnL, integer
  micros, wash filter, `min_samples`, versioned `method_version`. No scoring is
  re-implemented here.
* Quote assets come from the observations, never assumed. Observer lookback is
  the widest configured window.
* `LeaderStatsSink` trait; real impl on `LeaderStatsRepo`. Rows count as written
  only on whole-batch confirmation.
* **Empty or failed observation never wipes history**: zero trips ⇒ zero writes
  AND zero deletes; source error ⇒ zero writes. Outcomes: `no_source`,
  `source_failed`, `empty_observation`, `written`, `nothing_to_store`,
  `sink_failed`.
* Ineligible leaders keep their honesty columns and are never ranked.

## 3. Wiring + config

* `main.rs`: candle pump attached when `market_data.candles_enabled` (sink only
  when `persist` AND a database; otherwise a WARN that candles stay in memory),
  ingress handle retained, and an explicit log that it awaits a verified tape
  source. Discovery job spawned when `copy.discovery.enabled` +
  `refresh_interval_secs > 0` + database; with no source it logs that
  `leader_stats` will NOT be refreshed and exits instead of idling falsely.
* New `[market_data].flush_interval_secs` (default **5**, must be > 0 when
  `candles_enabled`), env `MARKET_DATA_FLUSH_INTERVAL_SECS`, synced across
  `config.rs` (field + default + env + validation), `config.toml.example`,
  `.env.template` — the same three places as every other `[market_data]` key
  (README has no market-data env table, so it is deliberately untouched).

## 4. Executed results

| Suite / gate | Result |
|---|---|
| bot-core lib | **856 / 0** (was 855; +1 config test) |
| module-telegram lib | **169 / 0** (unchanged) |
| sniper-suite lib | **1053 / 0** (was 1036; +9 pump, +8 refresh) — see §5 |
| openapi_router_conformance | 3 / 0 |
| fresh_tenant_contract | 11 / 0 |
| openapi_artifact | 7 / 0 |
| market_data_pump_pg | 3 tests, all **NOT_RUN** (POSTGRES_URL unset) |
| discovery_refresh_pg | 3 tests, all **NOT_RUN** (POSTGRES_URL unset) |
| clippy `-D warnings` (3 crates, lib+tests) | **exit 0** |
| fmt `--check` | clean |
| OpenAPI export + `--check` | v2.4.0, **208 paths** (unchanged — no new routes), current |
| migration graph / protocol drift | 87 contiguous / STATIC_OK |
| stats 16 keys + sync `--check` | idempotent (36 markers, then 0) |
| GAP regen | 139 rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| snapshot / release manifest | regenerated |
| verify-package-clean (gitleaks on PATH) | **CLEAN**, 2204 files |
| mode-only diff / HEAD | **61 intact** / `d9891d6`, no commit |

## 5. A pre-existing flake, reported not hidden

The FIRST full `sniper-suite --lib` run in this batch returned **1052 passed /
1 failed**: `billing::paddle_adapter::tests::paddle_handles_missing_url`.

* It is **not** caused by batch 12 (billing is untouched by this batch).
* Root cause: that test sets the process-global `LIVE_BILLING=1` and restores it,
  while other tests concurrently set/remove/read the same variable — 56 mutation
  sites across `saas/billing.rs`, `billing/stripe_adapter.rs`,
  `billing/paddle_adapter.rs`, `ops/network_policy.rs`, plus readers in
  `saas/checkout.rs`, `saas/crypto_billing.rs`, `billing/live_provider_contract.rs`,
  `ops/provider_contract.rs`, `ops/external_evidence*.rs`. Batch 12's extra tests
  changed interleaving and surfaced it.
* Proof it is an isolation race, not a code defect: the paddle subset passes
  **11 / 0** at `--test-threads=1` AND at `--test-threads=2`; two subsequent full
  runs each returned **1053 / 0**.
* **Still OPEN (batch 13 candidate):** one shared env guard covering every
  `LIVE_BILLING` reader and writer test (the crate already has a partial
  precedent in `custody::test_support::ENV_LOCK`, which only covers the mutation,
  not the whole test body). Not attempted here to keep this batch's diff scoped.

## 6. Explicitly NOT established here

* No PostgreSQL run of either new harness (**NOT_RUN**), so no real
  pump→table→panel or refresh→table→discovery round trip is claimed.
* **No chain round-trip observer and no live tape adapter exists**: with nothing
  attached, `market_candles` and `leader_stats` are not filled by this build.
* No live chain read, no live market fetch, no funded follow, no money path.
* `leader_stats` retention pruning is deliberately not automated in this batch;
  rows carry `computed_at` so a reader can see their age.

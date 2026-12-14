# The writer halves: candle persistence + discovery refresh (Part A batch 12)

Batch 11 shipped two **read** surfaces over public tables that nothing was
filling: the Telegram token panel (`market_candles`, 0083) and the copy discovery
API (`leader_stats`, 0085). Batch 12 adds the two **writer** loops, and is
deliberately explicit about the one piece that is still missing: a verified
chain/tape observer.

```text
[verified tape adapter]  --TradeTick-->  CandlePump  --confirmed batch-->  market_candles  -->  Telegram panel
[chain round-trip observer] --RoundTrip--> DiscoveryRefresh --score_all--> leader_stats     -->  discovery API
        ^ OPEN (nothing ships)                  ^ batch 12                    ^ 0083/0085          ^ batch 11
```

Neither writer is a money path. They write public market observations and public
analytics rows. Following a leader still goes through the tenant's own copy
configuration, risk engine, ownership claims and executor.

## 1. `CandlePump` (`crates/server/src/market_data_pump.rs`)

* Owns an `OhlcAggregator` built from `[market_data]`; folds observed
  `TradeTick`s into integer buckets (open/close decided by timestamp, duplicates
  by `trade_id`, late corrections bounded by `late_correction_ms`).
* Ingress is a **bounded, non-blocking channel** (`TickIngest::offer`). A feed is
  never stalled by storage; a refused tick returns `Backpressure` or `Closed` so
  the caller cannot report it as persisted.
* Every `flush_interval_secs` it drains `take_dirty()` and upserts through
  `CandleSink` (implemented by `MarketCandleRepo`).
* **A failed write is not a success.** `take_dirty` clears the dirty marks, so
  drained candles are held in a bounded retry set (`MAX_PENDING_CANDLES` =
  50 000) until the sink confirms the *whole* batch. A partial confirmation is
  treated as unconfirmed and retried — the upsert is idempotent on
  `(mint, timeframe, bucket_start_ms)`.
* Overflow evicts the oldest buckets and **counts** them (`pending_dropped`);
  it never silently truncates.
* Invalid candles are refused before the write (`candles_invalid`), invalid ticks
  before aggregation (`ticks_invalid`).
* `persist = false` (or no database) ⇒ in-memory ring only; drained buckets are
  counted as `not_persisted`, never as written.
* Retention: every 5 minutes it prunes expired buckets from memory and, when a
  sink is attached, from the store (`retention_days`, `0` = keep everything).
* Counters (`PumpStats`): accepted/applied/corrected/refused/invalid ticks,
  `gap_filled`, `gaps_skipped`, `candles_written`, `write_failures`,
  `write_unconfirmed`, `not_persisted`, `pending_dropped`, `pruned_memory`,
  `pruned_store`, `prune_failures`.

**No tape source ships in this build.** `main.rs` attaches the pump when
`market_data.candles_enabled`, retains the ingress handle, and logs that it is
awaiting a verified adapter. Until one sends ticks, nothing is aggregated and
nothing is written. The pump never synthesizes a trade or a price; gap-fill
buckets are produced only if `market_data.gap_fill` is on, stay marked
`is_gap_fill`, and are refused by the batch-11 panel source.

## 2. `DiscoveryRefresh` (`crates/server/src/discovery_refresh.rs`)

* Takes CLOSED round trips from `RoundTripSource` — the seam a chain observer
  plugs into — and scores them with the **existing pure** scorer
  (`module_copy::discovery::score_all`): realized PnL only, integer quote micros,
  wash/self-transfer filter, `min_samples` gate, versioned `method_version`.
  This job does not re-implement scoring.
* Quote assets are taken from the observations themselves, never assumed; the
  scorer runs once per asset. The observer lookback is the widest configured
  window, so a `90d` window is not scored from a 7-day read.
* Rows go to `LeaderStatsSink` (implemented by `LeaderStatsRepo`). A row is only
  counted as written when the sink confirmed the whole batch.
* **An empty or failed observation never wipes history.** Zero trips ⇒ zero
  writes *and zero deletes* (`empty_observation`); a source error ⇒ zero writes
  (`source_failed`). Existing scorecards keep their own `computed_at`, so a
  reader can always see their age.
* Ineligible leaders are stored with their honesty columns (`eligible = false`,
  `score_bps = NULL`, `min_samples`) and are never ranked by the read API.
* Outcomes: `no_source`, `source_failed`, `empty_observation`, `written`,
  `nothing_to_store`, `sink_failed`.

**No chain observer ships in this build.** With `copy.discovery.enabled` and a
database, `main.rs` spawns the job with no source; it logs that `leader_stats`
will NOT be refreshed and exits, rather than running an idle timer that pretends
to refresh. `refresh_interval_secs = 0` or `enabled = false` spawns nothing.

## 3. Configuration

| Key | Default | Notes |
|---|---|---|
| `[market_data].candles_enabled` | `false` | master switch for aggregation |
| `[market_data].persist` | `false` | requires `candles_enabled`; writes 0083 |
| **`[market_data].flush_interval_secs`** | **`5`** | **new in batch 12**; must be > 0 when `candles_enabled` |
| `[market_data].retention_days` | `30` | `0` = keep everything |
| `[copy.discovery].enabled` | `false` | master switch for the refresh job |
| `[copy.discovery].refresh_interval_secs` | `900` | `0` = never (no job spawned) |

Env: `MARKET_DATA_FLUSH_INTERVAL_SECS`. The new key is synced across
`crates/core/src/config.rs` (field + default + env override + validation),
`config.toml.example` and `.env.template` — the same three places every other
`[market_data]` key lives.

## 4. Verification status (honest)

Local, hermetic (executed):

* `market_data_pump` unit tests: provenance-preserving write, **failed write
  retained then confirmed on the next pass**, partial write treated as
  unconfirmed, no-sink mode claims nothing, duplicate trade does not inflate a
  bucket, invalid tick refused, retention cutoff exact, closed/full ingress
  refused.
- `discovery_refresh` unit tests: versioned rows written, `no_source` writes
  nothing, source failure writes nothing, **empty observation neither writes nor
  deletes**, sink failure not counted as written, ineligible row keeps its
  honesty columns, widest-window lookback, disabled config spawns no job.

**NOT_RUN here** (no PostgreSQL in this environment):

* `crates/server/tests/market_data_pump_pg.rs` — ticks → persisted candle →
  **read back through the batch-11 `CandlePanelSource`**; re-delivered trade does
  not inflate the stored bucket; retention prune removes an expired bucket.
* `crates/server/tests/discovery_refresh_pg.rs` — observed trips → versioned
  scorecard discoverable via `ranked`; ineligible stored but never ranked; an
  empty second pass leaves `computed_at` and the numbers untouched.

**Still open / not claimed:** the chain round-trip observer and the live tape
adapter themselves, any live chain read, any live market fetch, and any funded
follow. `leader_stats` retention pruning is intentionally not automated in this
batch (deleting analytics history needs its own decision); rows carry
`computed_at` so staleness is visible to a reader.

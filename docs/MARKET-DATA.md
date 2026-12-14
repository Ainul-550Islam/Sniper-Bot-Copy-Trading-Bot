# Public market data — candles and token metadata (Part A)

Status: **implemented in `bot-core`, storage layer ready, not yet wired to a
tape or an HTTP surface.** This page states exactly what exists, what it
guarantees, and what is still open, so nobody reads a config key as a promise
the runtime already keeps.

---

## 1. What is public and why it has no tenant column

A candle and a token symbol are facts about a public mint. They are identical
for every organization, so `market_candles` (migration 0083) deliberately has
**no `organization_id`** and the repository applies **no tenant predicate**.
Adding a tenant column would store the same public price history N times and
would let one tenant's write shadow another tenant's chart.

`scripts/check-rls-coverage.sh` inspects tables that carry a tenant column;
`market_candles` is outside that set by design, and the migration header says
so.

---

## 2. Integer contract

| Quantity | Unit | Type |
|---|---|---|
| `open/high-low/close_micros` | micros of quote per **one whole base token** | `bigint` |
| `volume_base_raw` | raw base units as the venue reported them | `bigint` |
| `volume_quote_micros` | quote micros | `bigint` |
| `trade_count`, `correction_count` | counts | `integer` |

```
price_micros = quote_raw × 1e6 × 10^base_decimals
               ────────────────────────────────────
               base_raw × 10^quote_decimals
```

Computed in `i128`, rounded **HALF-UP**, then checked into `i64`. An overflow
is **refused** (`price_overflow`), never wrapped. Decimal counts above 18 are
refused (`decimals_out_of_range`) — that is a bound on the arithmetic, not a
claim about what a chain permits.

No `f64` participates in candle math. The only float conversion is the
existing display boundary `billing::platform_fee::micros_to_units`, exposed as
`Candle::close_units()`.

**The input is the raw tape.** `models::Trade` carries `f64` amounts for
display and PnL and is deliberately **not** a candle source: converting a
float back into raw units would invent precision the venue never reported.

---

## 3. Bucketing, duplicates, corrections

* Timeframes are a closed vocabulary: `1s`, `1m`, `5m`, `1h`. Bucket start is
  a **floor** of the timestamp, never a round.
* A re-delivered trade (same `trade_id` in the same bucket) is a
  **`Duplicate`** — it never double-counts volume.
* Open and close are decided by **timestamp**, not arrival: a late trade that
  happened earlier becomes the open, and the later trade stays the close.
  Inside one millisecond, arrival order decides.
* A trade that arrives out of order increments **`correction_count`**, so a
  chart can explain why a historical candle changed.
* Corrections are bounded by `late_correction_ms`. Beyond that window the
  answer is **`TooLate`** and history stays frozen.
* A bucket that was evicted or pruned is **never resurrected**
  (`BucketEvicted`): folding one late trade into a vanished bucket would
  publish it as if it were the whole period. A period that simply never had
  trades (gap fill off) is still open and may receive its first trade.

---

## 4. Gap fill is a rendering convenience, never evidence

When `gap_fill = true`, empty periods between two traded buckets are emitted
as **flat** candles carried forward from the previous close:

* `is_gap_fill = true`, `trade_count = 0`, both volumes `0`,
* `open = high = low = close`, no `first/last_trade_ts_ms`,
* `source` names the tape the carry-forward came from.

A hole wider than the ring can hold is **declared**: the report carries
`gaps_skipped` alongside `gap_filled`. Nothing is invented to fill it and
nothing is silently truncated. With `gap_fill = false` the hole simply stays
absent.

`Candle::validate()` re-checks every 0083 CHECK constraint in Rust before SQL,
so a contradictory row is refused with a stable label
(`inconsistent_candle`) instead of a database error.

---

## 5. Storage guards (`db::market_candles`)

The upsert carries one load-bearing guard:

```sql
WHERE EXCLUDED.trade_count >= public.market_candles.trade_count
```

* a **gap candle cannot overwrite real activity** (0 ≥ N is false), and
* a **stale snapshot cannot roll a bucket back** (fewer trades loses).

`correction_count` is kept with `GREATEST`, so a late trade recorded by
another replica is not lost. `upsert_batch` returns how many rows the database
actually accepted — a guarded skip is reported, not hidden.

Reads are keyset-paginated (`before_ms`, newest `limit`, returned oldest →
newest); `limit = 0` or `> 1000` is refused. `prune_before(cutoff_ms)` is the
retention sweep.

---

## 6. Token metadata cache

* Every record must name a non-empty **`source`**; a record without one is
  refused at insert, so a bad upstream payload cannot become the cached truth.
* **A miss invents nothing** — no symbol guessed from a mint, no assumed
  decimals. The caller must fetch from a verified provider or refuse.
* `get()` returns **fresh only**. `lookup()` may return an expired entry but
  tags it `fresh: false` with its `age_ms`, so a stale fallback is an explicit
  choice, never an accident.
* `token_meta_ttl_secs = 0` **disables caching** (`NotCached`) rather than
  caching forever. The count bound evicts the oldest insert.
* `counters()` exposes `(hits, misses, expired)`; `peek()` does not move them.

---

## 7. Configuration

`[market_data]` (all strict, `deny_unknown_fields`):

| Key | Default | Meaning |
|---|---|---|
| `candles_enabled` | `false` | build candles at all |
| `timeframes` | `["1m","5m","1h"]` | closed vocabulary, duplicates refused |
| `persist` | `false` | requires `candles_enabled`; writes 0083 |
| `retention_days` | `30` | `0` keeps everything (ring bound still applies) |
| `max_buckets_per_series` | `4096` | must be > 0 |
| `gap_fill` | `true` | flat placeholders as described above |
| `late_correction_ms` | `5000` | how far back history may change |
| `token_meta_ttl_secs` | `3600` | `0` disables the cache |
| `token_meta_max_entries` | `4096` | must be > 0 when the TTL is on |

Env equivalents are in `.env.template` and
`docs/ENVIRONMENT-VARIABLE-REGISTER.md`.

---

## 8. What is NOT done yet (no claim is made)

* **No tape wiring.** Nothing feeds `OhlcAggregator::apply` in the running
  server yet, so `candles_enabled = true` builds nothing until the feed wiring
  lands. The raw-amount source must be the venue observation, not the `f64`
  trade model.
* **No persistence loop.** `MarketCandleRepo` exists and `take_dirty()` is the
  drain point, but no background task calls it yet; `persist = true` has no
  writer today.
* **No HTTP surface.** The public candle/token endpoints belong to the server
  data-plane batch; `openapi/*` has not changed for this module.
* **PostgreSQL not exercised here.** `crates/core/tests/market_candles_pg.rs`
  is env-gated and prints `NOT_RUN: market_candles_pg requires POSTGRES_URL`
  in this environment. The four properties it proves (gap cannot overwrite,
  stale cannot roll back, keyset pagination, retention + refusal) are
  therefore **unverified against a real database**.

## 9. Evidence that does exist

`cargo test -p bot-core --lib` — the `market_data::ohlc`,
`market_data::token_meta` and `db::market_candles` unit suites cover: integer
price/volume math and HALF-UP rounding, overflow refusal, every malformed
input label, OHLC by timestamp, duplicate suppression, late correction with
`correction_count`, the frozen window, flat gap shape, wide-hole declaration,
ring eviction and the no-resurrection rule, per-timeframe bucketing,
deterministic drain, retention, multi-mint isolation, replay determinism, the
0083 row contract, and the cache's fresh/stale/miss/TTL-off/bound semantics.

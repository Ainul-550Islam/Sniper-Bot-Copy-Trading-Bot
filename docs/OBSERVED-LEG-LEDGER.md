# The public observed-leg ledger (Part A batch 14)

Batch 13 refused to derive public scorecards from `copy_events` (float amounts,
tenant-scoped) and recorded the prerequisites. Batch 14 satisfies the two
structural ones and attaches the **first real `RoundTripSource`**.

```text
[chain observer]  --observed legs-->  market_trade_legs (0088)  --pair()-->  RoundTrip
      ^ STILL OPEN                        ^ batch 14                            ^ batch 13
                                                                                  |
                                            leader_stats (0085)  <-- score_all ---+
                                                   ^ batch 12 refresh job
                                                   |
                                            discovery read API (batch 11)
```

## 1. Migration 0088 `public.market_trade_legs`

Follows the `market_candles` (0083) precedent exactly:

* **No tenant column.** A trade a wallet made on a public venue is a public
  fact, identical for every organization. The table is therefore outside the
  `tenant_org_isolation` policy set (`scripts/check-rls-coverage.sh` only
  inspects tables that have `organization_id`/`org_id`/`tenant_id`). Nothing is
  copied from a tenant's private rows — an observer writes observations directly.
* **Integer only.** `base_raw` (raw base units), `quote_micros` (quote micros,
  fees already included), plus `base_decimals`/`quote_decimals` on every row so a
  consumer never guesses a unit. No `real`, `double precision` or `numeric`
  column exists.
* **Immutable economics.** `leg_id` is the primary key (venue identity). There is
  no UPDATE path anywhere in the repository.
* Constraints mirror the Rust validation: non-empty `leg_id`/`leader`/`mint`/
  `quote_asset`/`source`, `side IN ('buy','sell')`, `base_raw > 0`,
  `quote_micros >= 0`, decimals `0..18`, `ts_ms >= 0`.
* Indexes: `(leader, mint, quote_asset, ts_ms)` for the pairing walk and
  `(ts_ms)` for windowed reads and retention.

## 2. `MarketTradeLegRepo` (`crates/core/src/db/market_trade_legs.rs`)

| Operation | Behaviour |
|---|---|
| `upsert_batch` | Validates every row first (stable label, not a DB error). `INSERT … ON CONFLICT (leg_id) DO NOTHING`. A re-delivery with **identical** economics is counted as `duplicates`; with **different** economics it is `conflicting_redelivery` and the **whole transaction is aborted**, so a partial restatement can never land. Returns `LegWriteReport { inserted, duplicates }`. |
| `legs_since(since_ms, limit)` | Ordered `(ts_ms, leg_id)` so pairing is deterministic. `limit` 0 or > `MAX_LEG_READ_LIMIT` (10 000) is refused. |
| `prune_before(cutoff_ms)` | Public-data retention, not tenant scoped. |

A contract test asserts the SQL keeps `ON CONFLICT (leg_id) DO NOTHING`, keeps
the `conflicting_redelivery` refusal, and contains **no** upsert-update path.

## 3. `LedgerRoundTripSource` (`crates/server/src/ledger_round_trip_source.rs`)

Implements `DiscoveryRefresh`'s `RoundTripSource` over a `LegStore` trait (real
impl on the repo, fake in tests, so behaviour is provable without PostgreSQL).

* **A truncated read is refused, never scored.** If the store returns exactly
  the requested limit, the book may be missing inventory and pairing could
  mis-attribute a cost basis — the pass returns `Err` instead of a number.
* **An unusable row is refused, not coerced.** An unknown `side` or an impossible
  timestamp is logged and skipped; it never becomes a buy by default.
* **Refusals are surfaced.** Pairing refusals and open inventory are logged with
  counts, so an operator can see why a leader has fewer trips than trades.
* **A sell whose buy is outside the lookback yields no trip** — an honest
  refusal, never an invented entry price. The refresh job's lookback is the
  widest configured window.
* `name()` is `market_trade_legs`, so every refresh report names its provenance.

## 4. Wiring

`main.rs` now attaches `LedgerRoundTripSource::from_db(db, MAX_LEG_READ_LIMIT)`
when a database is present and `copy.discovery.enabled` with
`refresh_interval_secs > 0`. Previously the job was spawned with no source and
exited immediately; now it runs against the ledger.

**The chain observer that WRITES legs is still open.** Until it exists and runs,
the ledger is empty, the source returns no trips, and the refresh job reports
`empty_observation` and writes nothing. That is the honest state — not a
fabricated ranking.

## 5. Verification status (honest)

Local, hermetic (executed):

* Repo unit tests: a well-formed leg validates; all eleven refusal labels;
  `side` is never defaulted; the immutability contract strings; the bounded read
  limit; validation errors are prefixed and non-retryable.
* Source unit tests: stored legs → exact closed trips; **truncated read
  refused**; store failure propagated; unusable rows refused while the rest
  still pairs; empty ledger → empty observation; sell-without-buy → no trip;
  limit clamped to the repository bound; **end-to-end ledger → `score_all` →
  scorecard row** through the real refresh job with a recording sink.

**NOT_RUN here** (no PostgreSQL): `crates/server/tests/market_trade_legs_pg.rs`
— idempotent re-delivery vs **conflicting re-delivery aborting the whole batch**,
the table having **no tenant column and no float column**, stored legs refreshing
into a public scorecard, and retention pruning.

**Still open / not claimed:** the chain observer itself (verified decoder layout
required), any live chain read, and therefore any actual population of the
ledger or of `leader_stats`. No money path is touched.

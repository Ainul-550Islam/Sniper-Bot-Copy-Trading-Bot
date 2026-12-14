# Part A batch 5 — copy discovery, wallet tracker, durable feed replay (2026-11-26)

Environment: sandbox restarted since batch 4 — toolchain 1.98.1 reinstalled,
6 GiB swap recreated, dependencies re-fetched and rebuilt from scratch.
2 vCPU / 1.9 GiB RAM. No PostgreSQL, no docker. Every claim below is an
executed in-memory test or a static gate; nothing proves a database apply or
live feed behaviour.

## What was built

1. `crates/module-copy/src/discovery/` — pure, integer-only leader discovery:
   * `scoring.rs`: closed round trips → scorecards. Realized PnL only (an open
     position is never scored); ONE quote asset per card (never mixed); wash
     filter (hold < `wash_min_hold_secs` or closing counterparty == leader);
     `min_samples` gate; `exclude_wash = false` ⇒ nothing is eligible (the
     filter "did not run"); recipe `leader-score-v1` =
     `(6·win_rate_bps + min(profit_factor_bps, 40000)) / 10`, i128
     intermediates, bounded 0..=10000; ineligible ⇒ `score_bps = None`, never
     `Some(0)`.
   * `stats.rs`: per-leader/window aggregation + deterministic ranking
     (eligible only; score ↓, sample ↓, leader ↑; one window + one method
     version; `max_candidates` applied after ordering).
   * `labels.rs`: derived views over a card's own numbers; an ineligible card
     gets exactly one label (`insufficient_sample`). Closed vocabulary.
   * `import.rs`: watch-list text → validated entries (`wallet[,label]`,
     `#` comments); per-line errors with line numbers (never silent skips),
     duplicates counted (first wins), explicit capacity errors.
2. `crates/core/src/trading_repository/wallet_tracker.rs` (0084): tenant
   watch-list repo. Upsert preserves provenance/cursor/enabled across label
   edits; cursor is forward-only (older slot ⇒ `Stale`); disabling keeps the
   row + cursor; half-written cursor columns are a storage error, not "no
   cursor". `DeploymentWalletTracker` binds the legacy deployment org for the
   single-process feed.
3. `crates/core/src/db/leader_stats.rs` (0085): PUBLIC derived stats repo.
   Every 0085 CHECK mirrored pre-SQL; stale recompute (`computed_at` older)
   cannot roll a newer card back; ranked reads are eligible-only and
   deterministic; a stored row violating its own contract is refused.
4. `crates/module-copy/src/wallet_tracker.rs`: runtime merge (configured
   wallets first, then enabled tracked rows, deduplicated) + resume plan
   (stored cursor ⇒ resume AFTER it; no cursor ⇒ bounded
   `initial_lookback_secs`, never unlimited). Wired into `feeds.rs::spawn`;
   the poll loop mirrors each processed batch into the tracker cursor.
5. Durable feed replay — migration `0087_feed_retry_queue.sql` +
   `crates/core/src/db/feed_retry.rs`: the Geyser post-outage backfill was
   one-shot (a failed signature was logged and lost). Now a failure is parked
   durably with slot/block_time; the next backfill drains due items first
   (claim = atomic attempts++ and backoff push, `FOR UPDATE SKIP LOCKED`,
   30s·2^n capped 15min, max 8 attempts); completion deletes only after the
   pipeline accepted the event. Items at max attempts stay inspectable.
   Wired in `backfill_after_gap` (enqueue on `Emit::Retry`, drain at start).
6. Startup wiring in `main.rs`: `attach_wallet_tracker` + `attach_feed_retry`
   when a database exists; absent stores degrade explicitly (configured
   wallets only / logged failures), never invented data.

## Executed gates (this sandbox)

| gate | result |
|---|---|
| `cargo test -p bot-core --lib` | **840 passed / 0 failed** (33.96s; +13 wallet/stats, +4 feed_retry) |
| `cargo test -p module-copy --lib` | **127 passed / 0 failed** (+33 discovery, +6 wallet_tracker) |
| `cargo test -p module-sniper --lib` | **209 passed / 0 failed** |
| `cargo test -p sniper-suite --lib` | **1022 passed / 0 failed** (63.59s) |
| `cargo test -p bot-core --test copy_discovery_pg` | compiles; **NOT_RUN ×3** (POSTGRES_URL unset) |
| `cargo clippy -p bot-core -p module-copy -p module-sniper -p sniper-suite --lib --tests -- -D warnings` | exit 0 |
| `rustfmt` on the 16 touched Rust files | clean |
| `scripts/generate-stats.sh` + `scripts/sync-doc-stats.py` | 16 keys, 57 markers updated |
| `tests/release/stats_current.sh` | PASS — 93 markers current |
| `scripts/verify-migration-graph.sh` | **87 contiguous migrations** |
| `scripts/check-protocol-drift.sh` | STATIC_OK |
| `tests/release/test_open_remaining_parser.py` | 5 passed |

## What this does NOT prove (NOT_RUN / open)

* PostgreSQL apply of 0084/0085/0087 and RLS behaviour (no PG here; the
  env-gated suite prints NOT_RUN). The harness role is a superuser, so even
  when it runs, FORCE RLS itself is exercised by the app-role suites.
* Live feed behaviour: no Geyser/RPC connection was made; the retry queue's
  claim/backoff semantics are unit + env-gated, not live-proven.
* Discovery has no round-trip SOURCE yet: `RoundTrip` inputs must come from
  chain-observed closed trades (a later batch wires the observer); nothing
  here fetches or invents them, and no scheduler/HTTP surface exists yet.
* Queue handoff (mpsc send) is still not a durable acknowledgement; repeated
  polling stalls are a separate open issue. No lossless replay guarantee is
  claimed (GAP row 79 stays PARTIAL).

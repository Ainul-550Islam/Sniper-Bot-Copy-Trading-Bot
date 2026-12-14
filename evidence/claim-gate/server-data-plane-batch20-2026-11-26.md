# Claim gate — Server data-plane surfaces (Part A batch 20)

Date: 2026-11-26
Scope: Part A entries **A104, A105, A113, A114, A130, A131** + the eleven
`DeploymentTradePort` menu-view overrides.
Base commit: `d9891d6` (no commit made; working tree only)

## 1. What is claimed

Six Part A entries are implemented in the working tree and verified by the
gates below. Two new data-plane handler modules (`token_detail.rs`,
`wallet_tracker.rs`), three new integration harnesses (`discovery_api.rs`,
`wallet_tracker_pg.rs`, `token_detail_pg.rs`), crypto routing in the fiat
checkout/invoice handlers, and eleven real view overrides on the deployment
trade port were added; the OpenAPI contract was regenerated.

Nothing here claims a live provider, a funded trade, or a database-layer proof
that did not run. Every PG-gated harness printed `NOT_RUN` and is reported as
such.

## 2. Commands actually run, and their actual output

### 2.1 sniper-suite library (unit) tests

```
CARGO_INCREMENTAL=0 cargo test -p sniper-suite --lib -j 2 -- --test-threads=2
```

`test result: ok. 1093 passed; 0 failed; 0 ignored` (was 1068 at batch 19; +25:
9 token_detail, 5 wallet_tracker, 3 checkout crypto-routing, 3 invoices
crypto-settlement, 5 telegram_trade_port view overrides).

### 2.2 New integration harnesses (no PostgreSQL attached)

```
CARGO_INCREMENTAL=0 cargo test -p sniper-suite --test discovery_api \
  --test wallet_tracker_pg --test token_detail_pg -j 2 -- --nocapture --test-threads=2
```

| Target | passed | failed | NOT_RUN |
|---|---|---|---|
| `tests/discovery_api.rs` | 8 | 0 | 3 (PG-gated feed tests) |
| `tests/wallet_tracker_pg.rs` | 5 | 0 | 5 (all PG-gated) |
| `tests/token_detail_pg.rs` | 4 | 0 | 4 (all PG-gated) |

The 5 hermetic `discovery_api.rs` tests really ran: anonymous refusal,
plane-first 503, closed-tenant/foreign-confirm refusal, a real loopback
WebSocket upgrade (101 + RFC 6455 accept token `s3pPLMBiTxaQ9kYGzzhZRbK+xOo=`
+ hello frame + a published `wallet_trade` frame), and the copy-event frame
contract. The PG-gated tests printed `NOT_RUN: <name> (POSTGRES_URL unset)`.

### 2.3 OpenAPI artifact + router conformance

```
CARGO_INCREMENTAL=0 bash scripts/export-openapi.sh           # regenerate
CARGO_INCREMENTAL=0 bash scripts/export-openapi.sh --check   # verify current
CARGO_INCREMENTAL=0 cargo test -p sniper-suite --test openapi_router_conformance -j 2
```

- contract version **2.4.0**, **213 paths** documented (batch 19: 208; +5 path
  items / +8 operations: copy/wallets list+create, :wallet get/patch/delete,
  activity, tokens/:mint, tokens/:mint/candles).
- New schemas: TrackedWallet, TrackedWalletList, TrackedWalletWrite,
  TrackWalletRequest, UpdateTrackedWalletRequest, StopTrackingResult,
  TrackedWalletActivity, WalletReplayCursor, TokenDetail, TokenMarketBlock,
  TokenObservationBlock, TokenPositionBlock, MarketCandle, CandlePage,
  CryptoRoutingRefusal, CryptoSettlementSummary (+ `crypto_settlement` on
  InvoiceView). 244 unique operationIds.
- `openapi_artifact` 7/7; `openapi_router_conformance` **3/3** (every documented
  path routed; every secured operation refuses anonymous; operator surface
  closed).

### 2.4 Protocol drift

```
bash scripts/check-protocol-drift.sh
```

`STATIC_OK` — static pins match the code (live on-chain verification needs
`PROTOCOL_DRIFT_LIVE=1` + `RPC_URL`, not run).

### 2.5 Clippy + fmt

```
CARGO_INCREMENTAL=0 cargo clippy -p sniper-suite --all-targets -j 2 -- -D warnings
cargo fmt -p sniper-suite -- --check
```

Both clean (exit 0). One `manual_range_contains` lint in `token_detail.rs` was
fixed to `(1..=MAX_SERIES_LIMIT).contains(&n)` before the clean run.

### 2.6 Unchanged-crate baselines (hold)

```
RUST_MIN_STACK=16777216 CARGO_INCREMENTAL=0 cargo test -p <crate> -j 2 -- --test-threads=2
```

| Crate | passed | failed |
|---|---|---|
| module-telegram (full) | 418 | 0 |
| bot-core (lib) | 882 | 0 |
| module-copy (lib) | 141 | 0 |
| module-sniper (lib) | 255 | 0 |
| solana-kit (lib) | 554 | 0 |

## 3. What is NOT proven (honest)

- **Database layer.** `wallet_tracker_pg.rs` (5), `token_detail_pg.rs` (4) and
  the 3 PG-gated `discovery_api.rs` feed tests printed `NOT_RUN`. RLS isolation
  with a non-bypass role, the persisted candle/scorecard reads, and the
  forward-only cursor under real SQL are not proven here. `REQUIRE_POSTGRES=1`
  / `REQUIRE_RLS=1` make the absent prerequisites hard failures.
- **Holders / risk.** No persisted observation source is attached; the detail
  card reports `unavailable` (`no_observation_source_attached`), never "clear".
- **Trade-port control boundaries.** switch/create wallet, cancel order,
  apply copy/snipe and referral summary refuse with specific typed reasons;
  those actions belong to the custody / control / billing planes.
- **Pre-existing integration environment.** `bot-core/tests/broadcast_reservation_sweep_pg.rs`
  hard-requires `POSTGRES_URL` (panics, does not print `NOT_RUN`, when absent);
  `module-copy/tests/event_pipeline.rs` needs `RUST_MIN_STACK>=16777216` to avoid
  a default-stack overflow. Both predate batch 20 and are unchanged by it; the
  gate run sets `RUST_MIN_STACK=16777216`. The lib suites pass without either.

## 4. Ledger

`part_a_rows.json` updated for A104/A105/A113/A114/A130/A131 → DONE; ledger
re-rendered: **DONE 153 · MISSING 4 · PARTIAL 10 · REFUSED 3 · RUN 1 = 171**,
work remaining (PARTIAL+MISSING) = **14**. No migration added; next is **0089**.

# sniper-suite

A modular crypto trading system written in **Rust**. It bundles five cooperating
modules behind one control plane (Axum REST + WebSocket + an embedded HTML
dashboard), with a Telegram bot for remote on/off control.

| # | Module | Crate | What it does |
|---|--------|-------|--------------|
| 1 | **Sniper** | `module-sniper` | Detects new pump.fun launches and buys within ~1s, with PumpSwap/Raydium/Jupiter exit routing. |
| 2 | **Copy trading** | `module-copy` | Mirrors buys (and optionally exits) of tracked "smart money" wallets. |
| 3 | **Polymarket** | `module-polymarket` | Automated prediction-market betting via Gamma + CLOB REST + WebSocket, with EIP-712 v2 order signing. |
| 4 | **Staking contract** | `programs/staking-suite` | On-chain Solana program: reward token, staking vault, deposit fees, per-second APY accrual, parameter timelock, one-time latched genesis mint. |
| 5 | **Telegram control** | `module-telegram` | Long-polling bot to turn modules on/off, kill-switch, and receive alerts. |

Shared plumbing lives in `bot-core` (config, state, event bus, risk engine,
models) and `solana-kit` (RPC, tx executor, wallet, pump/raydium instruction
builders, swap decoding). The `sniper-suite` crate is the runnable binary that
supervises every module.

> **Safety first.** The suite defaults to **paper** trading. Nothing is sent
> on-chain or to Polymarket until you flip *both* gates (see
> [Going live](#going-live)). Run at your own risk; this is not financial advice.

---

## Documentation

| Doc | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | crate map, data-flow guarantees, startup/shutdown ordering |
| [docs/API.md](docs/API.md) | REST + WebSocket reference, RBAC matrix, degradation contract |
| [docs/SECURITY.md](docs/SECURITY.md) | threat model, key management, honest limitations list |
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | compose + bare-metal setup, production checklist |
| [docs/OPERATIONS.md](docs/OPERATIONS.md) | runbook: alerts, incidents, journal, audit, backups |
| [docs/MODULES.md](docs/MODULES.md) | per-module trading guide (feeds, sizing, exits, strategies) |
| [docs/STAKING.md](docs/STAKING.md) | program economics, governance, deploy + genesis sequence |
| [docs/TESTING.md](docs/TESTING.md) | test layers, what runs where, known gaps |
| [docs/RECONCILIATION.md](docs/RECONCILIATION.md) | source-of-truth model, ambiguity matrix, crash & startup recovery, PnL replay |
| [docs/EXECUTION-RELIABILITY.md](docs/EXECUTION-RELIABILITY.md) | RPC provider pool & retry policy, WS resilience, tx lifecycle state machine, priority-fee policy, crash recovery, failure-injection test map |
| [docs/SNIPER-ENGINE.md](docs/SNIPER-ENGINE.md) | sniper pipeline: unified `LaunchEvent`, DETECTED→CONFIRMED lifecycle, protocol detection (pump.fun / PumpSwap / Raydium AMM v4), safety gates, slippage engine, exposure controls, exit hardening, replay fixtures, failure-recovery map, latency metrics, operator runbook |
| [docs/COPY-TRADING-ENGINE.md](docs/COPY-TRADING-ENGINE.md) | copy-trading engine: `LeaderTradeEvent`, leader lifecycle, staged pipeline and rejection reasons, policy/sizing, copy risk controls, intents, ordering, persistence (migration 0013), metrics, config reference, limitations |
| [docs/COPY-TRADING-OPERATIONS.md](docs/COPY-TRADING-OPERATIONS.md) | copy-trading runbook: enabling, managing leaders, emergency controls, what to watch, tuning, reconciliation findings, failure modes, daily checks |
| [docs/COPY-TRADING-RECOVERY.md](docs/COPY-TRADING-RECOVERY.md) | copy-trading recovery: durable state, crash points and actions, restart procedure, verification, continuous reconciliation, manual procedures |
| [docs/POLYMARKET-ENGINE.md](docs/POLYMARKET-ENGINE.md) | Polymarket engine: strategy gates and skip vocabulary, frozen `OrderSignal` intents, staged pipeline and rejection reasons, the single risk decision, live order lifecycle (poll + user channel + cancel/TTL/reprice), local-vs-venue reconciliation, persistence (migration 0014), metrics, config reference, limitations |
| [docs/POLYMARKET-OPERATIONS.md](docs/POLYMARKET-OPERATIONS.md) | Polymarket runbook: paper → live checklist, emergency controls, what to watch, tuning, reconciliation findings, failure modes, daily checks |
| [docs/POLYMARKET-RECOVERY.md](docs/POLYMARKET-RECOVERY.md) | Polymarket recovery: durable state, crash points, restart procedure (`recover_after_restart`), verification queries, continuous reconciliation, manual procedures |
| [docs/DISTRIBUTED.md](docs/DISTRIBUTED.md) | multi-replica operation: single active logical execution owner, claims/leases/fencing, flag & book sync |
| [docs/RELEASE.md](docs/RELEASE.md) | versioning, reproducible-build analysis, release manifest, cut-a-release checklist |
| [docs/HANDOVER.md](docs/HANDOVER.md) | engineering handover: verify from zero, verification-status taxonomy, maintenance invariants |
| [docs/BACKUP-RESTORE.md](docs/BACKUP-RESTORE.md) | durable vs ephemeral data, backup/restore procedures, Redis-loss behavior |
| [docs/archive/AUDIT.md](docs/archive/AUDIT.md) | seller's internal engineering log (not an external audit; archived at repo root 2026-10-08 per GAP-MAP v2) |

### Buyer / engineering handover

Start at **[docs/BUYER-HANDOVER.md](docs/BUYER-HANDOVER.md)** — the
consolidated single entry point (2026-10-07 it replaced the former
`BUYER-*`, `FINAL-*`, and `CURRENT-*` families; those originals are kept for
internal history under `docs/archive/` and are not part of the buyer
package). Then:

- [docs/DEMO-RUNBOOK.md](docs/DEMO-RUNBOOK.md) — hands-on verification demos
  (paper/simulate only; no live trading).
- [docs/HANDOVER.md](docs/HANDOVER.md) — verify-from-zero sequence (§2) and
  the verification-status taxonomy (§3).
- [docs/ACCEPTANCE-CHECKLIST.md](docs/ACCEPTANCE-CHECKLIST.md) — sign-off list.
- [docs/KNOWN-LIMITATIONS.md](docs/KNOWN-LIMITATIONS.md) — remaining risks
  and honest limitations.
- [docs/DELIVERY-MANIFEST.md](docs/DELIVERY-MANIFEST.md) — index of the whole
  buyer/delivery package and its current machine-measured release facts.

These documents were added after the 0.1.0 engineering freeze; no source
code changed. Machine-readable facts:
[release-manifest.json](release-manifest.json). Bundle integrity check:
`./scripts/verify-delivery.sh`.

---

## Requirements

- **Rust** — declared MSRV is **1.82** (`rust-version` in `Cargo.toml`); the
  pinned toolchain is **1.98.1** (`rust-toolchain.toml` — rustup
  selects it automatically; the full test suite and CI gate on that exact
  version). Install via [rustup](https://rustup.rs).
- For building Module 4 only: the **Solana CLI / cargo-build-sbf** toolchain.
- Optional native deps for Solana builds: `pkg-config`, `libudev-dev`,
  `protobuf-compiler`, `cmake`, a C toolchain.
- **Linker:** the default host linker (GCC) works with no extra tools. `clang`
  and `ld.lld` are optional: for faster linking, copy
  `.cargo/config.fast-linker.toml.example` to `.cargo/config.toml` only if both
  are installed.

The workspace uses a committed `Cargo.lock`; a normal `cargo build` will fetch
the pinned crates.

---

## Quick start (paper mode)

```bash
make init        # config.toml + .env from the shipped examples (never overwrites)
make up          # bot + PostgreSQL + Redis, built and started (docker compose)
make migrate     # apply the SQL migrations, then exit
make run         # the bot itself, in paper mode, against ./config.toml
```

`make help` lists every target and needs no toolchain, no docker daemon and no
network. `make` is only a keyboard over the commands below — nothing in it is a
prerequisite for using this repository. Before you ship: `make test` (the
workspace suite) and `make gates` (the repository integrity gates).

The same steps by hand:

```bash
# 1. Configure
cp config.toml.example config.toml
$EDITOR config.toml            # enable the modules you want, set sizes

# 2. Build
cargo build --release

# 3. Run (CONFIG_PATH defaults to ./config.toml)
cargo run --release -p sniper-suite
# or:  CONFIG_PATH=./config.toml ./target/release/sniper-suite

# 4. Open the dashboard
xdg-open http://localhost:8080/     # live status, positions, trades, events
```

**Full stack with Docker** (bot + PostgreSQL + Redis — the durability stack
for orders/trades/positions/audit and dedup L2):

```bash
cp .env.template .env && $EDITOR .env    # set POSTGRES_PASSWORD etc.
docker compose up --build -d
curl -s localhost:8080/ready | jq
```

Enable modules in `config.toml` (`[sniper] enabled = true`, etc.) or at runtime
through the API / Telegram. In paper mode fills are simulated against live
market data with seeded balances (10 SOL / 1000 USDC).

---

## Configuration

All settings live in a single TOML file (`config.toml`). Every key is optional —
unknown keys are **rejected** (`deny_unknown_fields`), so keep names exactly as
in [`config.toml.example`](config.toml.example). See that file for the full,
annotated reference of every section:

`[network]` `[execution]` `[risk]` `[sniper]` `[copy]` `[polymarket]`
`[contract]` `[telegram]` `[api]` `[storage]` `[secrets]`

### Precedence

1. Built-in defaults
2. `config.toml` (path from `CONFIG_PATH`, else `./config.toml`)
3. `.env` (loaded via `dotenvy`)
4. Environment-variable overrides (highest priority)

### Environment overrides

| Variable | Effect |
|----------|--------|
| `CONFIG_PATH` | Path to the TOML config (default `./config.toml`). |
| `EXECUTION_MODE` | `paper` \| `simulate` \| `live`. |
| `ALLOW_LIVE_TRADING` | `true` to permit live broadcasts (second gate). |
| `RPC_URL` / `WS_URL` | Override Solana RPC / WebSocket endpoints. |
| `SOLANA_KEYPAIR` | Path, base58 secret, or JSON byte array for the Solana wallet. |
| `COPY_WALLETS` | Comma-separated pubkeys appended to `[copy].wallets`. |
| `POLYMARKET_PRIVATE_KEY` (or `POLYGON_PRIVATE_KEY`) | Polygon key for CLOB order signing. |
| `TELEGRAM_BOT_TOKEN` | Token for Module 5 (the *name* of this var is `[telegram].bot_token_env`). |
| `TELEGRAM_PANEL_ENABLED` | Enable the read-only token panel (`[telegram].panel_enabled`). |
| `TELEGRAM_PANEL_MAX_AGE_SECS` | Max age of a persisted candle the panel may show; `0` = mint only, no cached figures. |
| `API_KEY` | Shared secret for mutating REST routes (`[api].api_key_env`). |
| `RUST_LOG` | Overrides `[observability].log_level` (full `EnvFilter` syntax, e.g. `info,solana_client=warn`). |
| `LOG_LEVEL` / `LOG_FORMAT` | Base level / `text` \| `json` (see `[observability]`). |
| `METRICS_ENABLED` | `true`/`false` — serves or hides `GET /metrics`. |
| `SAMPLE_INTERVAL_MS` | State-sampler period (≥ 100). |
| `GEYSER_WS_URL` | Yellowstone/Geyser websocket for the `transactionSubscribe` push feeds. |
| `ACCOUNT_CACHE_TTL_MS` | Warm-cache age for semi-static accounts (`0` disables; default 30 000). |
| `ACCOUNT_CACHE_MAX_ENTRIES` | Warm-cache capacity (FIFO eviction; default 5 000). |
| `SIMULATE_FIRST` / `ABORT_ON_SIMULATION_FAILURE` | Execution simulate policy (default `true`/`true`). |
| `BROADCAST_FANOUT` | Race sends across primary + fallback RPCs, first accept wins (default `false`). |
| `SNIPER_ENABLED` / `SNIPER_BUY_SOL` / `SNIPER_SLIPPAGE_PCT` | Module 1 master switch, SOL per snipe, base slippage (percent). |
| `SNIPER_CREATOR_DENYLIST` / `SNIPER_KEYWORD_DENYLIST` | Comma-separated creator pubkeys / name-symbol keywords that are never sniped. |
| `SNIPER_MAX_HOLD_SECS` / `SNIPER_TAKE_PROFIT_PCT` / `SNIPER_STOP_LOSS_PCT` | Exit rules (fractions, e.g. `1.0` = +100%). |
| `SNIPER_MAX_LAUNCH_AGE_SECS` / `SNIPER_MAX_ENTRY_LATENCY_MS` | Stale-event thresholds on arrival / at hand-off (`STALE_EVENT`). |
| `SNIPER_TRADE_PUMPSWAP` / `SNIPER_TRADE_RAYDIUM` | Enable PumpSwap / Raydium AMM v4 launch detection + direct routing. |
| `SNIPER_SLIPPAGE_MODE` / `SNIPER_MAX_PRICE_IMPACT_BPS` | `fixed` \| `liquidity_aware` \| `price_impact`; price-impact rejection ceiling (`0` = off). |
| `SNIPER_MAX_ENTRY_FEE_LAMPORTS` | Fee budget per entry transaction (`FEE_LIMIT`; `0` = off): base fee + priority fee at the policy ceiling × compute units + Jito tip. |
| `SNIPER_MIN_LIQUIDITY_SOL` / `SNIPER_REQUIRE_MINT_AUTHORITY_REVOKED` / `SNIPER_REQUIRE_FREEZE_AUTHORITY_REVOKED` / `SNIPER_STRICT_GATES` | Safety-gate thresholds (see `docs/SNIPER-ENGINE.md` §4). |
| `SNIPER_STALE_POSITION_EXIT_SECS` | Force-exit a position whose mark could not refresh for this long (`0` = off). |
| `SNIPER_EMERGENCY_DISABLE` | `true` refuses every new sniper entry; exits keep running. |
| `SNIPER_MAX_POSITION_SOL` / `SNIPER_MAX_TOTAL_EXPOSURE_SOL` / `SNIPER_MAX_CONCURRENT_POSITIONS` / `SNIPER_MAX_PENDING_EXECUTIONS` | Sniper exposure caps evaluated by the shared risk engine (`0` = inherit generic limit / off). |
| `SNIPER_TOKEN_COOLDOWN_SECS` / `SNIPER_FAILED_ENTRY_COOLDOWN_SECS` / `SNIPER_DAILY_LOSS_LIMIT_SOL` | Per-mint attempt cooldown, failed-entry cooldown, sniper-only daily loss cap. |
| `COPY_ENABLED` / `COPY_WALLETS` / `COPY_FRACTION` / `COPY_MAX_SOL` / `COPY_FEED` | Module 2 master switch, tracked wallets, default sizing, feed (`pumpportal` \| `logs_poll` \| `transaction_subscribe`). |
| `COPY_MAX_EVENT_AGE_SECS` / `COPY_STRICT_ORDERING` / `COPY_MAX_SOL_PER_TRADE` / `COPY_MAX_BALANCE_FRACTION` / `COPY_MIN_MIRROR_SOL` | Copy pipeline: global staleness ceiling (chain time), refuse out-of-order events, global size caps and dust floor (see `docs/COPY-TRADING-ENGINE.md`). |
| `COPY_RECONCILE_INTERVAL_SECS` / `COPY_RECONCILE_AUTO_EXIT` / `COPY_RECOVERY_LOOKBACK_HOURS` | Leader↔follower reconciliation cadence, sell when the leader fully exited, journal window re-seeded into dedup after a restart. |
| `COPY_EMERGENCY_DISABLE` | `true` refuses every new mirrored entry; exits (incl. mirrored exits) keep running. |
| `COPY_MAX_POSITION_SOL` / `COPY_MAX_TOTAL_EXPOSURE_SOL` / `COPY_MAX_CONCURRENT_POSITIONS` / `COPY_MAX_PENDING_EXECUTIONS` / `COPY_MAX_LEADER_EXPOSURE_SOL` | Copy exposure caps evaluated by the shared risk engine (`0` = inherit generic limit / off). |
| `COPY_FAILED_ENTRY_COOLDOWN_SECS` / `COPY_DAILY_LOSS_LIMIT_SOL` | Failed-entry cooldown per mint, copy-only daily loss cap. |
| `POLYMARKET_ENABLED` / `POLYMARKET_STRATEGY` / `POLYMARKET_STAKE_USD` / `POLYMARKET_SIGNATURE_TYPE` / `POLYMARKET_FUNDER` / `POLYMARKET_DOMAIN_VERSION` | Module 3 master switch, strategy (`value` \| `search`), USDC per decision, signing type (0–3), funder wallet, CLOB EIP-712 domain version. |
| `POLY_API_KEY` / `POLY_API_SECRET` / `POLY_API_PASSPHRASE` | Pre-derived CLOB L2 credentials (otherwise derived from the private key at start-up). |
| `POLYMARKET_MAX_SPREAD` / `POLYMARKET_MIN_LIQUIDITY_USD` / `POLYMARKET_QUOTE_MAX_AGE_SECS` / `POLYMARKET_MIN_TIME_TO_RESOLUTION_SECS` / `POLYMARKET_MIN_ORDER_SIZE` | Strategy gates and the venue minimum size (see `docs/POLYMARKET-ENGINE.md` §4). |
| `POLYMARKET_ORDER_POLL_INTERVAL_SECS` / `POLYMARKET_ORDER_TTL_SECS` / `POLYMARKET_REPRICE_THRESHOLD` / `POLYMARKET_USE_USER_WEBSOCKET` / `POLYMARKET_CANCEL_ON_SHUTDOWN` | Live order lifecycle: status polling, TTL cancel, cancel-and-requote distance, authenticated user channel, cancel resting orders on stop. |
| `POLYMARKET_RECONCILE_INTERVAL_SECS` / `POLYMARKET_RECONCILE_CANCEL_ORPHANS` | Local-vs-venue reconciliation cadence; cancel (instead of report) venue orders unknown locally. |
| `POLY_MAX_POSITION_USD` / `POLY_MAX_TOTAL_EXPOSURE_USD` / `POLY_MAX_MARKET_EXPOSURE_USD` / `POLY_MAX_CONCURRENT_POSITIONS` / `POLY_MAX_OPEN_ORDERS` | Polymarket exposure caps evaluated by the shared risk engine (`0` = inherit generic limit / off); resting buy orders count as exposure. |
| `POLY_DAILY_LOSS_LIMIT_USD` / `POLY_EMERGENCY_DISABLE` | Polymarket-only daily loss cap (USDC); `true` refuses every new Polymarket entry (cancels/reconciliation keep running). |

Secret-bearing config fields store the **name** of an env var (e.g.
`bot_token_env = "TELEGRAM_BOT_TOKEN"`), so keys never have to sit in the file.
You may also inline them under `[secrets]`, which the server re-exports into the
environment for the modules.

### Going live

Live execution requires **both** of these to be true:

```toml
[execution]
mode = "live"
allow_live_trading = true
```

…and, for the relevant modules, real key material (`SOLANA_KEYPAIR` for Solana,
`POLYMARKET_PRIVATE_KEY` for Polymarket). With `allow_live_trading = false`,
`live` requests are downgraded and never broadcast. `simulate` mode still builds
and RPC-simulates real transactions without sending them.

---

## Control-plane API

Served by `[api]` (default `0.0.0.0:8080`). Mutating routes require the
`x-api-key` header when `API_KEY` is set.

| Method | Path | Description |
|--------|------|-------------|
| GET | `/` | Embedded HTML dashboard. |
| GET | `/health` | **Liveness** probe: `{status, version, uptime_s}`. Always 200 while the process serves HTTP; checks no external dependency. |
| GET | `/ready` | **Readiness** probe: 200 when every component is ready, 503 otherwise; body is the full component report. |
| GET | `/metrics` | Prometheus text exposition (0.0.4). 404 when `metrics_enabled = false`. |
| GET | `/api/health` | Legacy compatibility alias (`{"ok":true}`). |
| GET | `/api/status` | Global summary: mode, kill switch, balances, PnL, per-module state. |
| GET | `/api/modules` | Enabled/running/detail for each module. |
| GET | `/api/positions` | Open positions. |
| GET | `/api/trades?limit=N` | Recent fills. |
| GET | `/api/config` | Redacted effective config snapshot. |
| GET | `/api/events` | **WebSocket** live event feed. |
| POST | `/api/kill` | Engage the kill switch (halt everything). |
| POST | `/api/resume` | Clear the kill switch. |
| POST | `/api/mode` | Body `{"mode":"paper\|simulate\|live"}`. |
| POST | `/api/modules/:name/enable` | Enable `sniper` \| `copy` \| `polymarket` \| `contract` \| `telegram`. |
| POST | `/api/modules/:name/disable` | Disable a module. |

The table lists the core routes; the complete reference (orders, audit +
hash-chain verify, API-key management, wallets, journal, recovery, db status)
is in [docs/API.md](docs/API.md).

The WebSocket (`/api/events`) streams every `AppEvent` as JSON tagged by
`kind`: `lifecycle`, `module_status`, `launch`, `signal`, `risk_rejected`,
`order_sent`, `fill`, `position_update`, `position_closed`, `wallet_trade`,
`polymarket`, `error`, `info`, `command`.

Every HTTP response carries an `x-request-id` header. An inbound
`x-request-id` is honoured when it is ≤ 128 chars of `[A-Za-z0-9-_]` and
replaced with a generated ID otherwise; the same ID appears in the request's
structured log line, so client, log and response always correlate.

---

## Observability

Configured by `[observability]` (see `config.toml.example`). Three pieces:

### Logs

* `log_format = "text"` — human-readable, for development.
* `log_format = "json"` — one JSON object per event (target/module, level,
  timestamp, span fields incl. `request_id`), for production log pipelines.
* Level: `RUST_LOG` env wins; otherwise `log_level` from config; invalid
  filters fall back to `info` (with a stderr notice).
* Exactly one `info` line per HTTP request (`method`, `route` pattern,
  `status`, `duration_ms`, `request_id`) — handlers stay quiet.

### Health & readiness

`GET /health` is **liveness**: process-only, always 200 while HTTP is served,
never reflects dependency state (a downstream outage must not get the process
restarted). `GET /ready` is **readiness**: 200 only when every component is
ready, else 503 with a JSON report:

```json
{
  "status": "degraded",
  "ready": false,
  "healthy": false,
  "uptime_secs": 123,
  "components": [
    { "name": "rpc",    "healthy": true,  "ready": true,  "detail": "consecutive_failures=0" },
    { "name": "sniper", "healthy": false, "ready": false, "detail": "running=false heartbeat_age_secs=none" }
  ]
}
```

Components: `rpc` (below the 3-consecutive-failure failover threshold) and the
three trading modules (`sniper`, `copy`, `polymarket`). A module is ready when
disabled (nothing to wait for) or when its loop is running **and** heartbeated
within the last 90 s. Telegram and the on-chain contract module do not gate
readiness. `detail` strings only ever contain booleans/counts/enum names —
never error payloads, URLs or key material.

### Metrics (Prometheus)

`GET /metrics`, text format 0.0.4, served by the same Axum server. All series
use stable `bot_*` names and **bounded label sets** (module names, execution
modes, matched route patterns, fixed outcome literals — never symbols,
wallets, signatures or paths). Recorded from the real execution paths:

| Metric | Type | Labels | Source |
|--------|------|--------|--------|
| `bot_build_info` | gauge=1 | `version` | sampler |
| `bot_uptime_seconds`, `bot_kill_switch`, `bot_open_positions`, `bot_event_subscribers`, `bot_execution_mode` (0=paper/1=simulate/2=live), `bot_health_ready`, `bot_rpc_consecutive_failures` | gauge | — | sampler |
| `bot_module_{enabled,running,connected,healthy,consecutive_errors}` | gauge | `module` | sampler |
| `bot_module_{events_seen,signals,orders_sent,orders_filled,orders_failed,risk_rejections}_total` | counter | `module` | sampler (mirrors authoritative `AppState` counters) |
| `bot_module_queue_depth` | gauge | `module` | decision-queue consumers (sniper launch feed, copy trade feed) |
| `bot_rpc_requests_total` | counter | `method`, `outcome` (`ok`/`fatal`/`exhausted`) | RPC retry chokepoint |
| `bot_rpc_attempt_duration_ms` | histogram | `method` | per attempt |
| `bot_ws_reconnects_total`, `bot_ws_connection_failures_total` | counter | — | WS supervisor |
| `bot_launches_total` | counter | `accepted` | event bus |
| `bot_execution_latency_ms` | histogram | `module`, `mode` | `OrderSent.latency_ms` |
| `bot_whale_trades_total`, `bot_polymarket_events_total` | counter | — | event bus |
| `bot_telegram_commands_total` | counter | `accepted` | event bus |
| `bot_app_errors_total` | counter | `module` (`none` if global), `fatal` | event bus |
| `bot_events_dropped_total` | counter | — | metrics pump lag |
| `bot_http_requests_total` | counter | `route`, `method`, `status` | middleware |
| `bot_http_request_duration_ms` | histogram | `route` | middleware |

Histogram buckets (ms): 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000,
10000, 30000. `route` is the matched pattern (e.g. `/api/modules/:name/enable`),
so 404 probing cannot inflate cardinality. `metrics_enabled = false` removes
the `/metrics` surface (404) and skips HTTP instrumentation; the registry
itself is a set of atomics and stays live.

Prometheus scrape example:

```yaml
scrape_configs:
  - job_name: sniper-suite
    static_configs: [{ targets: ["localhost:8080"] }]
```

---

## Telegram control (Module 5)

Set `TELEGRAM_BOT_TOKEN`, add your chat/user IDs to `[telegram]`, and enable the
module. Authorization is **deny-by-default**: with empty allow-lists no commands
are accepted, and insufficient rights get an explicit refusal (never a silent
no-op). Roles mirror the API RBAC: `owner_user_ids` (full control incl.
`/mode live`), `allowed_user_ids`/`allowed_chat_ids` (operators — or owners
when no owner list exists, for backward compatibility), `readonly_user_ids`
(read commands only). Commands (an `@botname` suffix is stripped):

```
/help                     list commands
/status                   modules, PnL, kill switch
/on  <module|all>         enable  (sniper, copy, polymarket, contract, telegram)
/off <module|all>         disable
/kill                     engage kill switch
/resume                   clear kill switch
/positions                open positions
/trades                   recent fills
/pnl                      realized/unrealized + today
/balance                  wallet balances
/mode [paper|simulate|live]  show or set execution mode
/config                   key configuration
```

Alerts (fills, risk rejections, disconnects, daily-loss limit, hourly summary)
are configurable under `[telegram]` with cooldown and per-minute caps.

---

## Deploying the staking program (Module 4)

`programs/staking-suite` is a **native Solana program** (pure Rust, excluded
from the app workspace). It mints a reward token, holds a staking vault + fee
treasury (both ATAs), charges a deposit fee, and accrues rewards per second
(`reward_apy_bps`). Mint authority is the config PDA, so only the program can
mint rewards.

Build with the Solana toolchain (from inside the program dir — it is a
standalone crate with its own lockfile):

```bash
cd programs/staking-suite
cargo build-sbf                 # produces target/deploy/staking_suite.so
```

Deploy, then record the program id:

```bash
solana program deploy target/deploy/staking_suite.so
# => Program Id: <YOUR_PROGRAM_ID>
```

1. The program declares a fixed id in `lib.rs`
   (`declare_id!("3vEEMMFmdA88n8ApgZ3b9L3BXEh75yCeMbHbmUjR9mfy")` — a
   PRE-DEPLOYMENT PLACEHOLDER). Do **not** deploy with the keypair `cargo
   build-sbf` auto-generates: it will NOT match the declared id, so the
   program would land under a different address and the app's derived PDAs
   would point at nothing (fail-closed behavior, proven in
   `docs/STAKING.md`). Use the identity tooling instead:
   `solana-keygen new -o program-keypair.json &&
   ./scripts/staking-identity.sh set-id program-keypair.json` (updates
   source + docs and re-verifies), rebuild, then
   `./scripts/staking-identity.sh deploy --keypair program-keypair.json
   --url <RPC>` — it refuses keypair≠declare_id mismatches and placeholder
   ids on public clusters.
2. Set `[contract] program_id = "<YOUR_PROGRAM_ID>"` in `config.toml`.
3. Call the `Initialize` instruction once (admin-signed) to create the mint,
   vault, treasury, and config with your `fee_bps`, `reward_rate_bps`,
   `min_stake`, `unstake_delay`, `decimals`, `timelock_secs`, `max_supply`.
   The fee and reward rate are checked against hard caps (below), the
   timelock against `[0, 30 days]`, and `max_supply` must be > 0 — it is
   the immutable total-supply cap (genesis + the entire reward budget) and
   can never be raised afterwards. A production deployment should use
   timelock ≥ 24h.
4. Perform the **one-time genesis distribution**: `GenesisMint{amount}`
   (admin-only) mints the initial supply to a recipient token account and
   latches `Config::genesis_done` — any second attempt fails with
   `GenesisAlreadyDone` (6026), so supply can never be silently inflated
   after launch. The amount is additionally bounded by `max_supply`
   (over-cap mints fail with `MaxSupplyExceeded`, 6028). Distribute from
   that wallet through your own sale/airdrop process; the program
   deliberately knows nothing about off-chain sales.
5. Create the token metadata once: `CreateTokenMetadata{name, symbol, uri}`
   (admin-only, one-shot) performs a CPI to mpl-token-metadata
   (`CreateMetadataAccountsV3`) creating the mint's metadata account —
   immutable, with the config PDA as update authority, so it can never be
   rewritten. Replay fails with `MetadataAlreadyExists` (6030).
6. Users then `Stake` / `Unstake` / `Claim`. The admin can queue parameter
   changes with `UpdateParams` (applied by anyone via `ApplyParams` after the
   timelock, cancellable via `CancelParams`), `Pause` / `Unpause` deposits
   (withdrawals can never be paused), and hand over control with the
   two-step `TransferAdmin{new_admin}` → `AcceptAdmin`.

Instructions (borsh-encoded): `Initialize{... max_supply}`, `Stake{amount}`,
`Unstake`, `Claim`, `UpdateParams{...}`, `ApplyParams`, `CancelParams`,
`Pause`, `Unpause`, `TransferAdmin{new_admin}`, `AcceptAdmin`,
`GenesisMint{amount}`, `CreateTokenMetadata{name,symbol,uri}`.
PDAs: config `["staking-config"]`, stake `["staking-stake", staker]`,
metadata (mpl derivation `["metadata", metadata_program, mint]`). Errors
map to `ProgramError::Custom(6000+)`. Client builders for every instruction
live in `staking_suite::instruction`. The full launch sequence and the
end-to-end test evidence are in [docs/STAKING.md](docs/STAKING.md).

### Security model

* **Account validation** — every trusted account is checked before use: the
  config must be the program's `["staking-config"]` PDA owned by the program
  and flagged initialized; a stake account must be the staker's
  `["staking-stake", staker]` PDA owned by the program and owned by the staker;
  the vault / mint / treasury must equal the addresses pinned in the config;
  the token / system / associated-token programs must be the canonical ids; and
  the staker's token account must be an SPL account of the config mint owned by
  the staker. Program PDAs sign via `invoke_signed` with their derivation seeds.
* **Parameter caps** — the deposit fee is capped at `MAX_FEE_BPS` (10%) and the
  annual reward rate at `MAX_REWARD_RATE_BPS` (10000 bps APR); both `Initialize` and
  `UpdateParams` reject anything above, so a compromised admin cannot set a
  confiscatory fee or an inflationary mint rate.
* **Immutable max supply** — `Initialize` records `max_supply` (> 0); it is
  deliberately NOT part of `UpdateParams`, so no admin action can ever raise
  it. Every mint is checked against the LIVE mint supply: `GenesisMint` fails
  with `MaxSupplyExceeded` (6028) unless `supply + amount <= max_supply`
  (checked arithmetic, overflow fails closed), and reward minting is clamped
  to the remaining headroom — a claim/unstake can therefore never fail
  because of the cap (withdrawals are never gated), but rewards simply stop
  being mintable once the cap is reached. Operators must size the cap to
  cover genesis + the full intended reward budget.
* **One-shot immutable metadata** — `CreateTokenMetadata` (admin) creates the
  mpl-token-metadata account with `is_mutable = false` and the config PDA as
  update authority; field byte-lengths are validated against the mpl limits
  (32/10/200) before the CPI, the metadata account must be the canonical mpl
  PDA, the metadata program must be the canonical id, and any replay fails
  with `MetadataAlreadyExists` (6030).
* **Pause that cannot trap funds** — `Pause` halts *new deposits* only;
  `Unstake` and `Claim` are never gated, so the admin can stop inflow during an
  incident but can never freeze user funds.
* **Two-step admin transfer** — `TransferAdmin` records a `pending_admin`;
  control only moves when that key signs `AcceptAdmin`. This prevents losing
  the contract to a typo'd or unowned key. The zero pubkey is rejected.
* **Parameter timelock** — `UpdateParams` no longer changes anything
  immediately: it *queues* the resolved new values on-chain for the full
  `timelock_secs` window. Once the delay elapses, **anyone** may call
  `ApplyParams` (so a queued change can't be griefed by an unresponsive
  admin), and the admin may `CancelParams` before then. Changing the delay
  itself is queued like any other parameter and waits out the *old* delay
  (the OpenZeppelin `TimelockController` rule), so the timelock cannot be
  dropped instantly. Combined with never-gated withdrawals, users always get
  an exit window before any parameter change takes effect.
* **Multisig admin (external)** — `admin` is any signer, including one that
  signs via CPI, so the intended production setup is to initialize with the
  admin set to a **Squads or Realms multisig PDA** (M-of-N). The program
  deliberately does *not* embed its own M-of-N logic: reusing established
  multisig infrastructure is the standard pattern and keeps this program's
  attack surface small (the multisig provider's own audit status is its
  responsibility — verify it independently before mainnet use).

> The program ships with host-side unit tests covering the validation layer
> (every rejection path), the parameter caps, pause, the two-step admin
> transfer, the full timelock flow (queue → wait → permissionless apply,
> cancel, delay-change semantics), state math, and instruction
> (de)serialization — **and** it is compiled to BPF (`cargo build-sbf`,
> agave 2.1.21 / platform-tools v1.43) and exercised end-to-end on a local
> `solana-test-validator` (`STAKING_E2E=1 cargo test --test validator_e2e`):
> initialize, guards, pause, timelock governance, and admin transfer all run
> on the BPF VM. Initial supply is distributed through the one-shot,
> admin-only `GenesisMint` instruction (latched by `genesis_done`), and the
> funded stake→reward→unstake money flow is proven end-to-end on the local
> validator. *(Verification context: the build-sbf + validator-e2e evidence
> was executed in earlier build sessions with agave 2.1.21 on the FREEZE
> program source; it is **not** re-executed in every environment — the
> audit-pass sandbox re-ran the 71 host tests, fmt, clippy and audit on the
> current source, while build-sbf/validator e2e run in the CI `program` job
> on every push and MUST be re-run on the audit-pass source (max supply +
> metadata changes) before any deployment.
> See docs/HANDOVER.md §3 for the full status taxonomy.)* The program has
> **not** had an external audit — **do not deploy to mainnet until an
> independent audit passes**.
* **Wallet & signer boundary (bot side)** — trading modules never touch key
  material: signing goes through the `TransactionSigner` abstraction and a
  named `SignerRegistry` (`primary_trading` plus optional configured
  identities). Multi-signer transactions are fully supported — every required
  signer must be declared (`extra_signers`) and resolvable, or the build
  fails with a structured error; nothing is silently skipped. `[signing]
  provider` selects the custody backend: `local` is implemented; `vault` /
  `kms` / hardware-security-module custody are configuration-level extension points that **fail
  startup** in this build (no silent fallback). See `docs/SECURITY.md`.

---

## Testing

```bash
# The whole workspace suite, single-threaded exactly as CI runs it
make test

# Gates that must hold before a release: required files, version identity,
# migration order, marker and secret scans, fmt, clippy and the workspace
# tests (gated suites skip cleanly without POSTGRES_URL/REDIS_URL)
make gates

# Application workspace (bot-core, solana-kit, all modules, server)
cargo test --workspace

# Real Postgres/Redis integration (skipped when the env vars are absent;
# CI runs them against service containers; --test-threads=1: shared stores):
POSTGRES_URL=postgres://user:pass@localhost:5432/db   cargo test -p bot-core --test db_integration -- --test-threads=1
REDIS_URL=redis://localhost:6379   cargo test -p bot-core --test redis_integration -- --test-threads=1
POSTGRES_URL=… REDIS_URL=…   cargo test -p bot-core --test distributed_integration -- --test-threads=1
POSTGRES_URL=…   cargo test -p module-copy --test two_replica_mirror -- --test-threads=1

# Module 4 (standalone crate, its own lockfile + target dir)
cd programs/staking-suite && cargo test
```

The default suite is fully offline and deterministic: instruction encoding,
EIP-712 digests, risk decisions, config parsing, state transitions,
observability (health/readiness, metrics registry, correlation IDs), plus
**integration tests against local mocks** of the external protocols —
PumpPortal WebSocket (sniper + copy feeds, reconnect/resubscribe), a
Yellowstone-style **Geyser `transactionSubscribe`** websocket (sniper launch
push + copy-trade push, incl. failed-tx skipping and poll fallback), a mock
JSON-RPC HTTP pair for the broadcast **fan-out** race, the Polymarket
CLOB/Gamma HTTP APIs (incl. L1/L2 auth headers and the signed order wire
format), and the storage journal (restart fidelity, corrupt-line recovery,
rotation) — **537 application workspace tests** (incl. 38 gated
Postgres/Redis/distributed/two-replica integration tests that skip cleanly
without `POSTGRES_URL`/`REDIS_URL` and run against real service containers in
CI; 521 at the freeze commit), **71 program host tests + 3 validator e2e
(gated `STAKING_E2E`) — all 3 e2e executed + passed in the buyer-hardening
pass (160.72 s, agave 2.1.21 BPF VM); `cargo build-sbf` produces a
187,504-byte .so, SHA-256 `57a890fa…`, with a byte-identical rebuild**.

### Network-gated end-to-end tests (off by default; CI never runs the devnet ones)

```bash
# Executor + RPC e2e against public devnet (read-only + paper; simulate/live
# skip gracefully when the public faucet rate-limits). E2E_URL overrides the
# cluster — point it at a local `solana-test-validator` to run everything,
# including the live broadcast → Confirmed loop, with no public side effects:
E2E_NETWORK=1 cargo test -p solana-kit --test devnet_e2e
E2E_NETWORK=1 E2E_LIVE=1 E2E_URL=http://127.0.0.1:8899 \
    cargo test -p solana-kit --test devnet_e2e

# Latency benchmarks (BUILD PLAN §5): p50/p95 for getSlot /
# getLatestBlockhash / simulateTransaction, plus the landing rate through the
# real executor (sequential vs fan-out). E2E_LIVE broadcasts valueless
# self-transfers from an ephemeral key — point E2E_URL at a local validator
# to keep it side-effect-free:
E2E_NETWORK=1 cargo test -p solana-kit --test latency_bench          # read-only benchmarks
E2E_NETWORK=1 E2E_LIVE=1 E2E_URL=http://127.0.0.1:8899 \
    cargo test -p solana-kit --test latency_bench                    # + landing rate

# Module 4 on-chain lifecycle: needs `cargo build-sbf` first and
# solana-test-validator (agave 2.1.x) on PATH — spawns its own validator:
cd programs/staking-suite
cargo build-sbf
STAKING_E2E=1 cargo test --test validator_e2e -- --test-threads=1
```

---

## Project layout

```
sniper-suite/
├─ Cargo.toml / Cargo.lock      workspace root (<!-- stat:crates -->8<!-- /stat --> members; programs/ excluded)
├─ config.toml.example          annotated reference config
├─ docker-compose.yml           bot + Postgres 16 + Redis 7 stack
├─ .env.template                compose env template (copy to .env)
├─ Dockerfile / .dockerignore   multi-stage image for the server binary
├─ deny.toml                    cargo-deny policy (advisories/bans/sources)
├─ rust-toolchain.toml          pinned toolchain (1.98.1) — local + CI + image
├─ VERSION / CHANGELOG.md       release identity + history (licence: see LICENSE — all rights reserved)
├─ SECURITY.md                  vulnerability-reporting policy
├─ scripts/                     release-check.sh (scripted release validation)
│                               + verify-delivery.sh (bundle integrity check)
├─ docs/                        <!-- stat:docs_canonical -->181<!-- /stat --> current documents covering engineering,
│                               SaaS, buyer handover, evidence, release and
│                               operations (index: docs/DELIVERY-MANIFEST.md;
│                               start: docs/BUYER-HANDOVER.md)
├─ .github/workflows/ci.yml     fmt/clippy/build/test + services + sbf + docker
├─ crates/
│  ├─ core/            bot-core: config, state, events, risk, OMS, dedup,
│  │                   auth (RBAC), audit (hash chain), recovery, storage
│  │                   (JSONL journal), db/ (sqlx repos + migrations),
│  │                   redis_kv, obs/ (metrics + health registries)
│  ├─ solana-kit/      RPC, executor, wallet, pump/ray builders, decode
│  ├─ module-sniper/   Module 1
│  ├─ module-copy/     Module 2
│  ├─ module-polymarket/ Module 3
│  ├─ module-telegram/ Module 5
│  └─ server/          sniper-suite binary (Axum API + WS + dashboard;
│                      main.rs orchestration, persist.rs pumps, recon.rs
│                      truth sources, obs.rs probes/metrics, ws.rs feed)
└─ programs/
   └─ staking-suite/   Module 4 (on-chain BPF program)
```

### Docker

```bash
# Full stack (recommended): bot + postgres + redis, healthchecked, volumes
make init && make up          # or by hand:
cp .env.template .env && $EDITOR .env
docker compose up --build -d
make migrate                  # MIGRATE_ONLY=1 cargo run -p sniper-suite -- --migrate-only

# Image alone
docker build -t sniper-suite .
docker run --rm -p 8080:8080 --env-file .env \
  -v "$PWD/config.toml:/app/config.toml:ro" \
  -v "$PWD/data:/app/data" \
  sniper-suite
```

The image builds only the server binary; Module 4 is compiled separately with
`cargo build-sbf` (above). Compose publishes the API on 127.0.0.1 by default
and keeps Postgres/Redis internal to the compose network.

---

## Disclaimer

This software is provided "as is", without warranty of any kind. Trading
crypto-assets and prediction markets carries substantial risk of loss. You are
solely responsible for compliance with the laws and terms of service of every
venue you connect to, and for the security of your keys. Test in paper mode
first. Nothing here is financial advice.

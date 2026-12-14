# Part A batch 4 — realized platform revenue wiring (2026-11-26)

Environment: 2 vCPU / 1.9 GiB RAM + 6 GiB swap, rustc 1.98.1, no PostgreSQL,
no docker. Every claim below is an executed in-memory test or a static gate;
nothing here proves live fee collection or a database apply.

## What was built

1. `crates/core/src/billing/revenue.rs` — `RevenuePoster` / `RevenueSink` /
   `DbRevenueSink` / `ProvenFee`. The caller never supplies the fee: revenue is
   recomputed from the policy FROZEN at intent time (0077) and must agree with
   the independently proven amount within the declared unit granularity
   (lamports→micros: 1 micro = 1000 lamports). Evidence×mode is checked in both
   directions (live needs proof; paper can never carry chain proof). Every
   attempt returns an explicit outcome — `posted`, `identical_replay`,
   `skipped:<reason>`, `refused:<reason>` — metered
   (`bot_platform_revenue_{posts,skipped,refused}_total`,
   `bot_platform_revenue_policy_freezes_total`) and audited (`platform_revenue`).
   `confirmed_only = false` is refused by config validation (batch 1), so the
   writer never sees it.
2. `AppState::attach_revenue` / `revenue()` (startup-only OnceLock), wired in
   `crates/server/src/main.rs` before modules run. `enabled = false` still
   attaches a poster: attempts are explicit `skipped:disabled`, never silent.
3. Copy direct-curve seam (`crates/module-copy/src/platform_fee.rs`):
   `freeze_direct_fee_policy` runs BEFORE the broadcast (mirror.rs buy,
   exit.rs sell); after the leg is chain-verified,
   `book_verified_direct_fee(..., notional_lamports)` books the tenant expense
   and — only on `Applied::New` — recognizes platform revenue with
   `ProvenFee::Converted { slack_micros: 1 }`. A bps above the u16 policy bound
   is an audited refusal, never a silent truncation.
4. Shared freeze helper `bot_core::billing::revenue::freeze_sol_fee_policy`
   used by sniper (5 direct-fee routes + the executable Jupiter route in
   entry.rs) and the Telegram swap dispatch (telegram_trade_port.rs). These
   surfaces record the intent-time rate; RECOGNITION is deliberately not wired
   there because no verified Jupiter/builder fee-leg proof helper exists yet.
5. Operator read surface `crates/server/src/saas/platform_revenue.rs`:
   `GET /api/saas/platform-revenue` (per-surface realized totals; org, mode and
   asset required; platform-scope only) and
   `GET /api/saas/platform-revenue/export` (CSV bounded by
   `platform_revenue.csv_max_rows`, `0` refuses; limit clamping reported via
   `x-revenue-row-limit` / `x-revenue-limit-clamped`; fields quoted and
   spreadsheet-formula prefixes defanged; micros stay integers, i128 totals
   rendered as strings). Both paths documented in the OpenAPI contract
   (openapi_control_plane_surface.rs fragment) and the artifact regenerated.

## Executed gates (this sandbox)

| gate | result |
|---|---|
| `cargo test -p bot-core --lib` | **823 passed / 0 failed** (35.45s; includes 19 `billing::revenue` tests) |
| `cargo test -p module-copy --lib` | **88 passed / 0 failed** (includes 9 `platform_fee` tests: 8 new revenue-seam tests) |
| `cargo test -p module-sniper --lib` | **209 passed / 0 failed** |
| `cargo test -p sniper-suite --lib` | **1022 passed / 0 failed** (65.46s; includes 5 `saas::platform_revenue` tests) |
| `UPDATE_OPENAPI=1 cargo test -p sniper-suite --test openapi_artifact` | 7 passed; artifact regenerated |
| `scripts/check-openapi-coverage.sh` | OK — 200 registered scoped routes, 201 documented scoped paths |
| `cargo clippy -p bot-core -p module-copy -p module-sniper -p sniper-suite --lib --tests -- -D warnings` | exit 0 |
| `rustfmt` on the 12 touched Rust files | clean |
| `scripts/generate-stats.sh` + `scripts/sync-doc-stats.py` | 16 keys, 29 markers updated |
| `tests/release/stats_current.sh` | PASS — 93 markers current |
| `scripts/regen-open-remaining.py` | 139 rows (DONE 77 / OPEN 12 / PARTIAL 34 / other 16) |
| `scripts/verify-migration-graph.sh` | 86 contiguous migrations |

## What this does NOT prove (NOT_RUN)

* PostgreSQL apply of 0077/0081 and the RLS/force-RLS behaviour of
  `TenantIntentFeePolicyStore` / `TenantRevenueLedger` (no PG in this sandbox;
  the env-gated suites stay NOT_RUN).
* Live/funded fee collection: no broadcast, no real vault, no mainnet.
* Sniper / Telegram / Polymarket RECOGNITION: freeze-only wiring; the Jupiter
  fee-leg and builder-fee proof helpers do not exist yet, so no revenue is
  recognized on those surfaces (GAP rows 111–114/128 remain PARTIAL/OPEN).
* Multi-replica behaviour of the poster (single-process OnceLock attach).

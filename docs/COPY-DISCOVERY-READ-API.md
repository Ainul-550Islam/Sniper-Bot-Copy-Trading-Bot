# Copy leader discovery — read API (Part A batch 11)

A tenant-authenticated, **read-only** surface over the PUBLIC realized-PnL
leader scorecards stored in `leader_stats` (migration 0085). It proposes wallets
worth following; it never follows one on its own. Following still goes through
the tenant's own copy configuration and the full copy pipeline (risk →
ownership → executor).

## Why public, yet authenticated

A leader's track record is a fact about a public wallet, identical for every
organization (the same reasoning as `market_candles`). The table is deliberately
not tenant-keyed. The HTTP route is still authenticated and copy-gated
(`Permission::BotRead`, `TradingModuleFamily::Copy`) so a tenant reaches it only
through its own authorization chain; the response echoes the requesting
organization for audit clarity but the scorecards themselves are public facts.

## Endpoints

### `GET /api/tenant/copy/discovery`

Query parameters:

| Param | Default | Notes |
|---|---|---|
| `window` | `7d` | One of `7d`, `30d`, `90d`, `all`. Invalid → `400`. |
| `method_version` | `[copy.discovery].method_version` | Scoring recipe version; a formula change cannot silently restate history. |
| `limit` | `[copy.discovery].max_candidates` | Positive integer, clamped to `MAX_RANK_LIMIT` (1000). Invalid → `400`. |

Returns ranked **eligible** scorecards only, ordered score ↓, sample ↓, leader ↑
(the same deterministic order as the in-memory ranker). An ineligible wallet
(below `min_samples`, or wash-excluded) never appears. An empty list is the
honest "no scored leaders yet" state — never an invented ranking.

Response shape: `{ organization_id, window, method_version, count, items,
source: "leader_stats", note }`. Each item is a `LeaderStatsRow` (integer micros
of `quote_asset`; `realized_pnl_micros` may be negative).

### `GET /api/tenant/copy/discovery/{leader}`

Query: `window` (default `7d`), `method_version` (default config). Returns
`{ scorecard }` for the stored row, `404` when absent, `400` on an invalid
window, `503` when the store is unavailable.

## What this surface does NOT do

* It does **not** recompute scores, fetch chain data, or write rows. The refresh
  job / chain observer that WRITES `leader_stats` from closed round trips is a
  separate, still-open piece. Until it is attached and run, the table may be
  empty and the API honestly returns an empty list.
* It does not expose any tenant-private watch list (that lives in the
  tenant-scoped `wallet_tracker`, 0084, behind the existing copy leaders routes).
* It does not rank on unrealized PnL or projection — only realized, closed
  round trips, with wash/self-transfer exclusion applied at scoring time.

## Verification status (honest)

* OpenAPI: both paths documented (`tenant.listCopyDiscovery`,
  `tenant.getCopyDiscoveryScorecard`); artifact regenerated and `--check` green.
* PostgreSQL harness `crates/server/tests/leader_discovery_pg.rs` (eligible-only
  deterministic ranking, present-vs-absent single read) is **NOT_RUN** here (no
  PostgreSQL). It seeds rows directly through `LeaderStatsRepo`; it does not
  exercise a chain observer.
* No live discovery refresh, no live chain read, and no funded follow is
  exercised or claimed.

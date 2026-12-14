# Telegram UX durability & token panel (Part A batch 11)

This document describes the durable per-user settings store and the read-only
token-panel market source wired into the server binary. Both are **non-money**
surfaces: they never place, cancel, or confirm an order. Trading stays on the
consent-gated console (`/buy`, `/sell`, `/confirm`).

## 1. Durable per-user settings

* Module contract: `module_telegram::settings::SettingsStore`. `get` now returns
  `Result<UserSettings, SettingsError>`; a backend failure is `Err(Storage)`,
  **never** a silent fallback to defaults.
* Server adapter: `sniper_suite::telegram_settings_store::PgSettingsStore`,
  bound to the deployment organization, over the tenant-scoped
  `telegram_user_settings` table (migration 0082) via
  `bot_core::trading_repository::telegram_settings::TenantTelegramSettings`.
* A missing row is the compiled default (language `en`, alerts on, slippage
  100 bps, no default buy, full panel). Money-shaped fields stay integer
  (lamports / basis points).
* Writes are attributed to `telegram:<user_id>` under a `TenantWriteScope`
  (`WriteOrigin::Stream`). An unattributable identity (`user_id <= 0`) is
  refused. A buy size that does not fit `i64` is `InvalidNumber`, never
  truncated.
* Wiring: `main.rs` attaches the store when a database **and** the deployment
  organization are known; otherwise the bot keeps the in-memory store. The
  tenant RLS scope wraps the whole spawned bot future
  (`module_telegram::spawn_with_services`).

### Honesty on storage failure

The UX refuses the action and replies `settings.unavailable` ("Nothing was
changed; try again shortly"). It does **not** claim a save that did not land,
and a callback tap on a broken store is `Denied`, not silently applied. Local
tests prove both the command and callback paths (`storage_failure_refuses_
honestly_and_never_claims_saved`).

## 2. Read-only token panel market source

* Module contract: `module_telegram::panel::PanelDataSource`. The renderer is
  still a pure renderer; it never fetches, computes, or invents a figure.
* Server adapter: `sniper_suite::telegram_panel_source::CandlePanelSource`,
  over the PUBLIC `market_candles` table (0083). It serves the newest persisted
  1-minute candle for a mint.
* Conservatism (all unit-tested in `candle_to_panel`):
  * a gap-fill / zero-trade candle is **not** evidence of activity → no figure;
  * an observation older than `[telegram].panel_max_age_secs` → no figure;
  * `panel_max_age_secs = 0` disables cached figures entirely (mint-only card);
  * the price is the exact integer close in **quote MICROS per whole base
    token**, rendered with an explicit unit so no quote asset is assumed;
  * the candle's `source` and last-trade timestamp (`as_of`) are shown so a
    stale card cannot pass as current.
* A miss, stale observation, or backend failure all render the same honest
  "market data unavailable" notice. Liquidity and holder counts are omitted
  (the candle store does not carry them) — never zero-filled.

### Config

| Key | Default | Meaning |
|---|---|---|
| `[telegram].panel_enabled` | `false` | Enable the read-only token panel. |
| `[telegram].panel_max_age_secs` | `300` | Max age of a persisted candle the panel may show; `0` = mint only. |

Env overrides: `TELEGRAM_PANEL_ENABLED`, `TELEGRAM_PANEL_MAX_AGE_SECS`.

## 3. Verification status (honest)

* Local: module-telegram lib (169/169) includes the storage-failure and
  panel-provenance tests; server lib includes the adapter mapping and
  candle-projection unit tests.
* PostgreSQL harness `crates/server/tests/telegram_settings_store_pg.rs`
  (round-trip + default, cross-org isolation, unattributable-identity refusal)
  is **NOT_RUN** here (no PostgreSQL).
* No live Telegram round-trip, no live market fetch, and no funded trade is
  exercised or claimed. The panel reads only what the candle persistence loop
  has already written; if that loop is not attached, the card is mint-only.

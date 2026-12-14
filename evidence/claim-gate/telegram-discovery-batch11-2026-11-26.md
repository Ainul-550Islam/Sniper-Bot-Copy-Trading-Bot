# Batch 11 — durable Telegram UX, read-only token panel source, discovery read API

Date: 2026-11-26 (Asia/Dhaka). Toolchain: cargo/rustc 1.98.1 (rust-toolchain pin),
`CARGO_INCREMENTAL=0 -j 2 --test-threads=2`.
Scope: durable per-user Telegram settings (0082) + honest storage-failure UX;
read-only persisted-candle token panel with provenance/freshness; authenticated
read-only copy discovery surface over public `leader_stats` (0085).

**Honesty rule:** local/unit passes are reported as local passes; PostgreSQL,
live Telegram, live market fetch, chain observer/refresh, and funded follows are
**NOT_RUN** / open. No live money path is added or claimed.

## 1. Durable Telegram settings + storage-failure honesty

* `module_telegram::settings::SettingsStore::get` now returns
  `Result<UserSettings, SettingsError>`; new `SettingsError::Storage`
  (`storage_unavailable`). A backend failure is never a silent default.
* UX (`ux.rs`): `settings_for` propagates `Err`; `handle_command` and
  `handle_callback` refuse with `settings.unavailable` and never claim a save
  that did not land. All five former `let _ = store.put(...)` sites now check
  the result. New i18n keys `settings.unavailable` (en/bn parity).
* Server adapter `crates/server/src/telegram_settings_store.rs`
  (`PgSettingsStore`): bound to the deployment org over
  `TenantTelegramSettings` (0082); absent row → compiled default; writes
  attributed `telegram:<user_id>` under `TenantWriteScope` (`WriteOrigin::Stream`);
  `user_id <= 0` refused; `u64` buy size that overflows `i64` → `InvalidNumber`.
* Wiring: `main.rs` attaches the store when db + deployment org are known,
  else in-memory; `module_telegram::spawn_with_services` wraps the bot future
  in the tenant RLS scope. Bot builders `with_settings_store` / `with_panel_source`.
* Tests: module-telegram `storage_failure_refuses_honestly_and_never_claims_saved`
  (command + callback); server adapter mapping round-trip + overflow refusal.

## 2. Read-only token panel market source

* `module_telegram::panel`: new `PanelDataSource` trait + `PanelDataError`;
  `PanelMarket` gains `price_micros`, `source`, `as_of_ms`; renderer shows an
  explicit integer unit (`panel.price_unit`), `panel.source`, `panel.as_of`
  (en/bn). The renderer still never fetches/computes/invents.
* Server adapter `crates/server/src/telegram_panel_source.rs`
  (`CandlePanelSource`): newest persisted 1m candle from PUBLIC `market_candles`
  (0083). Pure `candle_to_panel` refuses gap-fill/zero-trade, stale beyond
  `[telegram].panel_max_age_secs`, and `max_age = 0`; attaches exact close
  micros + source + last-trade ts. Liquidity/holders omitted, never zero-filled.
* Config: new `[telegram].panel_max_age_secs` (default 300) synced across
  `config.rs` (struct + default + env `TELEGRAM_PANEL_MAX_AGE_SECS`),
  `config.toml.example`, `.env.template`, README env table.
* Tests: `candle_to_panel` fresh/stale/gap/zero-age; UX
  `panel_renders_attached_source_with_provenance`.

## 3. Copy discovery read API (public scorecards, authenticated)

* `crates/server/src/trading_data_plane/discovery.rs`:
  `GET /api/tenant/copy/discovery` (ranked eligible-only, window/method/limit,
  clamped to `MAX_RANK_LIMIT`) and `GET /api/tenant/copy/discovery/{leader}`
  (present/absent). Guard `Permission::BotRead` + `TradingModuleFamily::Copy`;
  no db → 503; invalid window/limit → 400; store error → 503. Read-only: never
  recomputes/fetches/writes; empty list is honest "no scored leaders yet".
* `LeaderStatsRow` derives `serde::Serialize`. Routes registered in
  `trading_data_plane/mod.rs`. OpenAPI paths `tenant.listCopyDiscovery` +
  `tenant.getCopyDiscoveryScorecard` in `openapi_control_plane_surface.rs`.
* The chain observer / refresh job that WRITES `leader_stats` remains OPEN;
  this batch adds only the read surface.

## 4. Executed results

| Suite / gate | Result |
|---|---|
| bot-core lib | **855 / 0** |
| module-telegram lib | **169 / 0** (was 167; +2 UX honesty/panel tests) |
| sniper-suite lib | **1036 / 0** (was 1032; +4 adapter unit tests) |
| openapi_router_conformance | 3 / 0 |
| fresh_tenant_contract | 11 / 0 |
| openapi_artifact | 7 / 0 |
| telegram_settings_store_pg | 3 tests, all **NOT_RUN** (POSTGRES_URL unset) |
| leader_discovery_pg | 2 tests, all **NOT_RUN** (POSTGRES_URL unset) |
| clippy `-D warnings` (module-telegram + bot-core + sniper-suite, lib+tests) | exit 0 |
| fmt `--check` | exit 0 |
| OpenAPI export + `--check` | v2.4.0, **208 paths** (was 206), YAML current |
| migration graph / protocol drift | 87 contiguous / STATIC_OK |
| stats 16 keys + sync `--check` | idempotent (0 on re-run) |
| GAP regen | 139 rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| snapshot / release manifest | regenerated |
| verify-package-clean (gitleaks on PATH) | **CLEAN**, 2198 files, exit 0 |
| mode-only diff | **61 intact** |

## 5. Explicitly NOT established here

* No PostgreSQL run of the settings/discovery harnesses (NOT_RUN).
* No live Telegram round-trip, no live market fetch, no candle persistence loop
  run, no chain observer / discovery refresh, no funded follow.
* The panel shows figures only if the candle persistence loop has written them;
  otherwise the card is mint-only. No live price/latency/revenue claim.

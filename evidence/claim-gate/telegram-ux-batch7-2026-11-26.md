# Batch 7 — Telegram UX: i18n, settings, menus, panel, signed callbacks

Date: 2026-11-26 (Asia/Dhaka). Scope: PART-A-SPEC.md execution order item 7 —
"Telegram UX/i18n/settings/menus/panel". Solana-kit landing enhancements remain
a later batch (every landing provider carries `layout_verified=false`).

## What was built

| File | Role |
|------|------|
| `crates/module-telegram/locales/{en,bn}.json` | Compiled-in message catalogs, identical key sets (parity test). |
| `crates/module-telegram/src/i18n.rs` | `Locale` (en/bn closed vocab) + `I18n` catalog; fallback requested→en→key, never panics, never invents text. |
| `crates/module-telegram/src/settings.rs` | `UserSettings` (0082 shape), validated `SettingsUpdate`, `SettingsStore` trait + `MemorySettingsStore`. Integer money fields (lamports/bps). |
| `crates/module-telegram/src/ux_callback.rs` | Signed `ux:v1` navigation payloads (HMAC-SHA256, shared `TELEGRAM_TRADE_SECRET`), TTL + future-skew checks, per-user per-minute rate limiter (`0` = refuse all). 52-char payload < 64-byte cap. |
| `crates/module-telegram/src/menu.rs` | Main + settings inline keyboards, localized labels, every button a signed TTL-bound callback. |
| `crates/module-telegram/src/panel.rs` | Read-only token card; canonical 32-byte base58 mint validation; caller-supplied figures only — NEVER fetches/computes/invents a number; compact mode. |
| `crates/module-telegram/src/ux.rs` | Orchestrator: `/menu`, `/language`, `/settings`, `/panel` + callback dispatch (ownership→rate-limit→verify→act). |
| `crates/module-telegram/src/lib.rs` | UX commands intercepted before the trade console; UX callbacks tried before the trade desk; 4 commands added to `setMyCommands`. |
| `crates/core/src/trading_repository/telegram_settings.rs` | `TenantTelegramSettings` over 0082 (RLS predicate + per-tx `set_config('app.org_id')`), pre-SQL bound validation, returned-org re-check. |
| `crates/core/tests/telegram_settings_pg.rs` | 3 env-gated PG tests (round-trip/defaults, validation-before-write, tenant isolation). |

## Design discipline

- **No new money path.** The UX surface only navigates and edits per-user
  preferences. Trading stays on the consent-gated console (`/buy`, `/sell`,
  `/confirm`); the panel only reminds the operator of that path.
- **Signed callbacks fail closed.** Order: ownership (foreign payloads fall
  through to the trade desk without consuming rate budget) → rate limit →
  signature → freshness. A forged payload never reaches the TTL check; the
  distinct `ux` prefix means a trade (`sc`/`sx`) payload can never verify as UX.
- **i18n never fabricates.** Missing bn key → English; missing everywhere → the
  raw key. Key parity is enforced by a test.
- **Panel honesty.** No market-data source is wired into the module, so the
  card shows the mint + "market data unavailable", never invented figures.
- **Settings bounds match 0082 exactly** (slippage 0..=10000 bps, buy >= 0,
  language en/bn), re-validated in the memory store AND before SQL.
- **Additive.** With UX unconfigured the pre-existing commands and trade
  confirmations behave exactly as before; the trade-desk callback path is
  unchanged for non-UX payloads.

## Executed gates (this batch)

| Gate | Result |
|------|--------|
| `cargo test -p module-telegram --lib` | **167 passed; 0 failed; 0 ignored** (was 130; +37) |
| `cargo test -p bot-core --lib` | **843 passed; 0 failed** (was 840; +3) |
| `cargo test -p module-copy --lib` | **127 passed; 0 failed** |
| `cargo test -p module-sniper --lib` | **255 passed; 0 failed** |
| `cargo test -p sniper-suite --lib` | **1022 passed; 0 failed** |
| `cargo test -p bot-core --test telegram_settings_pg` | compile OK; **NOT_RUN ×3** (POSTGRES_URL unset) |
| clippy `-p module-telegram -p bot-core --lib --tests -D warnings` | exit 0 |
| clippy `-p sniper-suite --lib --tests -D warnings` | exit 0 |
| `cargo check -p sniper-suite --bins` | exit 0 |
| rustfmt (batch-7 files) | clean |
| stats regen + sync | 16 keys; 29 markers; `stats_current` **PASS 93** |
| migration graph | **87 contiguous** |
| protocol drift | **STATIC_OK** |

No new config keys (the Part A `[telegram]` keys already existed and are
validated), no new migrations (0082 shipped in batch 1), no new HTTP routes ⇒
no OpenAPI regen and no GAP-row change required for this batch.

## NOT_RUN (honest)

- **PostgreSQL apply / RLS** for 0082 — NOT_RUN (no PG/docker in sandbox);
  `telegram_settings_pg` prints NOT_RUN ×3. FORCE RLS under the app role is
  exercised by the app-role suites, not this superuser harness.
- **Live Telegram API** — no live bot token used; the UX dispatch is unit-tested
  against the in-memory store and a local stand-in, not api.telegram.org.
- **DB-backed settings store wiring** — the module ships the in-memory store;
  attaching `TenantTelegramSettings` as the bot's `SettingsStore` (server
  wiring) is a follow-up integration, not done here.
- **Panel market-data source** — deliberately not wired; the card renders the
  honesty notice until a verified read-only data source is attached.

## Git hygiene

61 pre-existing mode-only diffs intact (zero content change), nothing committed.
Batch-7 additions are untracked; `lib.rs` carries the wiring delta (+100/−3).

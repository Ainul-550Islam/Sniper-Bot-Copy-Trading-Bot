# Claim gate — Part A batch 18 (Telegram panel cluster)

Date: 2026-11-26 · HEAD `d9891d6` (no commit made) · scope: Part A entries
**A086, A087, A088, A089, A090, A091**.

## What was verified before writing code

The Part A prompt was checked against the working tree entry by entry
(171 IDs after brace expansion). For this cluster the findings were:

| Entry | Finding before batch 18 |
|---|---|
| A086 | `panel.rs` was a renderer; no `panel/mod.rs` orchestration |
| A087 | `valid_mint()` existed, but **zero** URL detection — no pump.fun / dexscreener / solscan handling anywhere |
| A088 | card rendered market figures only; no position, no gate summary |
| A089 | **absent** — no buy/sell preset keyboard in the repo |
| A090 | no paste-flow harness |
| A091 | no keyboard-flow harness |

## What was implemented

* `crates/module-telegram/src/panel/mod.rs` — `PanelRequest`, `compose_panel`,
  `resolve_preset`, `PanelObservations`, `PanelView`.
* `crates/module-telegram/src/panel/paste_ca.rs` — `parse_paste`, `PasteSource`
  (3), `PasteRefusal` (9), exact-host URL splitting without a new dependency.
* `crates/module-telegram/src/panel/token_card.rs` — `render_token_card`,
  `PanelPosition`, `PanelGates`, `GateCheck`, `GateVerdict`, `CardSections`;
  `PanelDataSource` gained defaulted `position()` / `gates()`.
* `crates/module-telegram/src/panel/keyboards.rs` — `BUY_PRESETS` (lamports),
  `SELL_PRESETS` (bps), `sol_label`, `percent_label`, `buy_command`,
  `sell_command`, `panel_keyboard`.
* `crates/module-telegram/src/panel/context.rs` — `PanelContext` (bounded 4096,
  TTL, 60 s future skew, per chat+user).
* `ux_callback.rs` — 8 new `UxAction` variants (`b1 b5 b0 bz s2 s5 sf sz`);
  wire format unchanged, still 52 chars.
* `ux.rs` — `/panel` accepts a paste, gathers market/position/gates from the
  attached source, composes the card and offers presets; preset taps return
  console command text.
* `locales/en.json` + `locales/bn.json` — 29 new keys each (78 total, parity).
* `tests/support/mod.rs` — additive: `SentMessage.reply_markup`,
  `FakeTelegram::keyboards()`, `FakeTelegram::push_callback()`.

## Gate results (actual output, not claims)

| Gate | Result |
|---|---|
| `cargo test -p module-telegram` (12 targets) | **291 passed, 0 failed, 0 ignored** |
| — lib | 207 / 0 / 0 |
| — `panel_paste_ca_flow` (A090) | 5 / 0 |
| — `panel_keyboard_flow` (A091) | 5 / 0 |
| `cargo test -p sniper-suite --lib` | **1068 passed, 0 failed** |
| `cargo clippy -p module-telegram --all-targets -D warnings` | clean |
| `cargo clippy -p sniper-suite -D warnings` | clean |
| `cargo fmt -p module-telegram --check` | clean |
| `scripts/export-openapi.sh --check` | exit 0 |
| `scripts/verify-migration-graph.sh` | 88 contiguous migrations |
| `scripts/audit-test-env-guards.py --check` | 0 new unreviewed gaps |
| `scripts/generate-stats.sh` → `sync-doc-stats.py` | 16 keys → 36 markers updated |
| `scripts/regen-snapshot-manifest.sh` | 2188 files |
| `scripts/update-release-manifest.sh` | product **2230** · rust 904 · docs 181 · migrations 88 (final re-run after CHANGELOG/KNOWN-LIMITATIONS/evidence) |
| `scripts/verify-package-clean.sh` | **CLEAN**, exit 0 (final re-run) |
| `sync-doc-stats.py --check` (after) | 0 markers updated, exit 0 |

## Bugs found and fixed during the batch (not hidden)

1. **Context skew contradiction (my own new code).** `PanelContext::fresh`
   documented a 60 s future-skew allowance but also required `age >= 0`, which
   rejected every future-issued entry. The test caught it; the **code** was
   fixed to match the documented rule (the test was not relaxed).
2. **Harness substring trap.** `button(&kb, "1 SOL")` matched `0.1 SOL` first,
   so the harness tapped the wrong preset. Fixed to exact-label matching — a
   harness that taps the wrong button proves the wrong thing.
3. **Harness false positive.** `wait_for_text("/buy")` matched the card's own
   `/buy <mint> <sol>` hint. Fixed to wait for the full command with the real
   mint, and refusals are now asserted on `answerCallbackQuery` (a denial is a
   toast, not a message).
4. **Clippy.** `compose_panel` had 12 arguments → grouped into `PanelRequest`
   (no `#[allow]`); `Some(x).filter(|_| …)` → explicit `if`; `len() > 0` →
   `!is_empty()`. `#[derive(Debug)]` on `PanelRequest` was removed because
   `I18n`/`UxSigner` are not `Debug`.

## Safety properties asserted by tests

* Every preset tap leaves `port.call_count() == 0` and
  `accepted_order_count() == 0`.
* A forged signature produces no command, and the tap is still answered.
* A tap from another user in the same chat, or another chat with the same user,
  produces no command (context is per chat **and** user).
* A tap with no fresh card produces no command.
* A DexScreener chart paste produces no card and no keyboard.
* A disabled panel refuses even a valid paste.
* Every preset command round-trips through `commands::parse_command` to the
  same integer amount.

## NOT_RUN / not claimed

* **No live Telegram API call** in this batch. The harnesses use the stand-in
  Bot API server; the real-API test (`live_telegram_api.rs`) remains env-gated.
* **No Postgres, no live chain, no RLS coverage** was exercised here; the
  19 PG harnesses and `check-rls-coverage.sh` remain **NOT_RUN** in this
  environment, exactly as in batch 17.
* **Position and gate blocks render "unknown" in production** until the server
  supplies those views (Part A A113/A114, batch 20). The renderer and the trait
  are ready; no data is invented in the meantime.
* **DexScreener / solscan-account pastes stay refused by design.** This is a
  documented refusal, not an omission.
* Preset taps pre-fill text and do not submit — intentional, test-asserted.
* No commit was made. `git status --porcelain` = 292 paths; `git diff --summary` shows 63 mode changes, of which **61 are mode-only** and 2 also carry content edits — the same split as batches 10–17.
* `docs/KNOWN-LIMITATIONS.md` gained rows **50** (position/gate blocks render unknown until the server views land) and **51** (DexScreener / Solscan-account refusal is by design).

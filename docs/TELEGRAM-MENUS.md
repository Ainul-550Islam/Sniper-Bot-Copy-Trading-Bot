# Telegram account menus — wallets, positions, orders, copy, snipe, referral (Part A batch 19)

Covers Part A entries **A075, A080, A081, A082, A083, A084, A085** and their
harnesses **A092, A093, A128**.

## What was missing before this batch

| Entry | Before | Now |
|---|---|---|
| A075 free text → `paste_ca` | only `/panel <paste>` worked; a bare mint produced "Unknown command" | `commands::is_free_text_paste` + a dispatcher branch: a bare mint or accepted token link opens the card |
| A080 `wallets.rs` | `Command::Wallets` printed an `f64` `{:.4}` balance; no menu, no switch, no create | `wallets.rs`: list / switch / create through the port, integer SOL labels, mandatory no-keys notice |
| A081 `positions_view.rs` | absent | paginated positions with backend-formatted quantity / entry / PnL; a row tap opens the token card |
| A082 `orders_menu.rs` | absent | limit + DCA tabs, order detail, confirmed cancel |
| A083 `copy_menu.rs` | absent | follow sizing presets, unfollow, pause/resume, integer caps |
| A084 `snipe_menu.rs` | absent | on/off with caps restated in the prompt, filter toggles, integer caps |
| A085 `referral_menu.rs` | server `saas/referrals.rs` existed with **no Telegram surface** | read-only link / earnings / payout status, integer cents |
| A092 settings + wallets harness | absent | `tests/settings_wallets_flow.rs` — 9 tests through the real bot loop |
| A093 menus harness | absent | `tests/menus_flow.rs` — 17 tests through the real bot loop |
| A128 port vs PG under RLS | absent | `crates/server/tests/telegram_panel_port.rs` — 5 env-gated tests |

## The port contract

`TradeCommandPort` gained **eleven defaulted view methods**. Every default
returns `PortError::Unavailable("<view> … not provided by this deployment")`:

```text
wallets            switch_wallet       create_wallet
positions          open_orders         cancel_order
copy_settings      apply_copy_action
snipe_settings     apply_snipe_action  referral_summary
```

The five existing methods (`place_buy`, `place_sell`, `is_halted`,
`org_risk_limits`, `current_mode`) and the defaulted `place` are **unchanged**.
No view method can place an order: none of them takes an `OrderRequest`, and
`FakeTradePort::call_count()` stays 0 across every menu test.

**Why `Unavailable` and not an empty list.** An empty `Vec` would render as
"No wallets" / "No open positions" — a claim about the backend that the
deployment cannot support. The menus therefore refuse with a toast and render
nothing. `crates/server/tests/telegram_panel_port.rs` asserts this refusal for
all eleven methods on the real `DeploymentTradePort`.

## View types: no keys, integer money, unknown ≠ zero

`port_views.rs` defines the shapes. Three rules are enforced by construction:

1. **No key material.** `WalletSummary` has `id` (opaque custody id), `label`,
   `address` (public), `active`, `balance_lamports`. There is no field that
   could carry a private key, seed phrase or signer handle.
2. **Integer money or backend display strings.** Balances and caps are `u64`
   lamports; referral money is `i64` cents; quantity, entry price and PnL
   arrive pre-formatted from the backend that owns the decimals. No `f64`
   appears in any menu module.
3. **Unknown is not zero.** `balance_lamports: None` renders "balance unknown";
   `min_liquidity_display: None` renders "unset". A backend that did not answer
   can never look like an empty wallet or a zero floor.

| Renderer | Input | Output |
|---|---|---|
| `sol_label` | `1_500_000_000` lamports | `1.5 SOL` |
| `sol_label` | `12_345_678_901` lamports | `12.345678901 SOL` |
| `percent_label` | `2_500` bps | `25%` |
| `usd_label` | `12_345` cents | `$123.45` |
| `usd_label` | `-250` cents | `$-2.5` (a clawback keeps its sign) |
| `usd_label` | `i64::MIN` | `-92233720368547758.08` (no overflow) |

## Every mutation is staged, then confirmed

A mutating tap never calls the port directly. It builds an intent, stages it in
`MenuState`, and shows a confirm/abort keyboard whose text ends with
"Nothing has changed yet."

```text
tap "⏸ Pause mirroring"
  → stage PendingMenuAction::Copy(Pause)      (port untouched)
  → reply: "Apply this copy-trading change? … Nothing has changed yet."
tap "✅ Confirm"
  → take_pending()  ← DESTRUCTIVE: the staged action is removed
  → port.apply_copy_action(org, Pause)
  → re-render the copy menu
tap "✅ Confirm" again (replay)
  → take_pending() == None → refused, nothing applied
```

`take_pending` is destructive on purpose: a replayed confirm cannot apply the
same change twice. `tests/menus_flow.rs` proves this for order cancel — after
the replay exactly one order is canceled and the other is still `open`.

Enabling auto-snipe restates **both caps** in its prompt, because agreeing to
autonomous spending must show its limits before the operator confirms.

## What the menus deliberately do NOT offer

| Not offered | Why |
|---|---|
| Create a limit order / DCA schedule | order creation spends money; it stays on the consent-gated console |
| Follow a brand-new leader from a button | needs an address; the menu shows the console command instead of guessing one |
| Edit caps from a button | caps are enforced by the backend; the menu shows the console command |
| Referral payout / withdraw | moving money out belongs to the billing surface's audited flow |
| Any private-key display | the view type cannot carry one |

## Menu state: bounded, TTL-checked, per-operator

`menu_state.rs` remembers what a menu just showed, because a 52-char signed
callback payload cannot carry a wallet id, mint, order id or leader address.

| Rule | Behaviour |
|---|---|
| scope | keyed by `(chat_id, user_id)`; two operators never share it |
| TTL | a tap on a stale menu is refused and the entry purged |
| bounds | an index outside the remembered list is refused (`w9` cannot reach a wallet never shown) |
| capacity | `DEFAULT_CAP = 2048`; at capacity the newcomer is refused rather than evicting somebody else's live menu |
| fail-closed | `ttl_secs == 0` or `cap == 0` refuses every remember |
| list size | `MAX_ITEMS = 10`, matching the ten-button vocabulary |
| future skew | `FUTURE_SKEW_SECS = 60` |
| contents | opaque ids, public mints and public addresses only |

## Callback vocabulary

75 new `UxAction` variants were added (90 codes total), all two characters, all
inside the existing 52-char payload and the 64-byte Telegram cap:

| Group | Codes |
|---|---|
| navigation | `wm` `pm` `om` `cm` `nm` `rm` |
| wallet select / create | `w0`…`w9`, `wc` |
| positions paging / select | `pn` `pp`, `q0`…`q9` |
| orders tabs / select / cancel | `oa` `ol` `od`, `o0`…`o9`, `ox` |
| copy pause / resume / leaders / unfollow / sizing | `cp` `cr`, `l0`…`l9`, `cu`, `z1` `z2` `z5` `za` |
| snipe on / off / filters | `ne` `nd`, `f0`…`f9` |
| referral refresh | `rr` |
| shared confirm / abort | `ay` `an` |

`ux_callback::tests::every_action_round_trips` covers all 90; a code collision
would fail that test.

## Free text → panel (A075)

`commands::is_free_text_paste(text, prefix)` is the gate. It runs **after** the
UX commands and **before** the console, and only for text that is not a command:

| Input | Outcome |
|---|---|
| canonical bare mint | opens the card |
| `https://pump.fun/coin/<mint>` | opens the card |
| `https://solscan.io/token/<mint>` | opens the card |
| `https://solscan.io/account/<mint>` | explained refusal (ambiguous account) |
| `https://dexscreener.com/solana/<pair>` | explained refusal (pair ≠ mint) |
| `javascript:` / `file:` / unrelated host | not a candidate → normal dispatcher |
| a sentence containing a mint | not a candidate (more than one token) |
| `/buy <mint> 0.05 100` | unchanged: the consent gate answers |
| `buy the dip` | unchanged: the pre-existing parser treats a bare `buy` as a trade command, and the consent gate answers |
| any `/command` | unchanged |
| prefix configured, message not addressed to this bot | ignored |
| `panel_enabled = false` | no card |

`tests/free_text_paste_flow.rs` (11 tests) asserts each row, including that
`port.call_count()` stays 0 and that a preset on a pasted card still only
produces console command text.

## Localization

`locales/en.json` and `locales/bn.json` both carry **196 keys** (parity is
asserted by `i18n` tests). Numbers stay ASCII in both locales so a balance is
readable either way.

## Wiring

`TelegramBot::with_menu_context(Arc<dyn MenuContext>)` attaches the port and the
chat→organization resolution. Without it:

* the main menu shows **no** account buttons (`main_menu_with_menus(..., false)`
  is byte-identical to the legacy two-button menu);
* every account tap is refused with "not available on this deployment".

`MenuContext::organization` returns `None` for an unlinked chat, so a menu can
never read another tenant's data. `StaticMenuContext` is provided for
single-tenant deployments; multi-tenant deployments must resolve per chat.

## Verification

| Gate | Result |
|---|---|
| `cargo test -p module-telegram` (15 targets) | **418 passed / 0 failed / 0 ignored** |
| `cargo test -p sniper-suite --test telegram_panel_port` | 5 tests, all **NOT_RUN** (`POSTGRES_URL` unset) |
| `cargo clippy -p module-telegram --all-targets -D warnings` | clean |
| `cargo clippy -p sniper-suite --all-targets -D warnings` | clean |
| `cargo fmt --check` | clean |

The PG harness is env-gated exactly like the other PG suites: it prints
`NOT_RUN:` and returns without `POSTGRES_URL`; `REQUIRE_POSTGRES=1` makes an
absent database a hard failure and `REQUIRE_RLS=1` makes an absent RLS
foundation a hard failure. No `#[ignore]` is used.

## Known limitations after this batch

* `DeploymentTradePort` does not yet override the eleven view methods, so on a
  real deployment every account menu refuses honestly. The server-side reads
  (token detail, wallet tracker REST) are separate Part A entries.
* The PG/RLS proof is NOT_RUN in this environment; it is not a PASS.
* Caps and new-leader follows are console-command flows, not menu buttons.

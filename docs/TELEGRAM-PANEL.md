# Telegram token panel — paste intake, card, presets (Part A batch 18)

Covers Part A entries **A086, A087, A088, A089** and their flow harnesses
**A090, A091**.

## What was missing before this batch

| Entry | Before | Now |
|---|---|---|
| A086 `panel/mod.rs` | `panel.rs` was a renderer only; no orchestration | `panel/mod.rs` composes intake → card → presets via `compose_panel(&PanelRequest)` |
| A087 `paste_ca` | `valid_mint()` only — **no URL detection at all** | `panel/paste_ca.rs`: bare mint, pump.fun, solscan token pages; typed refusals for everything else |
| A088 `token_card` | market figures only | `panel/token_card.rs`: market + **position summary** + **gate summary**, each with an explicit "unknown" state |
| A089 `keyboards` | **absent** — no buy/sell presets anywhere | `panel/keyboards.rs`: buy 0.1 / 0.5 / 1 SOL + X, sell 25 / 50 / 100 % + X, back |
| A090 paste flow harness | absent | `tests/panel_paste_ca_flow.rs` — 5 tests through the real bot loop |
| A091 keyboard flow harness | absent | `tests/panel_keyboard_flow.rs` — 5 tests tapping real payloads off the wire |

## The safety property: presets do not move money

A preset tap resolves to **console command text**, nothing else:

```text
tap "Buy 0.1 SOL"
  → verify ux signature + TTL + rate limit
  → recall the mint from the per-(chat,user) panel context
  → reply: "Send this command to start the consent-gated flow:
            /buy <mint> 0.1
            Nothing was executed. Consent and /confirm are still required."
```

The operator then sends that command, which goes through the **existing**
consent gate and the signed `sc`/`sx` confirmation protocol. There is no second
execution path: `panel::keyboards` cannot construct an `OrderRequest`, holds no
port, no signer registry and no executor. Both harnesses assert
`port.call_count() == 0` after every tap, including the forged-payload case.

## Integer money only

Presets are stored as **lamports** (`u64`) and **basis points** (`u16`):

| Preset | Stored value | Label |
|---|---|---|
| Buy 0.1 SOL | `100_000_000` lamports | `sol_label()` → `0.1` |
| Buy 0.5 SOL | `500_000_000` lamports | `0.5` |
| Buy 1 SOL | `1_000_000_000` lamports | `1` |
| Sell 25 % | `2_500` bps | `percent_label()` → `25` |
| Sell 50 % | `5_000` bps | `50` |
| Sell 100 % | `10_000` bps | `100` |

Labels are derived by integer division and remainder. No `f64` appears in the
panel, so `0.1` can never drift to `0.1000000000000000055…`. A test round-trips
every preset command through `commands::parse_command` to prove the text the
operator sends parses back to the same amount.

## Paste intake: what is accepted, what is refused, and why

| Input | Outcome |
|---|---|
| canonical 32-byte base58 mint | accepted (`bare`) |
| `https://pump.fun/coin/<mint>`, `https://pump.fun/<mint>` | accepted (`pump_fun`) |
| `https://solscan.io/token/<mint>` | accepted (`solscan`) |
| `https://dexscreener.com/solana/<addr>` | **refused** — `pair_address_not_mint` |
| `https://solscan.io/account/<addr>` | **refused** — `ambiguous_account` |
| any other host | **refused** — `unsupported_host` |
| `javascript:`, `file:`, `data:` | **refused** — `unsupported_scheme` |
| `https://pump.fun@evil.tld/...` | **refused** — `malformed_url` (userinfo) |
| `https://pump.fun.attacker.tld/...` | **refused** — `unsupported_host` (exact host match) |
| two addresses in one paste | **refused** — `multiple_tokens` |

**Why DexScreener is detected but refused.** The path segment of a DexScreener
chart is the **pair/pool address**, not the token mint. Accepting it would aim
a card — and a pre-filled buy — at the wrong account. The parser recognizes the
shape and refuses it with an explanation that tells the operator to paste the
mint itself. This is repo rule 4 (unverified layout ⇒ refuse) applied to URL
semantics rather than to an API response.

Host matching is exact after lowercasing, stripping a `www.` prefix and a
numeric port. Userinfo is rejected outright so a trusted-looking host cannot be
smuggled in front of `@`.

## The panel context (why a tap needs a fresh card)

Telegram caps `callback_data` at 64 bytes; the signed UX payload is already 52,
so a 44-character mint cannot ride along. `panel/context.rs` remembers the last
mint per `(chat_id, user_id)`:

* **TTL** = `telegram.callback_ttl_secs`. A tap on a stale card is refused.
* **Future skew** = 60 s, the same rule as the UX callback protocol.
* **Bounded** at 4096 entries. At capacity, expired entries are purged; if it is
  still full the new entry is refused and the card is shown **without** presets
  plus a notice. One operator's context is never evicted for another's.
* **Scoped** per chat *and* user — two operators in one group never share it.
* **Canonical only** — a non-canonical mint is never stored.
* UX state, not financial state: deliberately not persisted.

## Honesty rules in the card

* No market source attached, a miss, a stale observation or a backend error all
  render `Market data unavailable` — never zeros.
* No position observation renders `Position: unknown`, **not** "flat".
* No gate observation renders `Gates: unknown`, **not** "clear". An empty gate
  list has verdict `Unknown`, never `Clear`.
* A gate summary always carries the note that it is a past observation and the
  console re-checks risk at confirmation time. A displayed "clear" is not an
  authorization.
* `PanelDataSource` gained `position()` and `gates()` with default `Ok(None)`
  implementations, so an existing source keeps compiling and simply reports
  "unknown" until the server supplies those views (Part A A113/A114, batch 20).

## Config

No new config keys. Presets are offered whenever `telegram.panel_enabled` is
true, because a tap only produces text and adds no money path. Existing keys
used: `panel_enabled`, `callback_ttl_secs`, `callback_rate_limit_per_min`
(`0` still refuses every tap), `default_language`.

## Localization

29 new keys in **both** `locales/en.json` and `locales/bn.json` (78 keys each,
parity enforced by the existing test). Every refusal has its own message; none
falls back to a generic error.

## Tests

| Suite | Result |
|---|---|
| `module-telegram` lib (incl. new `panel::*` units) | **207 passed, 0 failed, 0 ignored** |
| `tests/panel_paste_ca_flow.rs` (A090) | **5 passed** |
| `tests/panel_keyboard_flow.rs` (A091) | **5 passed** |
| whole `module-telegram` crate (12 targets) | **291 passed, 0 failed, 0 ignored** |
| `sniper-suite` lib (regression) | **1068 passed, 0 failed** |
| `cargo clippy -p module-telegram --all-targets -D warnings` | clean |
| `cargo fmt -p module-telegram --check` | clean |

The keyboard harness reads the `reply_markup` the bot actually sent and taps
that exact payload — it never re-encodes one, so a signing or wiring regression
cannot hide behind a self-made payload. `tests/support/mod.rs` gained
`SentMessage.reply_markup`, `FakeTelegram::keyboards()` and
`FakeTelegram::push_callback()` to make that possible (additive only).

## Known limits after this batch

* The server's panel source still supplies market figures only; position and
  gate blocks render "unknown" until the data-plane views land (A113/A114).
* DexScreener and Solscan-account pastes stay refused by design.
* Preset taps pre-fill text; they do not submit. This is intentional and is
  asserted by tests, not a gap.

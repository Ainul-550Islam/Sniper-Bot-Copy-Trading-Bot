# Claim gate — Telegram account menus (Part A batch 19)

Date: 2026-11-26
Scope: Part A entries **A075, A080, A081, A082, A083, A084, A085, A092, A093, A128**
Base commit: `d9891d6` (no commit made; working tree only)

## 1. What is claimed

Ten Part A entries are implemented in the working tree and verified by the
gates below. Six new menu/view modules, one new port-view type module, one new
menu-state module, three new integration harnesses and one new env-gated PG
harness were added; eight existing files were extended additively.

## 2. Commands actually run, and their actual output

### 2.1 module-telegram, full crate

```
CARGO_INCREMENTAL=0 cargo test -p module-telegram -j 2 -- --test-threads=2
```

| Target | passed | failed | ignored |
|---|---|---|---|
| `src/lib.rs` (unit) | 297 | 0 | 0 |
| `tests/audit_redaction.rs` | 3 | 0 | 0 |
| `tests/buy_sell_flow.rs` | 24 | 0 | 0 |
| `tests/consent_policy.rs` | 10 | 0 | 0 |
| `tests/existing_commands_unchanged.rs` | 6 | 0 | 0 |
| `tests/free_text_paste_flow.rs` (NEW) | 11 | 0 | 0 |
| `tests/limits_and_rate.rs` | 9 | 0 | 0 |
| `tests/live_telegram_api.rs` | 3 | 0 | 0 |
| `tests/menus_flow.rs` (NEW) | 17 | 0 | 0 |
| `tests/nonce_and_pending.rs` | 10 | 0 | 0 |
| `tests/panel_keyboard_flow.rs` | 5 | 0 | 0 |
| `tests/panel_paste_ca_flow.rs` | 5 | 0 | 0 |
| `tests/parse_and_validation.rs` | 8 | 0 | 0 |
| `tests/settings_wallets_flow.rs` (NEW) | 9 | 0 | 0 |
| doc-tests | 1 | 0 | 0 |
| **Total (15 targets)** | **418** | **0** | **0** |

Baseline before this batch was 291 across 12 targets; the delta is +127 tests
and +3 targets.

### 2.2 server library (regression check)

```
CARGO_INCREMENTAL=0 cargo test -p sniper-suite --lib -j 2 -- --test-threads=2
test result: ok. 1068 passed; 0 failed; 0 ignored; 0 measured; finished in 64.45s
```

Unchanged from the batch-18 baseline: the additive port methods and the new
`with_menu_context` builder did not disturb the server plane.

### 2.3 the new PG harness — NOT_RUN, not PASS

```
CARGO_INCREMENTAL=0 cargo test -p sniper-suite --test telegram_panel_port -j 2 \
    -- --test-threads=2 --nocapture
```

Actual output:

```
running 5 tests
NOT_RUN: a_menu_view_never_places_an_order (POSTGRES_URL unset)
NOT_RUN: limit_order_rows_are_tenant_isolated_under_rls (POSTGRES_URL unset)
NOT_RUN: the_port_refuses_a_foreign_organization (POSTGRES_URL unset)
NOT_RUN: referral_rows_are_tenant_isolated_under_rls (POSTGRES_URL unset)
NOT_RUN: unwired_menu_views_refuse_instead_of_returning_empty_lists (POSTGRES_URL unset)
test result: ok. 5 passed; 0 failed; 0 ignored
```

**The "5 passed" line is NOT evidence.** Every test returned at its gate. No
PostgreSQL was available in this environment, so:

* tenant isolation of `limit_orders` under RLS — **NOT_RUN**
* tenant isolation of `referral_codes` under RLS, including the cross-tenant
  `WITH CHECK` write refusal — **NOT_RUN**
* the deployment port's eleven-method refusal contract against a migrated
  database — **NOT_RUN**
* "a menu view never creates a trade row" against real PG — **NOT_RUN**

`REQUIRE_POSTGRES=1` turns the absent database into a hard failure;
`REQUIRE_RLS=1` turns an absent `app.current_org_id()` into a hard failure.
There is no `#[ignore]` anywhere in the file.

### 2.4 lint and format gates

```
CARGO_INCREMENTAL=0 cargo clippy -p module-telegram --all-targets -j 2 -- -D warnings   → clean
CARGO_INCREMENTAL=0 cargo clippy -p sniper-suite   --all-targets -j 2 -- -D warnings   → clean
CARGO_INCREMENTAL=0 cargo fmt -p module-telegram -p sniper-suite                        → applied
```

Clippy initially rejected nine items (two `cloned_ref_to_slice_refs`, seven
`too_many_arguments`). They were fixed by **changing the code**, not by
`#[allow]`: a `TapContext` struct and a `MenuRender<'a>` struct now carry the
per-tap facts, exactly as `PanelRequest` did in batch 18.

### 2.5 Packaging, schema and API gates (actual output)

```
bash scripts/generate-stats.sh          → wrote docs/STATS.md (16 keys)
python3 scripts/sync-doc-stats.py       → updated 36 marker value(s)
bash scripts/regen-snapshot-manifest.sh → SNAPSHOT-MANIFEST.sha256 (2188 files)
bash scripts/update-release-manifest.sh → product_files=2244 rust_files=916
                                          docs_files=182 migrations=88 (high water 0088)
PATH=/tmp:$PATH bash scripts/verify-package-clean.sh
                                        → file set: 2245 files
                                        → CLEAN: no binaries, oversized files,
                                          secrets, forbidden trees, or licence
                                          problems found.
python3 scripts/sync-doc-stats.py --check → updated 0 marker value(s)
bash scripts/verify-migration-graph.sh  → 88 contiguous migrations; operator and
                                          tenant strategy tables are separated
python3 scripts/audit-test-env-guards.py --check
                                        → 103 env-mutating tests, 88 guarded,
                                          15 reviewed exceptions, 0 NEW gaps
bash scripts/export-openapi.sh --check  → contract 2.4.0, 208 paths, exit 0
bash scripts/check-protocol-drift.sh    → STATIC_OK, exit 0
```

Release-manifest delta vs batch 18: product 2230 → **2244**, rust 904 → **916**,
docs 181 → **182**, migrations **88** (unchanged — no schema added).

Note on the snapshot manifest: `regen-snapshot-manifest.sh` hashes the
**git-tracked** set, so it still reports 2188 files. The 112 new files from
batches 1–19 are untracked (no commit is made in this work), which is why the
snapshot count does not move while the release manifest — which walks the tree —
does. This is pre-existing script behaviour, not a missing file.

`check-rls-coverage.sh` was **not** run: it needs Docker or a local PostgreSQL
cluster, neither of which exists here. It remains **NOT_RUN**, exactly as in
every prior batch.

## 3. Safety properties, and the test that proves each

| Property | Proof |
|---|---|
| a menu tap never places an order | every test in `menus_flow.rs` and `settings_wallets_flow.rs` asserts `port.call_count() == 0` |
| a mutation needs two taps | `cancelling_an_order_needs_two_taps_and_a_confirm_is_single_use`, `pausing_copy_is_staged_then_confirmed`, `enabling_auto_snipe_shows_the_caps_before_it_is_confirmed` |
| a confirm is single-use | same cancel test: after a replayed confirm exactly one order is `canceled`, the other stays `open` |
| abort applies nothing | `aborting_a_cancel_applies_nothing` |
| a foreign operator cannot confirm | `a_foreign_operator_cannot_confirm_a_staged_change` |
| a tampered payload is refused | `a_tampered_menu_payload_is_refused`, `a_forged_wallet_index_cannot_reach_custody` |
| an unlinked/foreign chat reads no tenant data | `an_unlinked_chat_reads_no_tenant_wallets` |
| an unavailable backend refuses instead of showing empty data | `unavailable_menus_refuse_honestly_instead_of_showing_empty_data`, `an_unavailable_wallet_view_refuses_without_inventing_wallets` |
| no key material is printed | `the_wallets_menu_lists_public_data_and_no_keys` + `WalletSummary` has no key-capable field |
| unknown balance ≠ 0 | `an_unknown_balance_renders_unknown_not_zero` |
| caps are integer-derived | `caps_are_exact_integer_sol_labels`, `a_zero_cap_is_zero_not_unlimited` |
| referral cents are exact, sign preserved, no overflow | `cents_render_exactly_with_integer_arithmetic`, `the_extreme_cents_values_do_not_overflow`, `a_clawback_keeps_its_negative_sign` |
| enabling auto-snipe restates both caps | `enabling_auto_snipe_shows_the_caps_before_it_is_confirmed` |
| referral has no payout button | `the_referral_menu_is_read_only_and_formats_cents_exactly` |
| free text never reinterprets a command | `every_command_keeps_its_meaning_including_the_consent_flow`, `a_bare_buy_sentence_still_reaches_the_consent_gate` |
| ordinary chat still reaches the dispatcher | `ordinary_chat_is_still_an_unknown_command` |
| no account buttons without a menu context | `no_account_buttons_appear_without_a_menu_context`, `the_account_menu_row_appears_only_when_menus_are_wired` |
| every callback code round-trips | `ux_callback::tests::every_action_round_trips` (90 codes) |
| locale parity | `i18n` parity tests; en = bn = 196 keys |

## 4. Corrections made during this batch (honesty log)

1. **A075 was a false positive in the earlier audit.** The marker-based audit
   matched `trade_port.rs` and reported DONE. The prompt asks for free text →
   `paste_ca` in `commands.rs`; the dispatcher had no such path. The ledger was
   corrected to MISSING before implementation, and the entry is now genuinely
   implemented.
2. **The main menu was missing four buttons.** The first `menus_flow.rs` run
   failed because only wallets/positions had been added. The orders/copy/snipe/
   referral row was added to `menu.rs`, with a unit test asserting eight buttons
   when wired and two when not.
3. **Two locale values lost their emoji** (`menu.copy`, `menu.snipe` in `en`).
   Caught by the harness's exact-label lookup and fixed.
4. **Four harness expectations were wrong, not the code.** "switched"/"created"
   are callback *toasts*, not message bodies; menu labels live in
   `reply_markup`; the settings heading is "Your settings" / "Settings saved".
   The harness was corrected and each correction carries an inline comment
   explaining why. No safety expectation was relaxed.
5. **`buy the dip` is not ordinary chat.** The pre-existing parser accepts a
   bare `buy` token as a trade command. The harness was split so that behaviour
   is asserted explicitly (`a_bare_buy_sentence_still_reaches_the_consent_gate`)
   rather than being silently reclassified by this batch.
6. **A missing doc comment on `FakeTradePort::clear_failure`** (pre-existing)
   was added so the crate stays warning-clean under `#![warn(missing_docs)]`.

## 5. What is NOT claimed

* **No live Telegram traffic.** Every harness points the client at a local
  stand-in Bot API server.
* **No PostgreSQL / RLS proof.** Section 2.3 is NOT_RUN. The repo-wide PG count
  is now **20 NOT_RUN** (19 before + this harness).
* **No server-side view data.** `DeploymentTradePort` still inherits the
  eleven `Unavailable` defaults, so on a real deployment every account menu
  refuses. Wiring those reads is a later batch (A113/A114 and the port
  overrides).
* **No new migration.** The next migration number remains **0089**; this batch
  added no schema.
* **No commit.** All work is in the working tree at base `d9891d6`.
* **No cap-editing or new-leader buttons.** Those remain console-command flows
  by design, and the menus say so.

## 6. Files

New (12):

```
crates/module-telegram/src/port_views.rs
crates/module-telegram/src/wallets.rs
crates/module-telegram/src/menu_state.rs
crates/module-telegram/src/positions_view.rs
crates/module-telegram/src/orders_menu.rs
crates/module-telegram/src/copy_menu.rs
crates/module-telegram/src/snipe_menu.rs
crates/module-telegram/src/referral_menu.rs
crates/module-telegram/tests/settings_wallets_flow.rs
crates/module-telegram/tests/menus_flow.rs
crates/module-telegram/tests/free_text_paste_flow.rs
crates/server/tests/telegram_panel_port.rs
```

Modified (10):

```
crates/module-telegram/src/lib.rs            (module decls, re-exports, with_menu_context, free-text branch)
crates/module-telegram/src/ux.rs             (MenuContext, TapContext/MenuRender, 75 callback arms, helpers)
crates/module-telegram/src/ux_callback.rs    (+75 variants, codes, round-trip list)
crates/module-telegram/src/menu.rs           (main_menu_with_menus + account rows + test)
crates/module-telegram/src/commands.rs       (is_free_text_paste + 2 tests)
crates/module-telegram/src/trade_port.rs     (11 defaulted methods, FakeViews, fake impls, doc fix)
crates/module-telegram/src/panel/mod.rs      (re-export looks_like_token_paste)
crates/module-telegram/src/panel/paste_ca.rs (looks_like_token_paste + 3 tests)
crates/module-telegram/tests/support/mod.rs  (start_with_menus, tap, last_keyboard, LinkedMenuContext)
crates/module-telegram/locales/{en,bn}.json  (+118 keys each ⇒ 196)
```

Docs: `docs/TELEGRAM-MENUS.md`, `docs/KNOWN-LIMITATIONS.md` rows 52–54,
`CHANGELOG.md` `[Unreleased] batch-19`, `PART-A-SPEC.md`, `PART-A-PROGRESS.md`.

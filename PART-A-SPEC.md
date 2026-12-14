# Part A / 2 — received spec (2026-11-26)

Status: **IN PROGRESS — batches 1–18 implemented and verified (bot-core lib 882/882, sniper-suite lib 1068/1068, module-copy lib 141/141, module-sniper lib 255/255, module-telegram 291/291 (lib 207), solana-kit lib 554/554, global_risk_accounting 29/29, clippy -D warnings 0 on toolchain 1.98.1, fmt 0, OpenAPI router conformance 3/3 + artifact 7/7 (208 paths), 88 contiguous migrations); batch 19 open. Batch 18 = the Telegram panel cluster (Part A A086-A091): paste intake accepts a bare mint, pump.fun coin pages and solscan token pages, and REFUSES a DexScreener chart (its path segment is the pair address, not the mint) and a solscan account page, with exact host matching so lookalike domains and userinfo cannot smuggle a trusted host; the card gained position and pre-trade gate summaries that render "unknown" rather than "flat"/"clear" when no observation exists; buy 0.1/0.5/1/X SOL and sell 25/50/100/X% presets exist as integer lamports/basis-points with labels derived by integer division (no f64), and a tap resolves ONLY to console command text so money still moves through consent plus the signed sc/sx confirmation; a bounded TTL-checked per-(chat,user) panel context carries the mint because Telegram caps callback_data at 64 bytes; module-telegram 291/0 across 12 targets, sniper-suite 1068/0, clippy+fmt clean, package-clean CLEAN 2230. NOT established: no live Telegram API call in this batch, position/gate blocks render unknown until the server data-plane views land (A113/A114), and all 19 PG harnesses plus RLS coverage remain NOT_RUN. Batch 17 = the credit step batch 9 deliberately left open: a Confirmed crypto settlement now credits its linked fiat invoice inside the SAME TenantScope transaction (compare-and-set UPDATE so concurrent observations cannot double-credit; a refusal is reported and leaves the fiat row untouched; a DB error rolls the whole observation back), with a pure decide_credit/apply_credit in bot_core::billing::crypto_credit carrying a closed 12-label refusal vocabulary. FIRST it closed a real hole: crypto checkout took a caller-supplied invoice_id AND amount_cents with nothing tying them together, so a 1-cent quote linked to a 1000-dollar invoice could have marked it paid; check_checkout_link now refuses such a checkout (409 invoice_link_refused) and the credit decision independently re-derives the expected raw from the linked invoice's own cents at the frozen rate. Only Confirmed credits (detected is not money); underpaid/overpaid/expired/canceled never do; no link, cross-tenant, non-crypto provider, partial payment, unpriced/unproven/unverifiable quote and proof-less rows are refused; paid_at is the settlement's confirmed_at; re-delivery is an idempotent already_paid and every safety check runs before that shortcut. bot-core 882/0 (+19), sniper-suite 1068/0 (+7), clippy 0 across six crates, OpenAPI unchanged at 208 paths, migrations unchanged at 88 (no new migration). NOT established: all 19 PG-gated tests NOT_RUN including the 4 new crypto_credit_pg cases, currency parity is NOT verified (no quote currency column), the new credit response field is not in a typed OpenAPI schema, and nothing downstream moves (entitlements, subscription activation, dunning, revenue recognition, refunds, payment_transactions). Batch 16 = the batch-8 landing router finally reachable from the executor: BroadcastMode::Landing (selected when landing.enabled, superseding use_jito/jito_race), Executor::with_landing + attach_landing at all four trading-module executor constructions (copy entries, copy exit sweeper, sniper entries, sniper exit sweeper) and both dispatch sites (run, run_prebuilt); fail-closed LANDING_NOT_CONFIGURED / LANDING_UNSIGNED (definite) and LANDING_SIGNATURE_MISMATCH (ambiguous), never a silent downgrade to plain RPC; acceptance only reaches Pending and the chain confirms, bytes sent as built, OUR signature returned, accepting route + provider receipt recorded in the durable ledger reason. FIRST a real money-path classification defect was proven with a red test and fixed: classify_send_error's private word table called a gateway 429 DEFINITE while SendError::from_rpc deliberately calls RateLimited AMBIGUOUS ("a gateway can rate-limit after forwarding"), so a possibly-landed trade was recorded as failed and a retry could double-spend; the text classifier now delegates to provider::classify_message and maps exactly as from_rpc, keeping unknown text ambiguous, and the existing matrix test's unsafe expectation was corrected (not relaxed) with the reason inline. solana-kit 554/0 (+8 hermetic tests, scripted LandingProvider, offline signing), clippy 0 across six crates, OpenAPI unchanged at 208 paths, migrations unchanged at 88; NO live landing proof, the six newer vendor layouts remain unverified and refuse, no tip instruction is inserted by the landing arm, ShredStream stays gated; all 15 PG-gated tests NOT_RUN and check-rls-coverage.sh NOT_RUN. Batch 15 = workspace-wide process-env test isolation: ONE test-only lock per test binary (test_env::PROCESS_ENV, tokio mutex, held for the WHOLE test body) replacing both the batch-13 LIVE_BILLING lock and the older custody::test_support::ENV_LOCK, which were two different mutexes guarding overlapping variables (the network_policy canary clears LIVE_BILLING and LIVE_CUSTODY and DEPLOYMENT_SMOKE_LIVE and STAKING_E2E, so two locks could not serialize them); 100 guard statements (79 server lib + 10 integration + 11 module-telegram); a SECOND REAL flake found and fixed in module-telegram (callbacks.rs sets TELEGRAM_TRADE_SECRET to junk while ten ux.rs tests build Ux::new(..).unwrap() which reads the same var via UxSigner::from_env_or_random); scripts/audit-test-env-guards.py --check reports 103 env-mutating tests / 88 guarded / 15 reviewed exceptions with inline reasons / 0 new gaps; the earlier name-based "202 unguarded" figure was a false-positive count and is superseded; server lib 1061/0 x3 and telegram 169/0 x3 (observed determinism, not proof); no production behaviour change, no compile-time enforcement, the audit script is NOT wired into CI, reader-only races still need manual tracing; all 15 PG-gated tests NOT_RUN and check-rls-coverage.sh NOT_RUN (its FAIL line is an environment refusal, not a pass); the chain observer is still absent so market_trade_legs and leader_stats remain empty. Batch 14 = public observed-leg ledger migration 0088 (market_trade_legs: no tenant column, integer-only amounts with decimals, immutable economics keyed by leg_id) + MarketTradeLegRepo (idempotent re-delivery, conflicting re-delivery aborts the whole batch, bounded ordered reads, retention) + LedgerRoundTripSource, the first real RoundTripSource, attached in main.rs (truncated read refused, unusable rows refused, negative-epoch FIFO defect found and fixed); migrations now 88, OpenAPI unchanged at 208 paths, all 15 PG-gated tests NOT_RUN and check-rls-coverage.sh NOT_RUN (no Docker/PostgreSQL); the chain observer that writes legs is still open so both tables remain empty. Batch 13 = pure integer round-trip pairing (module_copy::discovery::round_trips::pair: FIFO cost basis, exact conservation, sell-without-inventory refused whole, duplicate leg refused, book isolation, delivery-order independent, open inventory never a result) + the LIVE_BILLING shared test-env guard across 21 tests in both crate roots (server lib 1053/0 on three consecutive runs) + a decision record refusing copy_events as the round-trip source (double-precision amounts, tenant-scoped vs public leader_stats); no chain observer ships, all 11 PG-gated tests NOT_RUN, OpenAPI unchanged at 208 paths. Batch 12 = the two WRITER halves behind batch 11 reads: CandlePump (bounded non-blocking tick ingress, OhlcAggregator, CandleSink over MarketCandleRepo, failed/partial write retained in a bounded retry set and never claimed as written, invalid tick/candle refused, retention prune, new [market_data].flush_interval_secs default 5 synced 3 places) and DiscoveryRefresh (RoundTripSource seam for the still-open chain observer, existing pure score_all, LeaderStatsSink over LeaderStatsRepo, empty/failed observation writes AND deletes nothing, ineligible rows keep honesty columns); no chain observer or live tape adapter ships, both PG harnesses NOT_RUN, OpenAPI unchanged at 208 paths; a pre-existing LIVE_BILLING test-env race was observed and reported (open). Batch 11 = durable per-user Telegram settings over 0082 (SettingsStore::get -> Result, SettingsError::Storage, UX refuses honestly on backend failure, PgSettingsStore bound to deployment org with attributed writes) + read-only token panel source over persisted market_candles 0083 (gap/stale/zero-age refused, exact integer close micros + source + as_of, new panel_max_age_secs config synced 4 places) + authenticated read-only copy discovery API over public leader_stats 0085 (ranked eligible-only + single scorecard, OpenAPI +2 paths = 208); chain observer/refresh job and all PG/live legs NOT_RUN. Batch 10 = control-store write-certainty (GAP 124: Backend vs OutcomeUncertain, 503 applied:false/null + outcome:not_applied/uncertain, documented on module enable/disable) + per-(chain,address,asset) funding selection with deterministic tie-break and exact numeric (GAP 110, staleness bound deliberately omitted) + five env-gated live-validation harnesses (latency/funded-preflight/pumpfun/pumpswap/polymarket; compile clean, hermetic NOT_RUN, EXTERNAL_REQUIRED and REQUIRE-hard-FAIL branches proven; live runs owner-only NOT_RUN) + two funded-keypair gitleaks rules (verified firing, repo clean) + read-only verify-package-clean.sh + PLATFORM-FEE-MODEL/STAKING-KEY-ROTATION docs + Grafana dashboard (19 panels, all metrics real) + manifest/stat regen (GAP OPEN 12→10). Funding PG harness and all live round-trips NOT_RUN. Batch 9 = crypto (on-chain) SaaS settlement data plane: integer-money crypto domain (frozen rate_micros + provenance, round-up quote, detected≠confirmed pure state machine, underpaid/overpaid never auto-credited, expired terminal), Solana adapter with bs58 32-byte pay_to verification + verified-only registry, 5 tenant-scoped routes over crypto_invoices via RLS TenantScope (cross-tenant 404, BIGINT-as-string), owner-only live_env-gated observe intake (no fabricated chain read), BillingProviderKind::Crypto with fail-closed fiat checkout/registry refusal, OpenAPI regen. Live chain read/polling, real-PG crypto CRUD/RLS (0086 not applied), and confirmed→fiat-invoice credit wiring NOT_RUN. Batch 8 = solana-kit landing (integer tip policy fixed/percentile + escalation + provider-min, standard sendTransaction route for the six newer labels gated behind layout_verified, parallel first-acceptance router, config factory with explicit refusals + breaker, durable-nonce anti-reuse guard, idempotent ATA pre-warm planner, feature-gated ShredStream config gate that refuses the unverified gRPC wire, offline landing_benchmark example). Six vendor proprietary layouts NOT verified (refuse by default); executor LandingService wiring + live landing proof are follow-ups. Batch 7 = Telegram UX (en/bn i18n catalogs with key parity, per-user settings matching 0082, signed TTL+rate-limited ux callbacks, localized menus, read-only token panel that never invents figures, TenantTelegramSettings repo + env-gated PG tests NOT_RUN). Batch 6 = sniper migration watcher (pure state machine, observe-only by default), social CA intake (candidates only, layout_verified gate, no live fetch), verified risk providers (RugCheck/GoPlus/Birdeye parsers from official docs, fail-closed; DexScreener refused — no verified parser), entry gate 12b wired with no bypass. Batch 5 = copy discovery, tenant wallet tracker (0084), public leader stats (0085), durable Geyser backfill retry queue (0087). PostgreSQL/live legs NOT_RUN (market_candles_pg + copy_discovery_pg print NOT_RUN); no live provider HTTP round-trip executed (schema verified from official docs only).**
Do not treat this file as evidence of completion.
Source: user message in Arena conversation. Part B is still expected.

Batch 1 (done): migrations 0081–0086, the strict config skeleton in all three
places (`config.rs` / `config.toml.example` / `.env.template`), the
`platform_revenue` tenant repository, and the false-green hygiene fixes
(`FEE_MODE` / `COPY_FEED` template mismatches, every `-- --ignored` invocation,
three live-test target renames, the `regen-open-remaining.py` sum + glued-row
bugs, STATS/markers regeneration).

Verified by actually running: `cargo check -p bot-core` (exit 0),
`cargo test -p bot-core --lib` (739 passed / 0 failed / 0 ignored),
`verify-migration-graph.sh` (86 contiguous), `check-protocol-drift.sh`
(STATIC_OK), `tests/release/stats_current.sh` (93 markers),
`tests/release/test_open_remaining_parser.py` (5 tests).
NOT run: anything PostgreSQL-gated (no server in this sandbox), the other
workspace crates, and every live/funded leg. Full detail and the remaining
batch list: `/home/user/PART-A-PROGRESS.md`.

## Hard rules from the user

1. Amounts are integer units (lamports/raw/micros); f64 only at existing boundary helpers.
2. Tenant tables use RLS like existing migrations; migrations are forward-only, next = 0081.
3. Strict config (`deny_unknown_fields`): every new key must be added to `crates/core/src/config.rs`, `config.toml.example`, and `.env.template` where applicable.
4. Unverified layout/endpoint => refuse, never guess (`layout_verified` pattern); no fabricated data or claims.
5. No `#[ignore]`; live tests are env-gated and print SKIPPED or an attestation line.
6. After API changes regenerate `openapi/*`; run protocol-drift and stats/manifest scripts.
7. For every cited ledger row, read the full row in `GAP-MISSING-FILES.md` first.

## Scope summary

Backend core: revenue engine, open ledger rows, live-proof harnesses, Telegram UX, landing + sniper intelligence, data plane, crypto billing.

Approximate size claimed by user: 170 entries (91 NEW, 79 MOD). This count has not been independently reconciled yet.

## Initial repo checks performed

- HEAD: d9891d6.
- Existing migrations: 0001..0080; 0081 is free.
- Sampled [MOD] target paths exist; sampled [NEW] target paths are absent.
- `cargo`/`rustc`/`rustup` are not installed in this sandbox at intake time.
- Sandbox resources at intake: 2 CPUs, ~1.9 GiB RAM. A full Rust workspace build may be resource-constrained; do not claim tests passed unless actually run.
- `git status` shows 61 pre-existing file-mode-only changes (100755 -> 100644) in scripts/tests, with zero content insertions/deletes (2 further scripts carry both a mode change and content edits from prior batches). Do not mix these into feature edits or claim they are feature changes.
- Full GAP rows cited by Part A were read from `GAP-MISSING-FILES.md`, including the glued row containing `Tenant copy shared-position projection isolation`.

## Important implementation dependencies

- Part A references Part B (`onramp` + `bridge`, `[evm]`, `[perps]`, and config/docs for Parts A+B). Prefer receiving Part B before finalizing shared config/lib.rs/docs/openapi surfaces.
- Live/funded roundtrip tests and evidence generation are owner-run only. Implementation may add env-gated harnesses, but must not execute funded trades or fabricate attestations.
- External provider endpoints/min tips/layouts must be verified from current official docs or recorded fixtures before enabling; otherwise fail closed.

## Suggested execution order after scope confirmation

1. Baseline hygiene/toolchain setup and full path/count reconciliation.
2. Migrations 0081..0086 + strict config skeleton + repository types.
3. Core durability/ledger fixes and their regression tests.
4. Platform fee/revenue posting across copy/sniper/Polymarket/Telegram.
5. Market data, discovery, wallet tracker, leader stats/scoring.
6. Sniper migration/social/risk providers and landing/solana-kit enhancements.
7. Telegram UX/i18n/settings/menus/panel.
8. Server data-plane/SaaS/crypto-billing routes + OpenAPI.
9. Live-proof harnesses (env-gated), scripts, docs, dashboards, gates, manifest/stats regeneration.
10. Final review: no fabricated evidence, no live execution without owner credentials/action.

## Batch 19 delivered (2026-11-26) — Telegram account menus + port extension

Entries closed: **A075, A080, A081, A082, A083, A084, A085, A092, A093** (DONE)
and **A128** (PARTIAL — harness written and compiling, all five tests NOT_RUN
because no PostgreSQL is available here).

New files (12): `port_views.rs`, `wallets.rs`, `menu_state.rs`,
`positions_view.rs`, `orders_menu.rs`, `copy_menu.rs`, `snipe_menu.rs`,
`referral_menu.rs`, `tests/settings_wallets_flow.rs`, `tests/menus_flow.rs`,
`tests/free_text_paste_flow.rs`, `crates/server/tests/telegram_panel_port.rs`.

Modified (10): `lib.rs`, `ux.rs`, `ux_callback.rs`, `menu.rs`, `commands.rs`,
`trade_port.rs`, `panel/mod.rs`, `panel/paste_ca.rs`, `tests/support/mod.rs`,
`locales/{en,bn}.json`.

Contract decisions that later batches must preserve:

- The eleven new `TradeCommandPort` view methods default to
  `PortError::Unavailable`. A deployment that has not wired them must refuse;
  returning an empty list would make a menu claim "no wallets" / "no positions".
- `WalletSummary` must never gain a key-capable field. Balances/caps stay
  integer lamports, referral money stays integer cents, and quantities/prices/
  PnL stay backend-formatted strings.
- Every mutating menu tap stages a `PendingMenuAction` and requires a confirm
  tap. `MenuState::take_pending` is destructive so a replay cannot re-apply.
- Order creation, new-leader follows, cap edits and referral payouts are NOT
  menu buttons; they stay on the consent-gated console / billing surface.
- Free-text paste detection runs after the UX commands and before the console,
  and only for non-command text, so `/buy`, `/confirm`, `/kill` and the consent
  flow keep their exact meaning.

Gates actually run: module-telegram **418/0/0** across 15 targets;
sniper-suite lib **1068/0**; clippy `--all-targets -D warnings` clean for both
crates; fmt clean. No migration added — the next number is still **0089**.
No commit made.

Docs: `docs/TELEGRAM-MENUS.md`, `docs/KNOWN-LIMITATIONS.md` rows 52–54,
`evidence/claim-gate/telegram-menus-batch19-2026-11-26.md`.

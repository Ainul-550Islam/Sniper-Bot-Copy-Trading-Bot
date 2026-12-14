# Batch 6 — Sniper migration watcher, social intake, verified risk providers

Date: 2026-11-26 (Asia/Dhaka). Scope: PART-A-SPEC.md execution order item 6 —
"Sniper migration/social/risk providers". Landing / solana-kit enhancements are
deferred to a later batch (landing carries `layout_verified=false`).

## What was built

| File | Role |
|------|------|
| `crates/module-sniper/src/migration.rs` | Pure bonding-curve→AMM migration state machine (progress / final-stretch / complete → pool watch window / per-mint cooldown). `act_on_migration=false` ⇒ observe-only. Integer percent at the boundary; bounded memory (`MAX_WATCHED=4096`, finished watches evict first). |
| `crates/module-sniper/src/social/extract.rs` | Base58 CA extraction from free text — candidates only, capped (`MAX_CANDIDATES_PER_POST=8`), system/all-zero/all-ones keys dropped. |
| `crates/module-sniper/src/social/mod.rs` | Source gate (`x_feed`/`telegram_channels`, non-empty target, `layout_verified`, `require_all_gates`) + recorded-post intake. Stale/future posts counted, never signals. No live fetch, no built-in endpoint. |
| `crates/module-sniper/src/risk_intel/providers/{rugcheck,goplus,birdeye}.rs` | Schema-verified parsers (injected-parser pattern). |
| `crates/module-sniper/src/risk_intel/providers/mod.rs` | Factory (`build_providers`), explicit refusals, `ExternalRiskGate` (entry decision surface). |
| `crates/module-sniper/src/risk_intel/external.rs` | `HttpJsonProvider::with_client` (timeout + auth headers); parser stays injected. |
| `crates/module-sniper/src/{lib,entry}.rs` | `Sniper.external_risk` built once from startup config; entry step **12b** after local gates. Exit sweeper carries no entry gate. |

## Provider verification (official docs, read 2026-11-26)

Layouts verified from CURRENT official documentation (the hard rule accepts
official docs OR recorded fixtures). **No live provider HTTP round-trip was
executed** — there are no API keys in this sandbox and a live call is not
required to verify a schema. Test fixtures are constructed from the documented
shapes, NOT recorded live responses. An operator must still record a fixture
and flip `layout_verified=true` before enabling a provider in production.

| Provider | Endpoint | Source of truth | Gating rule (fail-closed) |
|----------|----------|-----------------|---------------------------|
| RugCheck | `GET /v1/tokens/{mint}/report/summary` | `api.rugcheck.xyz/swagger/doc.json` (swagger 2.0): `dto.TokenCheckSummary{risks:[Risk{name,level,value,description,score}], score, score_normalised, …}` | ANY non-empty `risks` flags. `score`/`score_normalised`/`level` semantics are UNDOCUMENTED in the swagger ⇒ never used to gate. Empty `risks` is the only clean verdict. |
| GoPlus | `GET /api/v1/solana/token_security?contract_addresses={mint}` | `docs.gopluslabs.io/reference/solanatokensecurityusingget` (Solana OpenAPI): `{code:1, result:{mint:{…}}}` | Active ("1") status on any of 7 authority fields, non-empty `transfer_hook`, `default_account_state="2"`, or `none_transferable="1"` flags. Every field REQUIRED — missing/null ⇒ Err (unknown ≠ safe). Empty `result` ⇒ Err. |
| Birdeye | `GET /defi/token_security?address={mint}` (`X-API-KEY`, `x-chain: solana`) | `data.birdeye.so/docs/data-api/security/get-defi-token-security` (Solana example) | `freezeable`/`nonTransferable`/`transferFeeEnable`/`mutableMetadata` booleans flag. `null`/missing ⇒ Err (the wsOL example shows many nulls). `risk_score`/`top10HolderPercent` are detail-only, never gate (undocumented thresholds; concentration is gated on-chain). EVM-shaped payload (`honeypot`) ⇒ chain-drift Err. |
| DexScreener | — | NOT verified | **No parser ships ⇒ always refused** (`no_verified_parser`), even if an operator flips `layout_verified`. A config boolean cannot conjure a parser. |

Refusal vocabulary (`ProviderRefusal`): `unknown_name`, `empty_base_url`,
`bad_base_url`, `layout_unverified`, `no_verified_parser`, `missing_credential`,
`bad_credential`, `client_build`. With `fail_closed=true` (default), any refused
ENABLED provider is a startup error — an enabled check must not silently vanish.
Birdeye requires a credential env var; a named-but-unset var is a refusal, never
an anonymous call.

## Entry wiring — no bypass

`entry.rs` step 12b runs AFTER `gates::evaluate` (local gates pass first, so a
vendor call never delays an entry the chain itself would refuse):
`Some(false)` passes; `Some(true)` ⇒ `RISK_REJECTED`; `None` (no provider could
answer) ⇒ `EXECUTION_UNAVAILABLE` when `fail_closed`. Social signals and
migration watches reach the SAME pipeline — there is no gate bypass anywhere.
`require_all_gates=false` is refused by config validation AND re-checked by
social intake (`gates_bypass_requested`).

## Executed gates (this batch)

| Gate | Result |
|------|--------|
| `cargo test -p module-sniper --lib` | **255 passed; 0 failed; 0 ignored** (was 209; +46) |
| `cargo test -p bot-core --lib` | **840 passed; 0 failed** |
| `cargo test -p module-copy --lib` | **127 passed; 0 failed** |
| `cargo test -p sniper-suite --lib` | **1022 passed; 0 failed** |
| `cargo clippy -p module-sniper --lib --tests -- -D warnings` | exit 0 |
| `cargo clippy -p bot-core -p module-copy -p sniper-suite --lib --tests -- -D warnings` | exit 0 |
| `cargo check -p sniper-suite --bins` | exit 0 (residual closed — main.rs wiring compiles) |
| `cargo check -p module-sniper --bins` | exit 0 |
| rustfmt (batch-6 files) | clean |
| `scripts/generate-stats.sh` + `sync-doc-stats.py` | 16 keys; 29 markers synced |
| `tests/release/stats_current.sh` | **PASS — 93 markers current** |
| `scripts/verify-migration-graph.sh` | **87 contiguous migrations** |
| `scripts/check-protocol-drift.sh` | **STATIC_OK** |

No new config keys (the `[sniper.migration]`/`[sniper.social]`/`[sniper.risk_intel]`
blocks already existed and are validated), no new migrations, no new HTTP routes
⇒ no OpenAPI regen and no GAP-row change required for this batch.

## NOT_RUN (honest)

- **Live provider HTTP round-trips** — not executed (no keys; schema verified
  from official docs only). Parsers are unit-tested against schema-derived
  fixtures, not recorded live responses.
- **PostgreSQL apply / RLS** for migrations 0083–0087 — NOT_RUN (no PG/docker in
  sandbox); `market_candles_pg` + `copy_discovery_pg` print NOT_RUN.
- **Live feed / multi-replica / funded roundtrips** — NOT_RUN (owner-only).
- **Migration watcher / social intake live wiring** — the state machines and
  intake are pure and unit-tested; a live curve-poll loop and a live X/Telegram
  adapter are NOT wired (they require a verified feed adapter + recorded fixture
  first). `act_on_migration=false` and social `enabled=false` by default.

## Git hygiene

61 pre-existing mode-only diffs intact (zero content change), nothing committed.
Batch-6 additions are untracked: `migration.rs`, `social/`, `risk_intel/providers/`.

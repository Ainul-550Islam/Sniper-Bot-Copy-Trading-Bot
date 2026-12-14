# Environment / Configuration Register — sniper-suite 0.1.0

> Complete inventory. Never include actual values. Reconciled with `config.toml.example`, `.env.template`, `crates/core/src/config.rs`, `crates/server/src/main.rs::seed_secret_env`, `docs/SECRETS-MANAGEMENT-MATRIX.md`.

| Variable | Required | Env | Secret | Source Config | Default Behavior | Failure Behavior |
|---|---|---|---|---|---|---|
| `POSTGRES_APP_URL` | Required when `[database].enabled=true` | `POSTGRES_APP_URL` | Yes (app-role password) | `[database]` `url_env`; login role named by `app_login_role`, automatically granted `bot_app` | RLS app pool, empty tenant context fails closed | Startup refuses enabled legacy/unscoped database config |
| `POSTGRES_SYSTEM_URL` | Required when `[database].enabled=true` | `POSTGRES_SYSTEM_URL` | Yes (system-role password) | `[database]` `system_url_env`; separate login role granted `bot_system` | Identity/control-plane pool only | Startup fails if absent or role cannot be assumed |
| `POSTGRES_DDL_URL` | Required for migration job / `auto_migrate=true` | `POSTGRES_DDL_URL` | Yes (schema-owner password) | `[database]` `migration_url_env`; migrate-only job | Not present in the production app container (`auto_migrate=false`) | Migrations and runtime-role grants fail closed |
| `DATABASE_ENABLED` | Required for Compose / production | `DATABASE_ENABLED` | No | Database env override; set true when PostgreSQL is deployed | Local standalone config may remain disabled | `DATABASE_REQUIRED=true` makes pool failure fatal |
| `DATABASE_URL_ENV` | Required for Compose / production | `DATABASE_URL_ENV` | No | Database env override selecting the app-pool URL variable | Compose uses `POSTGRES_APP_URL` | Startup fails if the configured URL variable is absent |
| `DATABASE_RLS_ENABLED` | Required when database is enabled | `DATABASE_RLS_ENABLED` | No | Database env override; must remain true for tenant isolation | Compose and production enable RLS | Config validation rejects an enabled DB with RLS disabled |
| `DATABASE_REQUIRED` | Required for production | `DATABASE_REQUIRED` | No | Database env override | Compose and production set true | Startup fails rather than silently degrading |
| `DATABASE_AUTO_MIGRATE` | No | `DATABASE_AUTO_MIGRATE` | No | Database env override | Runtime app false; one-shot migration job forces true | Missing DDL credentials fail the migration job |
| `POSTGRES_URL` / `DATABASE_URL` | Test/legacy only | `POSTGRES_URL` / `DATABASE_URL` | Yes | Integration harness or legacy config | Not the runtime app pool in the production template | Not used by RLS runtime config |
| `REDIS_URL` | Optional | `REDIS_URL` | Yes | `[redis]` `url` | No Redis → dedup L1 only | `redis_integration` NOT_RUN |
| `WEBHOOK_SECRET_ENCRYPTION_KEY` | Required for webhook create/delivery | `WEBHOOK_SECRET_ENCRYPTION_KEY` | Yes | SaaS webhook AES-256-GCM envelope | No key → webhook creation and delivery refuse; legacy plaintext rows must be rotated | `webhook_secret_storage_unavailable` / `webhook_secret_unavailable` |
| `MFA_ENCRYPTION_KEY` | Required when MFA is enabled | `MFA_ENCRYPTION_KEY` | Yes | SaaS TOTP AES-256-GCM envelope | No key → TOTP enrollment, verification, and MFA-protected authentication refuse; use a stable base64-encoded 32-byte key | `mfa_encryption_key_missing` / `mfa_secret_unavailable` |
| `RUST_LOG` | No | `RUST_LOG` | No | `[observability]` `log_level` (overridden by RUST_LOG) | `info` via `EnvFilter` | Falls back to `info` if invalid |
| `SOLANA_KEYPAIR` | No (paper) | `SOLANA_KEYPAIR` | Yes (private key JSON) | `secrets.solana_keypair` → env `SOLANA_KEYPAIR` | Ephemeral `Wallet::generate()` (paper only, warn) | `load_wallet` fails if malformed |
| `TELEGRAM_BOT_TOKEN` | No | `TELEGRAM_BOT_TOKEN` (or `telegram.bot_token_env`) | Yes | `secrets.telegram_bot_token` → env | `module-telegram` disabled, log | — |
| `POLYGON_PRIVATE_KEY` / `PRIVATE_KEY_ENV` | No | `module_polymarket::PRIVATE_KEY_ENV` | Yes | `secrets.polygon_private_key` → env | Polymarket disabled if missing | — |
| `STRIPE_API_KEY` / `PADDLE_API_KEY` | External | `STRIPE_API_KEY` etc. | Yes | `billing/provider_config.rs` indirect refs only | `EXTERNAL_REQUIRED` — no live billing | Webhook 401 if wrong |
| `STRIPE_WEBHOOK_SECRET` | External | `WEBHOOK_SECRET` | Yes | `billing_webhook.rs` HMAC | — | Webhook spoof if missing |
| `VAULT_ADDR` / `VAULT_TOKEN` / `KMS_KEY_ID` | External | `VAULT_ADDR` etc. | Yes | `custody/provider_config.rs` `VaultRef` | Fail-closed, startup fails if provider unsupported | No fallback to local |
| `RPC_URL` / `CTF_RPC_URL` | No | `RPC_URL` | No/Yes | `network.rpc_url`, `polymarket.ctf_rpc_url` | Devnet, mock CLOB | Live trading needs funded RPC |
| `API_KEY` / `AUTH_KEYS` | No (loopback) / Yes (non-loopback) | `API_KEY` / `[[auth.keys]]` | Yes | `api.api_key_env`, `auth.keys` | No key + non-loopback → fail closed (`is_loopback`) | `serve_api` bails |
| `POSTGRES_PASSWORD` (compose) | No | `POSTGRES_PASSWORD` | Yes | `docker-compose.yml` | `ci-only` in CI `docker compose config` | — |
| `EXECUTION_MODE` | No | `EXECUTION_MODE` | No | `execution.mode` | `dry_run` (default, safe) | `live` + `allow_live_trading=true` needs funded keys |
| `STAKING_E2E` | No | `STAKING_E2E` | No | test flag | `0` (validator e2e not run) | `cd programs/staking-suite && STAKING_E2E=1 cargo test --test validator_e2e` needs validator (excluded workspace) |
| `POSTGRES_URL` (test) | No | `POSTGRES_URL` | Yes | test harness | `NOT_RUN` if missing | `db_integration` prints NOT_RUN |
| `REDIS_URL` (test) | No | `REDIS_URL` | Yes | test harness | `NOT_RUN` if missing | `redis_integration` prints NOT_RUN |
| `GLOBAL_RISK_ENTRY_RESERVATION_TTL_SECS` | No | `GLOBAL_RISK_ENTRY_RESERVATION_TTL_SECS` | No | `[global_risk]` `entry_reservation_ttl_secs` | 300s: an accepted, unsettled entry holds its aggregate capacity | Validation refuses anything outside 1..=3600; a programmatic out-of-range value is clamped, never treated as 0 |
| `PLATFORM_REVENUE_ENABLED` | No | `PLATFORM_REVENUE_ENABLED` | No | `[platform_revenue]` `enabled` | false: no revenue rows are written | An assessed fee is never revenue; a live row without confirmed-fill / realized-settlement evidence is refused |
| `PLATFORM_REVENUE_POST_PAPER` | No | `PLATFORM_REVENUE_POST_PAPER` | No | `[platform_revenue]` `post_paper` | false | Paper rows are labelled `paper_model` and can never be reported as live money |
| `PLATFORM_REVENUE_CSV_MAX_ROWS` | No | `PLATFORM_REVENUE_CSV_MAX_ROWS` | No | `[platform_revenue]` `csv_max_rows` | 100000 | 0 refuses the operator export instead of streaming unbounded rows |
| `LANDING_ENABLED` | No | `LANDING_ENABLED` | No | `[landing]` `enabled` | false: the existing single-route path | An enabled route without `url` + `layout_verified` is refused at config load |
| `LANDING_PARALLEL_SEND` | No | `LANDING_PARALLEL_SEND` | No | `[landing]` `parallel_send` | true when landing is enabled | Same signed bytes to every healthy route; first ack wins |
| `LANDING_FIRST_ACK_TIMEOUT_MS` | No | `LANDING_FIRST_ACK_TIMEOUT_MS` | No | `[landing]` `first_ack_timeout_ms` | 2000 | No ack inside the window is reported as unconfirmed, never as landed |
| `LANDING_TIP_MODE` | No | `LANDING_TIP_MODE` | No | `[landing.tip]` `mode` | `fixed` | Closed vocabulary `fixed\|percentile`; anything else is refused |
| `LANDING_TIP_FLOOR_LAMPORTS` | No | `LANDING_TIP_FLOOR_LAMPORTS` | No | `[landing.tip]` `floor_lamports` | 0 | Integer lamports; a floor above the ceiling is refused |
| `LANDING_TIP_CEILING_LAMPORTS` | No | `LANDING_TIP_CEILING_LAMPORTS` | No | `[landing.tip]` `ceiling_lamports` | 1000000 | The tip is clamped to this ceiling, never exceeded |
| `LANDING_TIP_PERCENTILE` | No | `LANDING_TIP_PERCENTILE` | No | `[landing.tip]` `percentile` | 50 | Must be 1..100 in `percentile` mode |
| `SHREDSTREAM_ENABLED` | No | `SHREDSTREAM_ENABLED` | No | `[landing.shredstream]` `enabled` | false | Enabling without the `shredstream` cargo feature is refused, not silently ignored |
| `SHREDSTREAM_ENDPOINT` | No | `SHREDSTREAM_ENDPOINT` | No | `[landing.shredstream]` `endpoint` | empty | Enabled with an empty endpoint refuses startup; no endpoint is guessed |
| `SHREDSTREAM_AUTH_TOKEN` | Optional secret | `SHREDSTREAM_AUTH_TOKEN` | Yes | `[landing.shredstream]` `auth_token_env` | empty (proxy without auth) | Never logged; only sent to the configured proxy |
| `MARKET_DATA_CANDLES_ENABLED` | No | `MARKET_DATA_CANDLES_ENABLED` | No | `[market_data]` `candles_enabled` | false | Candle aggregation is off; no public surface is served |
| `MARKET_DATA_TIMEFRAMES` | No | `MARKET_DATA_TIMEFRAMES` | No | `[market_data]` `timeframes` | `1m,5m,1h` | Closed vocabulary `1s\|1m\|5m\|1h`; unknown frames are refused |
| `MARKET_DATA_PERSIST` | No | `MARKET_DATA_PERSIST` | No | `[market_data]` `persist` | false | Requires `candles_enabled`; writes the public `market_candles` table (0083) |
| `MARKET_DATA_RETENTION_DAYS` | No | `MARKET_DATA_RETENTION_DAYS` | No | `[market_data]` `retention_days` | 30 | Bounds the public candle history |
| `MARKET_DATA_TOKEN_META_TTL_SECS` | No | `MARKET_DATA_TOKEN_META_TTL_SECS` | No | `[market_data]` `token_meta_ttl_secs` | 3600 | 0 disables caching; every served metadata row carries its source tag |
| `SNIPER_MIGRATION_ENABLED` | No | `SNIPER_MIGRATION_ENABLED` | No | `[sniper.migration]` `enabled` | false | Migration detection is off |
| `SNIPER_MIGRATION_FINAL_STRETCH_PCT` | No | `SNIPER_MIGRATION_FINAL_STRETCH_PCT` | No | `[sniper.migration]` `final_stretch_pct` | 90 | Must be 1..100 (curve-progress percent, integer) |
| `SNIPER_SOCIAL_ENABLED` | No | `SNIPER_SOCIAL_ENABLED` | No | `[sniper.social]` `enabled` | false | Each source needs `layout_verified`; an unverified source is refused |
| `SNIPER_RISK_INTEL_FAIL_CLOSED` | No | `SNIPER_RISK_INTEL_FAIL_CLOSED` | No | `[sniper.risk_intel]` `fail_closed` | true | An unreachable ENABLED provider refuses the entry; setting false is an explicit operator opt-out |
| `RUGCHECK_API_KEY` / `GOPLUS_API_KEY` / `BIRDEYE_API_KEY` / `DEXSCREENER_API_KEY` | Only when that provider is enabled | same names | Yes | `[sniper.risk_intel.providers]` `api_key_env` | empty (provider stays OFF) | An enabled provider without its credential is refused at config load |
| `X_BEARER_TOKEN` | Only when the X social source is enabled | `X_BEARER_TOKEN` | Yes | `[sniper.social.sources]` `credential_env` | empty | Enabled source without a credential refuses startup |
| `BILLING_CRYPTO_ENABLED` | No | `BILLING_CRYPTO_ENABLED` | No | `[billing.crypto]` `enabled` | false | The crypto adapter is not registered |
| `BILLING_CRYPTO_PAY_TO` | Required when crypto billing is enabled | `BILLING_CRYPTO_PAY_TO` | No (public address) | `[billing.crypto]` `pay_to` | empty | Empty ⇒ the adapter refuses to quote an invoice |
| `BILLING_CRYPTO_ASSET` | No | `BILLING_CRYPTO_ASSET` | No | `[billing.crypto]` `asset` | `USDC` | Closed vocabulary `SOL\|USDC` |
| `BILLING_CRYPTO_ASSET_MINT` | Required for an SPL asset | `BILLING_CRYPTO_ASSET_MINT` | No | `[billing.crypto]` `asset_mint` | empty | Never derived from a symbol; an SPL invoice without an explicit mint is refused |
| `BILLING_CRYPTO_REQUIRED_CONFIRMATIONS` | No | `BILLING_CRYPTO_REQUIRED_CONFIRMATIONS` | No | `[billing.crypto]` `required_confirmations` | 1 | Credit requires this depth; `detected` is never `paid` |
| `BILLING_CRYPTO_RATE_SOURCE` | Required when crypto billing is enabled | `BILLING_CRYPTO_RATE_SOURCE` | No | `[billing.crypto]` `rate_source` | empty | Empty ⇒ refuse to quote: the frozen rate must name its source |

## Config Templates

- `.env.template` — placeholders, never real values, `cp .env.template .env`
- `config.toml.example` — annotated, `[secrets]` inline only via env injection
- `docker-compose.yml` — `POSTGRES_PASSWORD` env, `rust:1.98.1-bookworm`

## Defaults & Failures (from code)

- **No DB + no Redis:** `MemoryClaimStore` (single replica, paper only) + warn `EXACTLY ONE replica`
- **Live on Memory store:** warn `WILL double-execute` if multi-replica
- **No API key + non-loopback bind:** `anyhow::bail` refuses to bind
- **Invalid log filter:** `eprintln` + fallback to `info`
- **Missing wallet:** `Wallet::generate()` ephemeral (paper)

> **Verification:** `grep -R "env::var" crates --include="*.rs" | grep -E "DATABASE_URL|REDIS_URL|SOLANA_KEYPAIR"` etc., `.env.template` vs `config.rs` fields, `bash scripts/verify-delivery.sh` hygiene (no .env committed).

# Live-validation launcher — operator runbook

**Purpose.** One guarded command for a supervised mainnet live validation of
the funded-trading path. It is the *only* sanctioned front door; it does not
replace `scripts/run-live-validation.sh`, it delegates to it.

**Honesty contract (absolute).**

- `--check` and `--probe` never move money and never write evidence.
- Only `scripts/run-live-validation.sh` writes `evidence/live/*.json`, and it
  writes `PASSED` only when the harness exits 0 **and** a real attestation
  (transaction signature / provider reference id) is captured into the file.
- The launcher itself never writes `"status": "PASSED"`, never fabricates or
  echoes an `attestation_ref`, and never sets `LICENSOR_NAME` or any legal
  attestation boolean. `--execute` requires
  `LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised`; refusing
  without it is the designed behavior, not a bug.
- `READY_TO_ATTEMPT` means *credentials are in place* — it is **not** a funded
  live-trading proof, and it never appears as one anywhere in the repo.

## Step-by-step

### 1. Provision infrastructure (owner/operator action)

- Production PostgreSQL ≥ 16 and Redis 7 (see `docs/LIVE-VALIDATION.md` GAP table).
- Solana RPC + WS endpoint (mainnet) with an API key if required.
- A **funded** hot wallet keypair (`solana-keygen new` / import) holding only
  the dust you intend to risk; its path goes in `SOLANA_KEYPAIR`.
- Telegram bot token (`TELEGRAM_BOT_TOKEN`) for the ops alerts path.
- Stripe LIVE key (`STRIPE_API_KEY`, `sk_live_…` / `rk_live_…`) for billing probes.
- Vault (`VAULT_ADDR`) or KMS (`KMS_KEY_ID`) for remote custody probes.
- Optional: full Polymarket CLOB credential set
  (`POLYMARKET_API_KEY/SECRET/PASSPHRASE/PRIVATE_KEY/TOKEN_ID/MAKER/CLOB_URL/EXCHANGE`).

### 2. Export secrets — never paste them into files or logs

```bash
export RPC_URL="https://<your-rpc-host>/?api-key=<key>"   # host may carry a key; the launcher prints only scheme+host
export SOLANA_KEYPAIR="$HOME/.config/sniper-suite/funded-keypair.json"
export TELEGRAM_BOT_TOKEN="<id>:<hash>"
export STRIPE_API_KEY="sk_live_…"       # LIVE prefix required; sk_test_* is flagged INVALID
export VAULT_ADDR="https://<vault-host>"  # or export KMS_KEY_ID="…"
```

Keep these in your shell history-free session (`export ...` or a secrets
manager). The launcher redacts all of them in every output line.

### 3. Readiness check (offline)

```bash
scripts/live-validation-launcher.sh            # same as --check
```

Expected: exit 0 and `launch readiness: READY_TO_ATTEMPT`. Every item prints
`[PRESENT]` / `[MISSING]` / `[INVALID]`; secrets are never printed. The exit
code is driven by the **core** Solana funded path (`RPC_URL` + `SOLANA_KEYPAIR`
structural check: JSON array of 64 bytes). Stripe/Telegram/Vault/Polymarket are
informational — `run-live-validation.sh` gates each category by its own env
vars at execution time.

### 4. Read-only probes (network; nothing is mutated)

```bash
scripts/live-validation-launcher.sh --probe
```

Performs `getHealth` + `getVersion` against `RPC_URL` and `getMe` against
Telegram. Stripe/Vault/KMS are presence+format checked only (no account
calls). A probe success is still **not** evidence of funded trading.

### 5. Supervised execution (real money, real orders)

```bash
export LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised
scripts/live-validation-launcher.sh --execute solana_funded_preflight   # read-only balance+rent probe
scripts/live-validation-launcher.sh --execute latency_report             # funded path latency
scripts/live-validation-launcher.sh --execute pumpfun_buy_sell_roundtrip # dust buy+sell (explicit opt-in env per category)
scripts/live-validation-launcher.sh --execute all                       # everything, per-category gated
```

Each category additionally requires its own switch (e.g.
`LIVE_PUMPFUN=1`, `LIVE_POLYMARKET=1`) and credentials; the runner writes
`evidence/live/<id>.json` with `status: PASSED` only on exit 0 **plus** a
captured attestation. Unattested success is recorded as `FAILED`
(`missing_attestation`), never as evidence.

### 6. Verify and report

```bash
python3 scripts/verify-price-evidence.py | grep B1
```

Only when `B1_live_funded_trading_proof` reports
`funded proof PASSED with attestation>=1` and `INCONSISTENT=0` may anyone
state that funded live evidence exists. Until then, every assurance is
`NOT_RUN` — that is the truthful state, by design.

## Failure semantics

| Output | Meaning | Action |
|---|---|---|
| `NOT_READY (… item(s) need operator action)` | core env missing/invalid | fix, re-check |
| `[INVALID] SOLANA_KEYPAIR` | not a 64-byte JSON array | re-export correct path |
| `[INVALID] STRIPE_API_KEY (test key …)` | test key in env | use LIVE key (info; does not block core) |
| `REFUSED: --execute requires LIVE_VALIDATION_CONFIRM…` | confirmation missing | read the docs; set the exact confirm string |
| `REFUSED: readiness NOT_READY` | core check failed | fix `--check` first |
| Runner `FAILED (missing_attestation)` | harness passed without a tx signature | investigate; never re-run blindly with mainnet money |
| `INCONSISTENT` in `B1` | an evidence file fails integrity | re-run `scripts/run-live-validation.sh`; never hand-edit |

## What this never does

Fabricate valuations, funded-proof claims, audits, or legal transfers; print
secrets; weaken any gate; or mark anything `PASSED` without a captured
attestation. See `docs/LIVE-VALIDATION.md` for the per-category ledger and
`docs/KNOWN-LIMITATIONS.md` for the honest status of every remaining gap.

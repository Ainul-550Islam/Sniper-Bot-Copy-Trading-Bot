#!/usr/bin/env bash
# live-validation-launcher.sh — supervised live-validation readiness + guarded execution.
#
# Companion to scripts/run-live-validation.sh (GAP MAP v2, Part 5). The honesty
# contract is absolute:
#
#   --check (default)   Offline readiness read: verifies the presence and
#                       shape of env credentials and the funded keypair file.
#                       Prints PRESENT / MISSING / INVALID per item — never a
#                       value. Keypair bytes are never printed; the file is
#                       structurally checked (JSON array of 64 bytes) only.
#                       Exit 0 ONLY when every required item is present — that
#                       state means "ready to attempt", NOT "proven".
#   --probe             Adds READ-ONLY network probes: Solana RPC getHealth /
#                       getVersion and Telegram getMe. Never a mutating call.
#                       Stripe and Vault/KMS are presence+format checked only
#                       (no account calls). Requires curl.
#   --execute <id|all>  Double-confirmed live execution. Refuses unless
#                       LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised
#                       is set, then delegates to scripts/run-live-validation.sh,
#                       which itself requires LIVE_<CATEGORY>=1 plus credentials
#                       and writes PASSED only on harness exit 0 AND a captured
#                       attestation (transaction signature / provider id).
#
# The launcher NEVER: writes evidence files itself, writes "PASSED" anywhere,
# fabricates or echoes an attestation_ref, sets LICENSOR_NAME or any legal
# attestation boolean, derives or prints a private key, or weakens any gate.
#
# Usage:
#   scripts/live-validation-launcher.sh                  # --check
#   scripts/live-validation-launcher.sh --check          # same
#   scripts/live-validation-launcher.sh --probe          # check + read-only probes
#   scripts/live-validation-launcher.sh --execute all    # supervised run (double-confirmed)
#   scripts/live-validation-launcher.sh --execute latency_report
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

usage() {
  sed -n '2,30p' "$0"
  exit 2
}

redact() {
  sed -E \
    -e 's/(DATABASE_URL|POSTGRES_URL|REDIS_URL|STRIPE_API_KEY|STRIPE_WEBHOOK_SECRET|PADDLE_API_KEY|PADDLE_WEBHOOK_SECRET|VAULT_TOKEN|VAULT_NAMESPACE|KMS_KEY_ID|KMS_SECRET|HSM_SLOT|HSM_PIN|RPC_URL|GEYSER_URL|DEPLOYMENT_BASE_URL|SOLANA_KEYPAIR|WALLET_PRIVATE_KEY|SEED_PHRASE|MNEMONIC|POLYMARKET_API_KEY|POLYMARKET_SECRET|POLYMARKET_PASSPHRASE|POLYMARKET_PRIVATE_KEY|TELEGRAM_BOT_TOKEN|TELEGRAM_ADMIN_TOKEN|API_KEY)=[^ ]*/\1=<redacted>/g' \
    -e 's/([Bb]earer)[[:space:]]+[A-Za-z0-9._~+\/-]+/\1 <redacted>/g' \
    -e 's/BEGIN PRIVATE KEY/<redacted>/g'
}

fail_count=0
ok_count=0
report() { # report <label> <state> — counted; blocks READY (core path only)
  local label="$1" state="$2"
  case "$state" in
    PRESENT|READY) ok_count=$((ok_count + 1)); printf '  [PRESENT] %s\n' "$label" ;;
    *) fail_count=$((fail_count + 1)); printf '  [%s] %s\n' "$state" "$label" ;;
  esac
}
report_info() { # informational; never blocks READY — per-category gating lives in run-live-validation.sh
  local label="$1" state="$2"
  printf '  [%s] %s (info)\n' "$state" "$label"
}

note() { printf '  [note] %s\n' "$1"; }

require_cmd() { command -v "$1" >/dev/null 2>&1; }

# --- RPC_URL: show only scheme + host, never the full URL (it may embed a key) ---
check_rpc_url() {
  if [ -z "${RPC_URL:-}" ]; then report "RPC_URL" "MISSING"; return; fi
  local detail
  if ! detail="$(python3 - "$RPC_URL" <<'PY'
import sys, urllib.parse
raw = sys.argv[1]
u = urllib.parse.urlsplit(raw)
if u.scheme not in ("http", "https") or not u.hostname:
    sys.exit(1)
print(f"scheme={u.scheme} host={u.hostname}")
PY
)"; then
    report "RPC_URL" "INVALID"; return
  fi
  report "RPC_URL ($detail)" "PRESENT"
}

# --- Funded keypair: structural check only; never prints bytes; tries pubkey derivation read-only ---
check_keypair() {
  if [ -z "${SOLANA_KEYPAIR:-}" ]; then report "SOLANA_KEYPAIR (funded keypair path)" "MISSING"; return; fi
  if [ ! -f "$SOLANA_KEYPAIR" ]; then report "SOLANA_KEYPAIR (file not found)" "INVALID"; return; fi
  if ! python3 - "$SOLANA_KEYPAIR" <<'PY'
import json, sys
p = sys.argv[1]
try:
    arr = json.load(open(p))
    assert isinstance(arr, list) and len(arr) == 64, "length"
    assert all(isinstance(b, int) and 0 <= b <= 255 for b in arr), "range"
except Exception:
    sys.exit(1)
PY
  then
    report "SOLANA_KEYPAIR (64-byte JSON array; bytes not printed)" "INVALID"; return
  fi
  report "SOLANA_KEYPAIR (64-byte JSON array; bytes not printed)" "PRESENT"
  if require_cmd solana-keygen; then
    local pub
    pub="$(solana-keygen pubkey "$SOLANA_KEYPAIR" 2>/dev/null || true)"
    [ -n "$pub" ] && note "funded wallet pubkey: $pub"
  else
    note "solana-keygen not available; pubkey not derived (read-only derivation skipped)"
  fi
}

check_telegram() {
  if [ -z "${TELEGRAM_BOT_TOKEN:-}" ]; then report_info "TELEGRAM_BOT_TOKEN" "MISSING"; return; fi
  case "$TELEGRAM_BOT_TOKEN" in
    *:*) report_info "TELEGRAM_BOT_TOKEN (format <id>:<hash>)" "PRESENT" ;;
    *)   report_info "TELEGRAM_BOT_TOKEN (expected <id>:<hash>)" "INVALID" ;;
  esac
}

check_stripe() {
  if [ -z "${STRIPE_API_KEY:-}" ]; then report_info "STRIPE_API_KEY" "MISSING"; return; fi
  case "$STRIPE_API_KEY" in
    rk_live_*|sk_live_*) report_info "STRIPE_API_KEY (LIVE key format)" "PRESENT" ;;
    rk_test_*|sk_test_*) report_info "STRIPE_API_KEY (test key format — not a live key)" "INVALID" ;;
    *)                   report_info "STRIPE_API_KEY (unrecognised prefix)" "INVALID" ;;
  esac
}

check_custody() {
  if [ -n "${VAULT_ADDR:-}" ]; then report_info "VAULT_ADDR" "PRESENT"; return; fi
  if [ -n "${KMS_KEY_ID:-}" ]; then report_info "KMS_KEY_ID" "PRESENT"; return; fi
  report_info "VAULT_ADDR or KMS_KEY_ID (remote custody)" "MISSING"
}

check_polymarket() {
  local missing=0
  for v in POLYMARKET_API_KEY POLYMARKET_SECRET POLYMARKET_PASSPHRASE POLYMARKET_PRIVATE_KEY POLYMARKET_TOKEN_ID POLYMARKET_MAKER POLYMARKET_CLOB_URL POLYMARKET_EXCHANGE; do
    [ -z "${!v:-}" ] && missing=$((missing + 1))
  done
  if [ "$missing" -eq 0 ]; then report_info "POLYMARKET_* (full CLOB credential set)" "PRESENT";
  else report_info "POLYMARKET_* ($missing of 8 values missing; polymarket_order_roundtrip stays NOT_RUN)" "MISSING"; fi
}

do_check() {
  printf 'live-validation launcher — readiness check (offline)\n'
  printf 'rule: PRESENT means attemptable, NOT proven; only run-live-validation.sh may write PASSED.\n\n'
  printf 'core (Solana funded path):\n'
  check_rpc_url
  check_keypair
  printf 'payments:\n'
  check_stripe
  printf 'ops:\n'
  check_telegram
  check_custody
  check_polymarket
  printf '\n'
  if [ "$fail_count" -eq 0 ]; then
    printf 'launch readiness: READY_TO_ATTEMPT (core Solana funded path: %d/%d present) — NOT a funded live-trading proof.\n' "$ok_count" "$ok_count"
    printf 'optional categories above are informational; run-live-validation.sh gates each per category.\n'
    printf 'next: scripts/live-validation-launcher.sh --probe\n'
    return 0
  fi
  printf 'launch readiness: NOT_READY (%d item(s) need operator action; %d present)\n' "$fail_count" "$ok_count"
  printf 'see docs/LIVE-VALIDATION-LAUNCHER.md — do not proceed with --execute until this prints READY_TO_ATTEMPT.\n'
  return 1
}

do_probe() {
  do_check || true
  printf '\nread-only probes (no mutating calls):\n'
  if require_cmd curl && [ -n "${RPC_URL:-}" ]; then
    local health version
    health="$(curl -sS -m 10 -X POST -H 'Content-Type: application/json' --data '{"jsonrpc":"2.0","id":1,"method":"getHealth"}' "$RPC_URL" 2>&1 | redact || true)"
    version="$(curl -sS -m 10 -X POST -H 'Content-Type: application/json' --data '{"jsonrpc":"2.0","id":1,"method":"getVersion"}' "$RPC_URL" 2>&1 | redact || true)"
    note "RPC getHealth -> $(printf '%s' "$health" | head -c 200)"
    note "RPC getVersion -> $(printf '%s' "$version" | head -c 200)"
  else
    note "curl missing or RPC_URL unset; RPC probe skipped"
  fi
  if require_cmd curl && [ -n "${TELEGRAM_BOT_TOKEN:-}" ]; then
    local me
    me="$(curl -sS -m 10 "https://api.telegram.org/bot${TELEGRAM_BOT_TOKEN}/getMe" 2>&1 | redact || true)"
    case "$me" in
      *'"ok":true'*) note "Telegram getMe -> ok:true (bot token valid)" ;;
      *)             note "Telegram getMe -> $(printf '%s' "$me" | head -c 200)" ;;
    esac
  else
    note "curl missing or TELEGRAM_BOT_TOKEN unset; Telegram probe skipped"
  fi
  note "Stripe/Vault/KMS: presence+format only (no account calls made by the launcher)"
  printf '\nprobe complete — still NOT a funded live-trading proof until --execute records real attestations.\n'
}

do_execute() {
  local target="${1:-all}"
  if [ "${LIVE_VALIDATION_CONFIRM:-}" != "execute-live-validation-supervised" ]; then
    printf 'REFUSED: --execute requires LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised\n' >&2
    printf 'It spends real funds / places real orders under operator supervision.\n' >&2
    printf 'Read docs/LIVE-VALIDATION.md and docs/LIVE-VALIDATION-LAUNCHER.md first.\n' >&2
    exit 3
  fi
  do_check || { printf 'REFUSED: readiness NOT_READY — resolve items above before executing.\n' >&2; exit 4; }
  printf '\nLIVE EXECUTION — supervised, real funds/orders. Target: %s\n' "$target"
  printf 'Delegating to scripts/run-live-validation.sh (writes evidence/live/*.json; PASSED only with captured attestation)…\n\n'
  exec bash "$ROOT/scripts/run-live-validation.sh" "$target"
}

main() {
  local cmd="${1:---check}"
  case "$cmd" in
    --check)   do_check ;;
    --probe)   do_probe ;;
    --execute) shift; do_execute "${1:-all}" ;;
    -h|--help|usage) usage ;;
    *) printf 'unknown argument: %s\n\n' "$cmd" >&2; usage ;;
  esac
}

main "$@"

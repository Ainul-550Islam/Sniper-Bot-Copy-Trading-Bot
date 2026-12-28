#!/usr/bin/env bash
# run-measured-verification.sh — produce a reproducible, self-measured evidence record.
#
# This script NEVER writes a PASSED status without an actual command result.
# Failed or unavailable checks are recorded as NOT_RUN / FAILED with the real
# exit code and log path. Output is tagged SELF_MEASURED: it is operator
# evidence, NOT an external audit, NOT a funded live-trading proof, and NOT a
# valuation of the package.
#
# Usage:
#   ./scripts/run-measured-verification.sh [out_dir]
#
# Default out_dir: evidence/claim-gate/measured-<UTC timestamp>

set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 2

TS="$(date -u +%Y%m%dT%H%M%SZ)"
OUT="${1:-$ROOT/evidence/claim-gate/measured-$TS}"
mkdir -p "$OUT" || exit 2

COMMIT="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
SHALLOW="$(git rev-parse --is-shallow-repository 2>/dev/null || echo unknown)"
RUSTC="$(rustc --version 2>/dev/null || echo NOT_INSTALLED)"
PYTHON="$(python3 --version 2>/dev/null || echo NOT_INSTALLED)"

# Bound cargo steps so an I/O-bound or offline environment cannot hang the run.
CARGO_TEST_TIMEOUT="${CARGO_TEST_TIMEOUT:-600}"
if ! command -v timeout >/dev/null 2>&1; then
    CARGO_TEST_TIMEOUT=""
fi

echo "root=$ROOT"
echo "out=$OUT"
echo "commit=$COMMIT shallow=$SHALLOW"
echo "rustc=$RUSTC python=$PYTHON"
echo "cargo_test_timeout=${CARGO_TEST_TIMEOUT:-unbounded}"

run_bounded() {
    if [ -n "$CARGO_TEST_TIMEOUT" ]; then
        timeout "$CARGO_TEST_TIMEOUT" "$@"
    else
        "$@"
    fi
}

# ------------------------------------------------------------------ step 1
# Repository integrity gate (bash/coreutils only).
set +e
./scripts/verify-delivery.sh > "$OUT/delivery.txt" 2>&1
DELIVERY_EXIT=$?
set -e
DELIVERY_PASS="$(grep -c '^PASS  ' "$OUT/delivery.txt" || true)"
DELIVERY_FAIL="$(grep -c '^FAIL  ' "$OUT/delivery.txt" || true)"
echo "delivery: exit=$DELIVERY_EXIT pass=$DELIVERY_PASS fail=$DELIVERY_FAIL"

# ------------------------------------------------------------------ step 2
# Full measured evidence scorecard (git history, live/external evidence, legal, GitHub API).
set +e
python3 scripts/verify-price-evidence.py \
    --repo "$ROOT" --github --integrity \
    --json-out "$OUT/scorecard.json" > "$OUT/scorecard.txt" 2>&1
SCORECARD_EXIT=$?
set -e
VERIFIED_REQ="$(grep '^VERIFIED REQUIREMENTS:' "$OUT/scorecard.txt" | tail -1 || echo 'VERIFIED REQUIREMENTS: NOT_RUN')"
echo "scorecard: exit=$SCORECARD_EXIT | $VERIFIED_REQ"

# ------------------------------------------------------------------ step 3
# Real test execution: key-hygiene guard unit tests.
GUARD_STATUS="NOT_RUN"
GUARD_SUMMARY="cargo not run"
if [ "$RUSTC" != "NOT_INSTALLED" ]; then
    set +e
    run_bounded cargo test -p sniper-suite --bin sniper-suite key_hygiene_guard \
        > "$OUT/guard-tests.txt" 2>&1
    GUARD_EXIT=$?
    set -e
    if [ "$GUARD_EXIT" -eq 0 ] && grep -q '^test result: ok\.' "$OUT/guard-tests.txt"; then
        GUARD_STATUS="VERIFIED"
        GUARD_SUMMARY="$(grep '^test result: ok\.' "$OUT/guard-tests.txt" | tail -1)"
    elif grep -q '^test result: FAILED\.' "$OUT/guard-tests.txt"; then
        GUARD_STATUS="FAILED"
        GUARD_SUMMARY="$(grep '^test result: FAILED\.' "$OUT/guard-tests.txt" | tail -1)"
    else
        # A timeout or compile-block means the tests were not executed at all.
        GUARD_STATUS="NOT_RUN"
        GUARD_SUMMARY="exit=$GUARD_EXIT; $(tail -2 "$OUT/guard-tests.txt" | tr '\n' ' ')"
    fi
fi
echo "guard-tests: $GUARD_STATUS | $GUARD_SUMMARY"

# ------------------------------------------------------------------ step 4
# Real test execution: bot-core lib suite.
CORE_STATUS="NOT_RUN"
CORE_SUMMARY="cargo not run"
if [ "$RUSTC" != "NOT_INSTALLED" ]; then
    set +e
    run_bounded cargo test -p bot-core --lib > "$OUT/bot-core-tests.txt" 2>&1
    CORE_EXIT=$?
    set -e
    if [ "$CORE_EXIT" -eq 0 ] && grep -q '^test result: ok\.' "$OUT/bot-core-tests.txt"; then
        CORE_STATUS="VERIFIED"
        CORE_SUMMARY="$(grep '^test result: ok\.' "$OUT/bot-core-tests.txt" | tail -1)"
    else
        CORE_STATUS="NOT_RUN"
        CORE_SUMMARY="exit=$CORE_EXIT; $(tail -2 "$OUT/bot-core-tests.txt" | tr '\n' ' ')"
    fi
fi
echo "bot-core-tests: $CORE_STATUS | $CORE_SUMMARY"

# ------------------------------------------------------------------ step 5
# Machine-readable provenance record. Python is used so JSON escaping is exact.
python3 - "$OUT/evidence-record.json" \
    "$COMMIT" "$SHALLOW" "$RUSTC" "$PYTHON" \
    "$DELIVERY_EXIT" "$DELIVERY_PASS" "$DELIVERY_FAIL" \
    "$SCORECARD_EXIT" "$VERIFIED_REQ" \
    "$GUARD_STATUS" "$GUARD_SUMMARY" \
    "$CORE_STATUS" "$CORE_SUMMARY" <<'PY'
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

out = Path(sys.argv[1])
record = {
    "provenance": "SELF_MEASURED",
    "not_an_external_audit": True,
    "not_a_funded_live_trading_proof": True,
    "not_a_valuation": True,
    "measured_at_utc": datetime.now(timezone.utc).isoformat(),
    "commit": sys.argv[2],
    "git_shallow": sys.argv[3],
    "rustc": sys.argv[4],
    "python": sys.argv[5],
    "gates": {
        "delivery_integrity": {
            "exit": int(sys.argv[6]),
            "pass": int(sys.argv[7]),
            "fail": int(sys.argv[8]),
            "status": "VERIFIED" if int(sys.argv[6]) == 0 and int(sys.argv[8]) == 0 else "FAILED",
            "log": "delivery.txt",
        },
        "evidence_scorecard": {
            "exit": int(sys.argv[9]),
            "summary": sys.argv[10],
            "log": "scorecard.txt",
            "json": "scorecard.json",
        },
        "key_hygiene_guard_tests": {
            "status": sys.argv[11],
            "summary": sys.argv[12],
            "log": "guard-tests.txt",
        },
        "bot_core_lib_tests": {
            "status": sys.argv[13],
            "summary": sys.argv[14],
            "log": "bot-core-tests.txt",
        },
    },
}
out.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
print(f"record={out}")
PY

# Fail closed: a buyer must never read this as "all checks green" by default.
if [ "$DELIVERY_EXIT" -ne 0 ] || [ "$SCORECARD_EXIT" -ne 0 ] \
    || [ "$GUARD_STATUS" != "VERIFIED" ] || [ "$CORE_STATUS" != "VERIFIED" ]; then
    echo "RESULT: NOT ALL MEASURED GATES CLOSED (see $OUT/evidence-record.json)"
    exit 1
fi
echo "RESULT: ALL MEASURED GATES CLOSED (self-measured only)"
exit 0

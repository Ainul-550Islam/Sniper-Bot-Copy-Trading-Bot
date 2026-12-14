#!/usr/bin/env python3
"""Audit process-env test isolation (Part A batch 15).

Finds every test that mutates the process environment — directly or through a
helper — and reports which ones do NOT hold a `PROCESS_ENV` guard.

Why this exists: `std::env` is process-wide, so two tests in one binary can
observe each other's writes. Batch 12 hit that as a real `paddle_handles_
missing_url` flake; batch 15 found a second real one in `module-telegram`
(`TELEGRAM_TRADE_SECRET`). See docs/TEST-ENV-ISOLATION.md.

Usage:
    python3 scripts/audit-test-env-guards.py            # report
    python3 scripts/audit-test-env-guards.py --check    # exit 1 on a NEW gap

`--check` compares against ALLOWED below: the tests inspected in batch 15 and
deliberately left unguarded, each with a recorded reason. A test that is neither
guarded nor listed fails the check, so a new env-mutating test cannot slip in
unnoticed. This is a convention check, NOT a proof of absence of races.

Two detection traps this script handles (both were missed by simpler greps):
  * dynamic keys — `set_var(&key, ..)` inside a `with_env` helper;
  * nested `fn` — a helper containing `impl Drop { fn drop }` must not have its
    body truncated at that inner `fn`; brace matching is used instead.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

MUT = re.compile(r"(?:set_var|remove_var)\s*\(")
FN = re.compile(r"\s*(?:pub )?(?:async )?fn (\w+)")
TEST_ATTR = re.compile(r"\s*#\[(tokio::)?test")

# Inspected in batch 15 and deliberately unguarded. Keys are
# "<path relative to repo root>::<test fn>". Do not add an entry without a
# reason: unique-per-test env key, single mutator in the binary, or an
# idempotent `Once` write of a constant.
ALLOWED = {
    "crates/server/tests/intent_reservation_rls_postgres.rs::production_rls_sink_reserves_durably_and_refuses_a_second_attempt":
        "unique per-test env key (SNIPER_RESV_*_{suffix})",
    "crates/server/tests/intent_reservation_rls_postgres.rs::a_proven_non_send_frees_the_durable_claim_through_the_production_sink":
        "unique per-test env key (SNIPER_RESV_*_{suffix})",
    "crates/server/tests/multi_replica_fault_injection.rs::two_replicas_never_both_broadcast_and_a_crashed_owner_fences_out":
        "unique per-test env key (SNIPER_FAULT_*_{suffix})",
    "crates/server/tests/webhook_delivery.rs::dispatcher_dead_letters_rows_that_exhaust_max_attempts":
        "WEBHOOK_SECRET_ENCRYPTION_KEY written once via Once, same constant; fixtures serialize on pg_advisory_lock",
    "crates/server/tests/webhook_delivery.rs::dispatcher_ignores_pending_future_and_exhausted_rows":
        "same idempotent Once write",
    "crates/server/tests/webhook_delivery.rs::a_failed_retry_reschedules_with_backoff_until_exhausted":
        "same idempotent Once write",
    "crates/server/tests/webhook_delivery.rs::concurrent_dispatchers_claim_each_due_attempt_only_once":
        "same idempotent Once write",
    "crates/server/tests/webhook_delivery.rs::plaintext_endpoint_secrets_stay_fail_closed_without_a_send":
        "same idempotent Once write",
    "crates/server/tests/strategy_lifecycle.rs::strategy_lifecycle_and_backtest_reach_a_labelled_result":
        "ALLOW_SYNTHETIC_ENV: single mutator in this binary, no other reader",
    "crates/module-polymarket/src/builder.rs::env_loading_is_optional_and_validated":
        "BUILDER_CODE_ENV: single mutator; other tests parse hex directly",
    "crates/solana-kit/src/signer.rs::build_registry_env_identity_loads_and_missing_env_fails":
        "unique env name built with format! per test, removed afterwards",
    "crates/module-sniper/tests/dataset_replay_determinism.rs::non_utf8_verifier_policy_is_rejected_not_silently_defaulted":
        "ENV_MIN_RECORDS: single mutator, saves/restores previous value",
    "crates/module-sniper/src/risk_intel/providers/mod.rs::verified_providers_build_with_their_endpoints":
        "SNIPER_TEST_BIRDEYE_KEY: test-only name, single mutator",
    "crates/core/src/redis_kv.rs::resolve_url_reads_configured_env_var":
        "TEST_REDIS_URL_RESOLVE: test-only name, single mutator",
    "crates/core/tests/redis_integration.rs::open_helper_connects_from_env":
        "TEST_REDIS_URL_OPEN: test-only name, single mutator, separate binary",
}


def body_end(lines: list[str], start: int) -> int:
    """Index just past the matching close brace of the fn starting at `start`."""
    depth = 0
    seen = False
    for k in range(start, len(lines)):
        for ch in lines[k]:
            if ch == "{":
                depth += 1
                seen = True
            elif ch == "}":
                depth -= 1
                if seen and depth == 0:
                    return k + 1
    return len(lines)


def mutating_helpers(lines: list[str]) -> set[str]:
    """Non-test fns whose body mutates the environment."""
    helpers = set()
    for i, line in enumerate(lines):
        m = FN.match(line)
        if not m:
            continue
        if any("test]" in lines[k] for k in range(max(0, i - 4), i)):
            continue
        end = body_end(lines, i)
        if any(MUT.search(x) for x in lines[i:end]):
            helpers.add(m.group(1))
    return helpers


def scan(root: str = "crates") -> tuple[list[tuple[str, str, bool]], int]:
    findings = []
    total = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in ("target", ".git")]
        for name in sorted(filenames):
            if not name.endswith(".rs"):
                continue
            path = os.path.join(dirpath, name)
            with open(path, encoding="utf-8") as handle:
                lines = handle.read().split("\n")
            if not any(MUT.search(line) for line in lines):
                continue
            helpers = mutating_helpers(lines)
            for i, line in enumerate(lines):
                if not TEST_ATTR.match(line):
                    continue
                sig = None
                for k in range(i + 1, min(i + 6, len(lines))):
                    m = FN.match(lines[k])
                    if m:
                        sig = k
                        test_name = m.group(1)
                        break
                if sig is None:
                    continue
                end = body_end(lines, sig)
                body = "\n".join(lines[sig:end])
                calls_helper = any(
                    re.search(r"\b" + h + r"\s*\(", body) for h in helpers
                )
                if not (MUT.search(body) or calls_helper):
                    continue
                total += 1
                findings.append((path, test_name, "PROCESS_ENV" in body))
    return findings, total


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="exit 1 if a mutator test is neither guarded nor in ALLOWED",
    )
    args = parser.parse_args()

    findings, total = scan()
    guarded = [f for f in findings if f[2]]
    unguarded = [f for f in findings if not f[2]]
    allowed = [f for f in unguarded if f"{f[0]}::{f[1]}" in ALLOWED]
    new_gaps = [f for f in unguarded if f"{f[0]}::{f[1]}" not in ALLOWED]

    print(f"env-mutating tests:        {total}")
    print(f"  guarded (PROCESS_ENV):   {len(guarded)}")
    print(f"  reviewed exceptions:     {len(allowed)}")
    print(f"  NEW unreviewed gaps:     {len(new_gaps)}")
    for path, name, _ in new_gaps:
        print(f"    GAP {path}::{name}")
    stale = set(ALLOWED) - {f"{p}::{n}" for p, n, _ in unguarded}
    for entry in sorted(stale):
        print(f"    NOTE exception no longer applies (guarded or removed): {entry}")

    if args.check:
        if new_gaps:
            print("FAIL: a test mutates the process env without a guard or a recorded reason")
            return 1
        print("OK: every env-mutating test is guarded or carries a recorded reason")
    return 0


if __name__ == "__main__":
    sys.exit(main())

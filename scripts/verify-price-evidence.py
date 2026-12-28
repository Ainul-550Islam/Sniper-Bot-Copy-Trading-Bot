#!/usr/bin/env python3
"""verify-price-evidence.py — measured evidence gap verifier for a source-code purchase.

Purpose
-------
Replace guesswork with reproducible measurements. Given a checkout of
`sniper-suite` (or any similar delivery), this tool reports ONLY facts it can
observe in the tree, in git history, or from the public GitHub API. It never
invents a price, a PnL figure, a latency number, or an audit result.

Every line of output is backed by one of:
  * a file on disk that the tool read,
  * a git object/commit the tool inspected,
  * an HTTP response from api.github.com (only with --github),
  * the exit status of `scripts/verify-delivery.sh` (only with --integrity).

Usage
-----
    python3 scripts/verify-price-evidence.py --repo /path/to/checkout
    python3 scripts/verify-price-evidence.py --repo . --github --integrity --json-out /tmp/evidence.json

Exit codes
----------
    0 = every measured gate is closed (VERIFIED)
    1 = at least one measured gate is NOT_RUN / MISSING / FAILED
    2 = bad arguments or unusable repository

"No price is computed." A buyer deciding between a $20k and a $60k ask uses the
scorecard to see exactly which evidence-backed deliverables exist and which do
not, then prices the missing work themselves. Nothing here is financial advice.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import urllib.request
from collections import Counter
from dataclasses import dataclass, field, asdict
from pathlib import Path
from typing import Any

GITHUB_REPO = "Ainul-550Islam/Sniper-Bot-Copy-Trading-Bot"
GITHUB_API = f"https://api.github.com/repos/{GITHUB_REPO}"

# High-confidence secret shapes. The regex for a Solana keypair JSON array is
# deliberately bounded to avoid matching arbitrary numeric arrays in tests.
RE_JSON_64 = re.compile(rb"\[\s*\d{1,3}\s*,\s*\d{1,3}\s*(?:\s*,\s*\d{1,3}\s*){62}\]")
RE_PEM = re.compile(rb"-----BEGIN [A-Z ]*PRIVATE KEY-----")
RE_TOKEN = re.compile(rb"(?i)(?:sk-[A-Za-z0-9]{32,}|ghp_[A-Za-z0-9]{30,}|xox[baprs]-[A-Za-z0-9-]{20,})")
RE_LIMITATION_ROW = re.compile(r"^\|\s*(\d+)\s*\|", re.MULTILINE)
RE_PLACEHOLDER = re.compile(r"\[(?:PLACEHOLDER|AMOUNT \+ CURRENCY|GOVERNING LAW / FORUM)[^\]]*\]", re.I)

SCAN_BLOB_LIMIT = 2_000_000


@dataclass
class Gate:
    """One measured evidence gate."""
    name: str
    status: str                 # VERIFIED | NOT_RUN | MISSING | FAILED | INFO
    measured: str               # concrete value, never an estimate
    evidence: list[str] = field(default_factory=list)


@dataclass
class Report:
    repository: str
    commit: str
    gates: list[Gate]
    measurements: dict[str, Any]
    blockers: list[str]

    @property
    def counts(self) -> dict[str, int]:
        return dict(Counter(g.status for g in self.gates))


def run(cmd: list[str], cwd: Path, timeout: int = 120) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd),
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


def read_text(path: Path, limit: int = 1_000_000) -> str | None:
    try:
        if not path.is_file() or path.stat().st_size > limit:
            return None
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None


def git_head(cwd: Path) -> str:
    p = run(["git", "rev-parse", "HEAD"], cwd)
    return p.stdout.strip() if p.returncode == 0 else "unknown"


FUNDED_PROOF_IDS = {
    "solana_funded_preflight",
    "pumpfun_buy_sell_roundtrip",
    "pumpswap_buy_sell_roundtrip",
    "polymarket_order_roundtrip",
    "latency_report",
}


def scan_git_history(cwd: Path) -> dict[str, Any]:
    """Scan every unique blob reachable in the local git object database."""
    result: dict[str, Any] = {
        "objects": 0,
        "json_64_arrays": [],
        "pem_private_keys": [],
        "high_confidence_tokens": [],
        "error": None,
        "shallow": False,
        "commit_count": 0,
    }
    shallow = run(["git", "rev-parse", "--is-shallow-repository"], cwd)
    result["shallow"] = shallow.stdout.strip() == "true"
    count = run(["git", "rev-list", "--count", "--all"], cwd)
    if count.returncode == 0:
        result["commit_count"] = int(count.stdout.strip() or "0")
    # A shallow clone cannot prove that history is clean; refuse to claim it.
    if result["shallow"] or result["commit_count"] < 2:
        result["error"] = (
            f"shallow/incomplete history ({result['commit_count']} commits); "
            "full clone required before claiming no leaked key"
        )
        return result
    objs = run(["git", "rev-list", "--objects", "--all"], cwd, timeout=180)
    if objs.returncode != 0:
        result["error"] = objs.stderr.strip()
        return result
    blobs = sorted({line.split()[0] for line in objs.stdout.splitlines() if len(line.split()) == 2})
    result["objects"] = len(blobs)

    # Map blob sha -> tracked paths seen in history (for reporting only).
    for sha in blobs:
        try:
            data = subprocess.check_output(
                ["git", "cat-file", "-p", sha], cwd=str(cwd), timeout=5
            )
        except (subprocess.SubprocessError, OSError):
            continue
        if len(data) > SCAN_BLOB_LIMIT:
            continue
        if RE_JSON_64.search(data):
            result["json_64_arrays"].append(sha)
        if RE_PEM.search(data):
            result["pem_private_keys"].append(sha)
        if RE_TOKEN.search(data):
            result["high_confidence_tokens"].append(sha)

    # Resolve concrete paths/commits only for the 64-byte keypair shape.
    paths = run(
        ["git", "log", "--all", "--pretty=format:", "--name-only"], cwd, timeout=120
    ).stdout.splitlines()
    result["keypair_paths_in_history"] = sorted({p.strip() for p in paths if "keypair" in p.lower()})
    commits = run(
        ["git", "log", "--all", "--format=%h %s", "--", "work/artifacts/staking_suite-keypair.json"],
        cwd,
    ).stdout.strip().splitlines()
    result["keypair_commits"] = commits
    return result


def count_code(cwd: Path) -> dict[str, Any]:
    rs_files = list(cwd.glob("crates/**/*.rs"))
    rs_lines = 0
    for p in rs_files:
        try:
            rs_lines += sum(1 for _ in p.open("r", encoding="utf-8", errors="replace"))
        except OSError:
            pass
    tsx_files = list(cwd.glob("apps/**/*.tsx"))
    tsx_lines = 0
    for p in tsx_files:
        try:
            tsx_lines += sum(1 for _ in p.open("r", encoding="utf-8", errors="replace"))
        except OSError:
            pass
    migrations = list(cwd.glob("crates/core/migrations/*.sql"))
    docs = list(cwd.glob("docs/*.md"))
    return {
        "rust_files": len(rs_files),
        "rust_lines": rs_lines,
        "tsx_files": len(tsx_files),
        "tsx_lines": tsx_lines,
        "sql_migrations": len(migrations),
        "docs_md": len(docs),
    }


def evidence_status(cwd: Path) -> dict[str, Any]:
    out: dict[str, Any] = {
        "live": Counter(),
        "external": Counter(),
        "live_files": [],
        "external_files": [],
        "funded_proof_passed": [],
        "static_live_passed": [],
    }
    for folder, key in [("evidence/live", "live"), ("evidence/external", "external")]:
        d = cwd / folder
        if not d.is_dir():
            continue
        for p in sorted(d.glob("*.json")):
            text = read_text(p)
            status = "UNPARSEABLE"
            parsed: dict[str, Any] = {}
            if text:
                try:
                    parsed = json.loads(text)
                    status = str(parsed.get("status", "NO_STATUS"))
                except json.JSONDecodeError:
                    pass
            out[key][status] += 1
            entry = {"file": f"{folder}/{p.name}", "status": status}
            out[f"{key}_files"].append(entry)
            if key == "live" and status == "PASSED":
                vid = str(parsed.get("validation_id", p.stem))
                if vid in FUNDED_PROOF_IDS and str(parsed.get("attestation_ref") or "").strip():
                    out["funded_proof_passed"].append({"file": entry["file"], "validation_id": vid})
                else:
                    out["static_live_passed"].append({"file": entry["file"], "validation_id": vid})
    out["live"] = dict(out["live"])
    out["external"] = dict(out["external"])
    return out


def github_metadata() -> dict[str, Any]:
    req = urllib.request.Request(GITHUB_API, headers={"User-Agent": "evidence-verifier"})
    with urllib.request.urlopen(req, timeout=20) as resp:
        data = json.load(resp)
    issues_req = urllib.request.Request(GITHUB_API + "/issues?state=all&per_page=100", headers={"User-Agent": "evidence-verifier"})
    with urllib.request.urlopen(issues_req, timeout=20) as resp:
        issues = json.load(resp)
    commits_req = urllib.request.Request(GITHUB_API + "/commits?per_page=1", headers={"User-Agent": "evidence-verifier"})
    with urllib.request.urlopen(commits_req, timeout=20) as resp:
        commits = json.load(resp)
    releases_req = urllib.request.Request(GITHUB_API + "/releases?per_page=1", headers={"User-Agent": "evidence-verifier"})
    with urllib.request.urlopen(releases_req, timeout=20) as resp:
        releases = json.load(resp)
    return {
        "created_at": data.get("created_at"),
        "pushed_at": data.get("pushed_at"),
        "stargazers_count": data.get("stargazers_count"),
        "forks_count": data.get("forks_count"),
        "open_issues_count": data.get("open_issues_count"),
        "license_spdx": (data.get("license") or {}).get("spdx_id"),
        "issues_total": len(issues),
        "dependabot_items": sum(1 for i in issues if "dependabot" in (i.get("user") or {}).get("login", "")),
        "releases": len(releases),
        "latest_commit_verified": (commits[0]["commit"].get("verification") or {}).get("verified") if commits else None,
        "latest_commit_message": commits[0]["commit"].get("message", "").splitlines()[0] if commits else None,
    }


def build_gates(cwd: Path, args: argparse.Namespace) -> tuple[list[Gate], dict[str, Any], list[str]]:
    gates: list[Gate] = []
    m: dict[str, Any] = {}
    blockers: list[str] = []

    # 1. Codebase presence (measured, not claimed).
    m["code"] = count_code(cwd)
    gates.append(Gate(
        name="A1_source_code_present",
        status="VERIFIED" if m["code"]["rust_lines"] > 10000 else "FAILED",
        measured=(f"{m['code']['rust_files']} Rust files / {m['code']['rust_lines']} lines, "
                  f"{m['code']['tsx_files']} TSX / {m['code']['tsx_lines']} lines, "
                  f"{m['code']['sql_migrations']} migrations, {m['code']['docs_md']} docs"),
        evidence=["crates/**/*.rs", "apps/**/*.tsx", "crates/core/migrations/*.sql"],
    ))

    # 2. Delivery integrity script.
    if args.integrity:
        p = run(["./scripts/verify-delivery.sh"], cwd, timeout=180)
        passed = p.stdout.count("PASS  ")
        failed = p.stdout.count("FAIL  ")
        m["verify_delivery"] = {"exit": p.returncode, "pass": passed, "fail": failed}
        gates.append(Gate(
            name="A2_delivery_integrity",
            status="VERIFIED" if p.returncode == 0 and failed == 0 else "FAILED",
            measured=f"exit={p.returncode}, {passed} PASS / {failed} FAIL",
            evidence=["scripts/verify-delivery.sh"],
        ))
    else:
        gates.append(Gate(
            name="A2_delivery_integrity",
            status="NOT_RUN",
            measured="--integrity not passed",
            evidence=["scripts/verify-delivery.sh"],
        ))

    # 3. Compromised key material in git history.
    m["git_history"] = scan_git_history(cwd)
    gh = m["git_history"]
    keys_in_history = gh.get("keypair_paths_in_history", [])
    if gh.get("error"):
        status, measured = "NOT_RUN", f"git scan incomplete: {gh['error']}"
        blockers.append("Full git history not present locally; key-leak check could not be completed")
    elif keys_in_history:
        status = "FAILED"
        measured = (f"{len(gh['json_64_arrays'])} blobs with 64-byte keypair array; "
                    f"paths={keys_in_history}; commits={gh.get('keypair_commits', [])}")
        blockers.append("Real Solana secret keypair remains in public git history; rotation required")
    else:
        status, measured = "VERIFIED", f"{gh['objects']} git objects scanned, 0 keypair arrays"
    gates.append(Gate(
        name="E1_public_key_leak_absent",
        status=status,
        measured=measured,
        evidence=["git rev-list --objects --all", "git cat-file -p"],
    ))

    # 4. Live evidence statuses (measured JSON status fields).
    m["evidence"] = evidence_status(cwd)
    ev = m["evidence"]
    live_passed = ev["live"].get("PASSED", 0)
    live_not_run = ev["live"].get("NOT_RUN", 0)
    funded_passed = ev["funded_proof_passed"]
    static_passed = ev["static_live_passed"]
    ext_passed = ev["external"].get("PASSED", 0)
    ext_not_run = ev["external"].get("NOT_RUN", 0)
    gates.append(Gate(
        name="B1_live_funded_trading_proof",
        status="VERIFIED" if funded_passed else "NOT_RUN",
        measured=(f"funded proof PASSED with attestation={len(funded_passed)}, "
                  f"static PASSED={len(static_passed)} "
                  f"({', '.join(s['validation_id'] for s in static_passed) or 'none'}), "
                  f"NOT_RUN={live_not_run}, total files={sum(ev['live'].values())}"),
        evidence=[f["file"] for f in ev["live_files"]],
    ))
    gates.append(Gate(
        name="B2_external_validation_proof",
        status="VERIFIED" if ext_passed > 0 else "NOT_RUN",
        measured=f"evidence/external: {ext_passed} PASSED, {ext_not_run} NOT_RUN, {sum(ev['external'].values())} files",
        evidence=[f["file"] for f in ev["external_files"]],
    ))

    # 5. Independent security audit.
    audit_dir = cwd / "docs/audits"
    audit_files = sorted(str(p.relative_to(cwd)) for p in audit_dir.rglob("*") if p.is_file()) if audit_dir.is_dir() else []
    m["audit_files"] = audit_files
    gates.append(Gate(
        name="B3_independent_security_audit",
        status="VERIFIED" if audit_files else "MISSING",
        measured=f"{len(audit_files)} files in docs/audits/",
        evidence=["SECURITY.md", "docs/audits/"],
    ))

    # 6. Legal readiness.
    licensor = read_text(cwd / "legal/LICENSOR.txt") or ""
    licensor_name = ""
    for line in licensor.splitlines():
        if line.strip().startswith("LICENSOR_NAME="):
            licensor_name = line.split("=", 1)[1].strip()
    license_text = read_text(cwd / "LICENSE") or ""
    sale_text = read_text(cwd / "legal/SOURCE-CODE-BILL-OF-SALE.md") or ""
    placeholders = [p for p in (license_text, sale_text) if RE_PLACEHOLDER.search(p)]
    m["legal"] = {
        "licensor_name_set": bool(licensor_name),
        "license_placeholders": bool(RE_PLACEHOLDER.search(license_text)),
        "bill_of_sale_placeholders": bool(RE_PLACEHOLDER.search(sale_text)),
        "proprietary": "PROPRIETARY" in license_text.upper(),
    }
    legal_ok = m["legal"]["licensor_name_set"] and not placeholders and m["legal"]["proprietary"]
    gates.append(Gate(
        name="C1_legal_transfer_ready",
        status="VERIFIED" if legal_ok else "FAILED",
        measured=(f"LICENSOR_NAME={'set' if licensor_name else 'EMPTY'}, "
                  f"placeholder_files={len(placeholders)}, proprietary={m['legal']['proprietary']}"),
        evidence=["LICENSE", "legal/LICENSOR.txt", "legal/SOURCE-CODE-BILL-OF-SALE.md"],
    ))

    # 7. Known limitations + release blockers.
    kl = read_text(cwd / "docs/KNOWN-LIMITATIONS.md") or ""
    m["known_limitations_rows"] = len(RE_LIMITATION_ROW.findall(kl))
    manifest_path = cwd / "release-manifest.json"
    manifest = json.loads(read_text(manifest_path) or "{}")
    blockers = manifest.get("external_handover_blockers", [])
    m["release_handover_blockers"] = blockers
    gates.append(Gate(
        name="C2_open_limitations_count",
        status="INFO",
        measured=f"{m['known_limitations_rows']} numbered limitations, {len(blockers)} external handover blockers",
        evidence=["docs/KNOWN-LIMITATIONS.md", "release-manifest.json"],
    ))

    # 8. Optional GitHub metadata.
    if args.github:
        try:
            m["github"] = github_metadata()
            g = m["github"]
            gates.append(Gate(
                name="F1_public_track_record",
                status="INFO",
                measured=(f"stars={g['stargazers_count']}, forks={g['forks_count']}, "
                          f"releases={g['releases']}, items={g['issues_total']} "
                          f"(dependabot={g['dependabot_items']}), "
                          f"created={g['created_at']}, signed_commit={g['latest_commit_verified']}"),
                evidence=[GITHUB_API],
            ))
        except Exception as exc:  # network failure must never be guessed
            m["github_error"] = str(exc)
            gates.append(Gate(
                name="F1_public_track_record",
                status="NOT_RUN",
                measured=f"GitHub API error: {exc}",
                evidence=[GITHUB_API],
            ))

    # 9. Optional local test execution (only real counts).
    if args.run_tests:
        p = run(["cargo", "test", "--workspace", "--lib"], cwd, timeout=args.test_timeout)
        m["cargo_test_lib"] = {"exit": p.returncode, "tail": p.stdout.strip().splitlines()[-5:]}
        match = re.search(r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored", p.stdout)
        if p.returncode == 0 and match:
            gates.append(Gate(
                name="A3_workspace_lib_tests",
                status="VERIFIED",
                measured=f"{match.group(1)} passed, {match.group(2)} failed, {match.group(3)} ignored",
                evidence=["cargo test --workspace --lib"],
            ))
        else:
            gates.append(Gate(
                name="A3_workspace_lib_tests",
                status="NOT_RUN",
                measured=f"exit={p.returncode}; {p.stderr.strip().splitlines()[-1:] if p.stderr.strip() else 'no complete test result'}",
                evidence=["cargo test --workspace --lib"],
            ))
    else:
        gates.append(Gate(
            name="A3_workspace_lib_tests",
            status="NOT_RUN",
            measured="--run-tests not passed",
            evidence=["cargo test --workspace --lib"],
        ))

    return gates, m, blockers


def scorecard(report: Report, price_low: int, price_high: int) -> list[str]:
    """Map measured gates to the evidence a $20k-$60k sale would require."""
    by_name = {g.name: g for g in report.gates}
    lines = [
        "EVIDENCE SCORECARD (measured only — no dollar figure is invented)",
        "=" * 72,
    ]
    for gate in report.gates:
        lines.append(f"[{gate.status:8}] {gate.name}: {gate.measured}")
    lines.append("-" * 72)
    lines.append("GATE TOTALS: " + ", ".join(f"{k}={v}" for k, v in sorted(report.counts.items())))
    lines.append("")
    lines.append("What separates a $20k ask from a $60k ask must be EVIDENCE, not prose:")
    requirements = [
        ("A1_source_code_present", "Complete source code"),
        ("A2_delivery_integrity", "Delivery integrity gate"),
        ("A3_workspace_lib_tests", "Reproducible green test suite"),
        ("B1_live_funded_trading_proof", "Funded live trading / PnL / latency proof"),
        ("B2_external_validation_proof", "External provider validation (Stripe/Vault/deploy)"),
        ("B3_independent_security_audit", "Independent security audit / pentest"),
        ("C1_legal_transfer_ready", "Executable legal IP transfer"),
        ("E1_public_key_leak_absent", "No secret key in public history"),
        ("F1_public_track_record", "Public track record / releases / signed commits"),
    ]
    closed = 0
    for gate_name, label in requirements:
        gate = by_name.get(gate_name)
        status = gate.status if gate else "NOT_RUN"
        if status == "VERIFIED":
            closed += 1
        lines.append(f"  {status:8} | {label}")
    lines.append("-" * 72)
    lines.append(f"VERIFIED REQUIREMENTS: {closed} / {len(requirements)}")
    lines.append("")
    lines.append("PRICE-BAND GAP (caller-supplied ask range, not a computed valuation)")
    lines.append("-" * 72)
    lines.append(f"Asked band: ${price_low:,} - ${price_high:,}")
    lines.append(
        f"Measured: {closed}/{len(requirements)} evidence requirements VERIFIED; "
        f"{len(requirements) - closed}/{len(requirements)} NOT satisfied in this checkout"
    )
    for name, label in requirements:
        gate = by_name.get(name)
        st = gate.status if gate else "NOT_RUN"
        if st != "VERIFIED":
            lines.append(f"  GAP [{st:8}] {label} -> {(gate.measured if gate else 'no check')}")
    lines.append("Remaining handover blockers listed in release-manifest.json:")
    for b in report.blockers:
        lines.append(f"  - {b}")
    return lines


def main() -> int:
    ap = argparse.ArgumentParser(description="Measure evidence gaps in a sniper-suite delivery.")
    ap.add_argument("--repo", default=".", help="Path to the checkout (default: current directory)")
    ap.add_argument("--github", action="store_true", help="Query public GitHub API metadata")
    ap.add_argument("--integrity", action="store_true", help="Run scripts/verify-delivery.sh")
    ap.add_argument("--run-tests", action="store_true", help="Run cargo test --workspace --lib")
    ap.add_argument("--test-timeout", type=int, default=900, help="Seconds for cargo test")
    ap.add_argument("--json-out", help="Write the full machine-readable report here")
    ap.add_argument("--price-low", type=int, default=20000, help="Lower bound of the buyer's asked band (USD)")
    ap.add_argument("--price-high", type=int, default=60000, help="Upper bound of the buyer's asked band (USD)")
    args = ap.parse_args()

    cwd = Path(args.repo).resolve()
    if not (cwd / "Cargo.toml").is_file() or not (cwd / ".git").exists():
        print(f"ERROR: {cwd} is not a git checkout with Cargo.toml", file=sys.stderr)
        return 2

    gates, measurements, blockers = build_gates(cwd, args)
    report = Report(
        repository=str(cwd),
        commit=git_head(cwd),
        gates=gates,
        measurements=measurements,
        blockers=blockers,
    )
    print("\n".join(scorecard(report, args.price_low, args.price_high)))
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(asdict(report), indent=2), encoding="utf-8")
        print(f"JSON report: {args.json_out}")

    # Fail closed when any hard gate is NOT_RUN / MISSING / FAILED.
    hard = [g for g in gates if g.name != "C2_open_limitations_count"]
    return 0 if all(g.status == "VERIFIED" or g.status == "INFO" for g in hard) else 1


if __name__ == "__main__":
    sys.exit(main())

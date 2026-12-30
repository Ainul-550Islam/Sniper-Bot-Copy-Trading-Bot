#!/usr/bin/env python3
"""Machine-checkable legal-transfer readiness verifier (price gate C1).

Honest scope: the tracked legal documents are deliberately templates —
`legal/LICENSOR.txt` is the ONE place the copyright holder's legal name is
set, and the Bill of Sale / IP assignment are per-deal documents counsel must
resolve before signature. No script can know the real owner's name, so this
verifier never invents one. It measures, exactly:

1. identity — `LICENSOR_NAME` set (non-empty, not a template marker);
2. unresolved template markers — file:line enumeration in the transfer-defining
   documents (`LICENSE`, Bill of Sale, IP assignment); advisory enumeration in
   the maintenance terms;
3. execution attestation — `evidence/legal/ip-transfer-execution.json` must be
   schema-valid and complete (executed, counsel-reviewed, signed by both
   parties, real reference, `licensor_name` matching `LICENSOR_NAME` exactly,
   date not in the future).

`ready` is true only when ALL three hold. A name typed into `LICENSOR.txt`
alone can NOT flip this to ready — that was the old gate's weakness.

Exit codes: 0 = ready, 1 = not ready, 2 = self-test failure.
"""

import argparse
import datetime
import json
import re
import sys
from pathlib import Path

RE_UNRESOLVED = re.compile(
    r"\[(?:PLACEHOLDER|AMOUNT \+ CURRENCY|GOVERNING LAW / FORUM)[^\]]*\]", re.I
)
RE_BAD_NAME = re.compile(r"EMPTY|TBD|FIXME|REPLACE_ME|PLACEHOLDER|YOUR NAME|<[^>]{2,40}>", re.I)

TRANSFER_DOCS = [
    "LICENSE",
    "legal/SOURCE-CODE-BILL-OF-SALE.md",
    "legal/IP-ASSIGNMENT-TEMPLATE.md",
]
ADVISORY_DOCS = ["legal/MAINTENANCE-AND-SUPPORT-TERMS.md"]

LICENSOR_FILE = "legal/LICENSOR.txt"
ATTESTATION_FILE = "evidence/legal/ip-transfer-execution.json"

ALLOWED_MODELS = ["license", "assignment"]
FUTURE_DATE_TOLERANCE_SECS = 86_400  # an executed transfer may be dated "today"

REQUIRED_ATTESTATION_KEYS = [
    "transfer_executed",
    "model",
    "bill_of_sale_no",
    "effective_date_utc",
    "signed_by_licensor",
    "signed_by_buyer",
    "counsel_reviewed",
    "licensor_name",
    "transfer_ref",
]


def parse_licensor_name(text):
    """Return (name, reason). Name must be non-empty and template-free."""
    if text is None:
        return None, f"{LICENSOR_FILE} is missing"
    name = None
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("LICENSOR_NAME="):
            name = stripped.split("=", 1)[1].strip()
    if name is None:
        return None, f"{LICENSOR_FILE} has no LICENSOR_NAME= line"
    if not name:
        return None, f"LICENSOR_NAME is empty — the copyright holder's legal name must be set by the owner (legal/OWNER-FILL-CHECKLIST.md)"
    if RE_BAD_NAME.search(name):
        return None, f"LICENSOR_NAME {name!r} looks like a template marker, not a legal name"
    return name, None


def scan_doc(text):
    """Enumerate unresolved template markers as (line, marker) pairs."""
    hits = []
    for match in RE_UNRESOLVED.finditer(text):
        line = text[: match.start()].count("\n") + 1
        snippet = match.group(0)
        if len(snippet) > 80:
            snippet = snippet[:77] + "..."
        hits.append({"line": line, "marker": snippet})
    return hits


def _parse_rfc3339(text):
    try:
        return datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except Exception:
        return None


def validate_attestation(record, now=None):
    """Return a list of problems; empty means the execution record is valid."""
    if now is None:
        now = datetime.datetime.now(datetime.timezone.utc)
    if not isinstance(record, dict):
        return [f"{ATTESTATION_FILE}: root must be a JSON object"]
    problems = []
    missing = [key for key in REQUIRED_ATTESTATION_KEYS if key not in record]
    if missing:
        problems.append(f"{ATTESTATION_FILE}: missing required keys {missing}")
        return problems
    for flag in ("transfer_executed", "signed_by_licensor", "signed_by_buyer", "counsel_reviewed"):
        if not isinstance(record[flag], bool):
            problems.append(f"{ATTESTATION_FILE}: {flag} must be a boolean")
        elif not record[flag]:
            problems.append(f"{ATTESTATION_FILE}: {flag}=false — transfer not executed")
    if record["model"] not in ALLOWED_MODELS:
        problems.append(
            f"{ATTESTATION_FILE}: model must be one of {ALLOWED_MODELS} (counsel must strike the other option in the Bill of Sale)"
        )
    for field in ("bill_of_sale_no", "transfer_ref"):
        if not isinstance(record[field], str) or not record[field].strip():
            problems.append(f"{ATTESTATION_FILE}: {field} must be a non-empty real reference")
    licensor = record.get("licensor_name")
    if not isinstance(licensor, str) or not licensor.strip():
        problems.append(f"{ATTESTATION_FILE}: licensor_name must name the executing party")
    effective = _parse_rfc3339(str(record["effective_date_utc"]))
    if effective is None:
        problems.append(f"{ATTESTATION_FILE}: effective_date_utc must be RFC3339")
    elif effective > now + datetime.timedelta(seconds=FUTURE_DATE_TOLERANCE_SECS):
        problems.append(f"{ATTESTATION_FILE}: effective_date_utc is in the future — cannot be executed")
    return problems


def evaluate(root, now=None):
    """Measure the whole legal state. Returns the gate dict (JSON-able)."""
    root = Path(root)
    pending = []

    licensor_text = None
    if (root / LICENSOR_FILE).is_file():
        licensor_text = (root / LICENSOR_FILE).read_text(errors="replace")
    licensor_name, licensor_problem = parse_licensor_name(licensor_text)
    if licensor_problem:
        pending.append(licensor_problem)

    docs = []
    for rel in TRANSFER_DOCS + ADVISORY_DOCS:
        path = root / rel
        if not path.is_file():
            docs.append({"file": rel, "missing": True, "hits": []})
            if rel in TRANSFER_DOCS:
                pending.append(f"{rel} is missing")
            continue
        text = path.read_text(errors="replace")
        hits = scan_doc(text)
        docs.append({"file": rel, "missing": False, "hits": hits, "bytes": len(text)})
        if rel in TRANSFER_DOCS and hits:
            pending.append(
                f"{rel}: {len(hits)} unresolved template marker(s) at lines "
                + ", ".join(str(hit["line"]) for hit in hits)
                + " — counsel must resolve before signature"
            )

    attestation_problems = []
    attestation_status = "NOT_RUN"
    attestation_path = root / ATTESTATION_FILE
    if not attestation_path.is_file():
        attestation_problems = [f"{ATTESTATION_FILE} is absent — executed transfer not recorded"]
    else:
        try:
            record = json.loads(attestation_path.read_text(errors="replace"))
        except Exception as error:
            record = None
            attestation_problems = [f"{ATTESTATION_FILE}: not valid JSON ({error})"]
        if record is not None:
            attestation_problems = validate_attestation(record, now)
            if not attestation_problems and licensor_name is not None:
                if record["licensor_name"].strip() != licensor_name:
                    attestation_problems.append(
                        f"{ATTESTATION_FILE}: licensor_name {record['licensor_name']!r} does not match LICENSOR_NAME {licensor_name!r}"
                    )
    if attestation_problems:
        pending.extend(attestation_problems)
        attestation_status = "NOT_RUN"
    else:
        attestation_status = "EXECUTED"

    ready = not pending
    return {
        "ready": ready,
        "licensor_name_set": licensor_name is not None,
        "licensor_name_declared": licensor_name,
        "docs": docs,
        "attestation_status": attestation_status,
        "pending": pending,
    }


def self_test():
    """Pure-function unit checks. Raises AssertionError on any failure."""
    ok_name, err = parse_licensor_name("# c\nLICENSOR_NAME=Jane Q. Doe\n")
    assert ok_name == "Jane Q. Doe" and err is None, (ok_name, err)
    empty, err = parse_licensor_name("LICENSOR_NAME=\n")
    assert empty is None and "empty" in err, (empty, err)
    marker, err = parse_licensor_name("LICENSOR_NAME=[PLACEHOLDER]\n")
    assert marker is None and "template marker" in err, (marker, err)
    absent, err = parse_licensor_name("# comments only\n")
    assert absent is None and "no LICENSOR_NAME" in err, (absent, err)

    hits = scan_doc("line1\n[PLACEHOLDERS]\nprice [AMOUNT + CURRENCY] here")
    assert [hit["line"] for hit in hits] == [2, 3], hits
    assert scan_doc("clean text with [x] and [1]") == []

    now = datetime.datetime.now(datetime.timezone.utc)
    good = {
        "transfer_executed": True,
        "model": "assignment",
        "bill_of_sale_no": "BOS-2027-001",
        "effective_date_utc": (now - datetime.timedelta(days=1)).isoformat(),
        "signed_by_licensor": True,
        "signed_by_buyer": True,
        "counsel_reviewed": True,
        "licensor_name": "Jane Q. Doe",
        "transfer_ref": "escrow receipt ER-77",
    }
    assert validate_attestation(good, now) == [], validate_attestation(good, now)
    unexecuted = dict(good, transfer_executed=False)
    assert any("transfer_executed" in p for p in validate_attestation(unexecuted, now))
    future = dict(good, effective_date_utc=(now + datetime.timedelta(days=30)).isoformat())
    assert any("future" in p for p in validate_attestation(future, now))
    bad_model = dict(good, model="handshake")
    assert any("model" in p for p in validate_attestation(bad_model, now))
    bad_date = dict(good, effective_date_utc="tomorrow")
    assert any("RFC3339" in p for p in validate_attestation(bad_date, now))
    assert validate_attestation({"transfer_executed": True}, now)

    print("self-test: all legal-transfer validator units passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=".", help="repository root (default: cwd)")
    parser.add_argument("--json", action="store_true", help="emit JSON instead of text")
    parser.add_argument("--self-test", action="store_true", help="run validator unit checks")
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0

    result = evaluate(args.root)
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print("LEGAL TRANSFER READINESS (measured only — never fabricated)")
        print("=" * 60)
        print(f"LICENSOR_NAME set: {result['licensor_name_set']}"
              + (f" (declared: {result['licensor_name_declared']})" if result["licensor_name_set"] else ""))
        for doc in result["docs"]:
            state = "MISSING" if doc.get("missing") else f"{len(doc['hits'])} marker(s)"
            print(f"  {doc['file']}: {state}")
            for hit in doc["hits"]:
                print(f"    line {hit['line']}: {hit['marker']}")
        print(f"execution attestation: {result['attestation_status']}")
        if result["pending"]:
            print("PENDING (owner/counsel actions):")
            for item in result["pending"]:
                print(f"  - {item}")
        print(f"VERDICT: {'READY' if result['ready'] else 'NOT READY'}")
    return 0 if result["ready"] else 1


if __name__ == "__main__":
    sys.exit(main())

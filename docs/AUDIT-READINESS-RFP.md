# AUDIT-READINESS-RFP — independent security audit / pentest

**Status of this document.** This is a *request-for-proposal and submission
specification*. It is **not** an audit, does not claim one, and no file in
`docs/audits/` exists yet. Until a real auditor's record lands and validates,
gate `B3_independent_security_audit` in `scripts/verify-price-evidence.py`
reports `MISSING` and every marketing surface must keep saying "not audited".

---

## 1. Why the old gate was gamed (and what changed)

The previous verifier rule was: *any file in `docs/audits/` → VERIFIED*. A
template, an example JSON or a marketing note would have flipped the gate.
Hardened on 2026-12-22: each file must now be a machine-checkable JSON audit
summary (schema in §4) — placeholder markers, missing keys, bad timestamps,
inconsistent verdicts and fake digests are rejected, and rejections are
printed in the gate's `measured` line. The Rust mirror
`crates/server/src/ops/audit_readiness_gate.rs` enforces the same schema at
server startup (Warn-only) and is pinned by a `main.rs` fail-closed assert.

## 2. Scope to be quoted by the auditor

Minimum engagement scope (a bid covering less must say so explicitly):

| Area | Paths |
|---|---|
| Money-movement core | `crates/core/src/execution/`, `crates/core/src/accounting/`, `crates/core/src/db/` |
| Server / API plane | `crates/server/src/` (api, saas billing, trading_data_plane, ops) |
| Tenant isolation | RLS context, `tenant/`, `runtime_registry/` fencing/lease |
| Solana program | `programs/staking-suite/` |
| Copy/sniper/polymarket executors | `crates/module-{copy,sniper,polymarket}/src/tenant_executor.rs` |
| Billing & payouts | `crates/core/src/billing/`, `crates/server/src/saas/` (webhooks, payout evidence) |

Out of scope unless contracted: frontend `apps/` (separate web-audit line
item), infrastructure penetration with production credentials, social
engineering.

## 3. Engagement requirements for the bidder

1. Independent firm or individually credentialed researcher with published
   reports or CVE credits; no employment or equity relationship with the
   seller or buyer.
2. Fixed engagement window with start/end dates; report delivered as a
   signed PDF **plus** the JSON summary of §4 (the JSON is what the gates
   read; the PDF is what humans read; `report_sha256` ties them together).
3. Findings table with severity and remediation status; critical/high must be
   `resolved` before any `pass` verdict is accepted.
4. Retest window for remediated findings, priced separately if needed.

## 4. Submission schema (exact, machine-checked)

One JSON file per engagement at `docs/audits/<audit_id>.json` (also drop the
signed PDF at `evidence/audits/<audit_id>.pdf`, per
`evidence/audits/README.md`):

```json
{
  "audit_id": "staking-suite-2027-q1-<firm-slug>",
  "auditor_firm": "Real Auditor OÜ",
  "auditor_contact": "reports@realauditor.example",
  "engagement_start_utc": "2027-01-12T09:00:00Z",
  "engagement_end_utc": "2027-02-20T17:00:00Z",
  "scope": [
    "crates/core/src/execution",
    "crates/server/src",
    "programs/staking-suite"
  ],
  "methodology": "manual review + fuzzing + threat model; CVSS v3.1 scoring",
  "findings": [
    {
      "id": "SA-001",
      "title": "example finding title (real reports list every finding)",
      "severity": "medium",
      "status": "resolved"
    }
  ],
  "verdict": "pass_with_comments",
  "report_sha256": "<64 lowercase hex chars of the signed PDF>",
  "attestation_ref": "engagement letter #EL-2027-0042 / auditor PGP fingerprint"
}
```

Validation rules enforced by both the Python verifier and the Rust gate:
non-empty identity fields; RFC3339 window with `end >= start` and `end` not
in the future; ≥2 scope entries; every finding has `id`, severity in
`{critical, high, medium, low, informational}`, status in `{open, resolved,
accepted_risk}`; verdict in `{pass, pass_with_comments, fail}`; a
`pass`/`pass_with_comments` verdict with open critical/high findings is
rejected; `report_sha256` must be 64 lowercase hex; any placeholder marker
(`TEMPLATE`, `EXAMPLE`, `TODO`, `FIXME`, `REPLACE_ME`, `PLACEHOLDER`,
`<...>` angle-bracket stubs) rejects the whole file.

## 5. Honest-behaviour rules

1. `docs/audits/` stays **empty** until a real record exists. Never commit
   templates, samples or "example" files there — the verifier now prints
   rejections instead of trusting file presence.
2. A `fail` verdict, once real, must be committed as-is; it keeps the record
   VALID (an audit that happened is evidence), but the gate's measured line
   exposes the verdict and unresolved counts, so no sale material may hide it.
3. `evidence/external/` gains a matching entry with the firm's reference id.
4. `scripts/verify-marketing-claims.sh` continues to fail any "audited"
   claim that cannot point at a valid record.

## 6. Acceptance checklist (all must hold)

- [ ] Signed engagement letter with the §3 independence clause
- [ ] `docs/audits/<audit_id>.json` validates against §4
- [ ] `evidence/audits/<audit_id>.pdf` exists and its SHA-256 equals `report_sha256`
- [ ] Critical/high findings `resolved` before `pass` verdicts
- [ ] `python3 scripts/verify-price-evidence.py` prints
      `B3_independent_security_audit = VERIFIED` **with the real verdicts**
- [ ] Server startup preflight shows `independent_security_audit = pass`
      (Warn-only while awaiting, loud on fake/placeholder files)

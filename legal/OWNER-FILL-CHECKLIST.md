# OWNER-FILL-CHECKLIST — legal IP transfer (what ONLY the owner/counsel can do)

**Why this exists.** Gate `C1_legal_transfer_ready` is `FAILED`. Code cannot
fix it: the copyright holder's legal name, the executed sale documents and the
buyer's identity are real-world facts. `scripts/verify-legal-transfer.py`
measures exactly what is pending; this checklist says who does what, in order.
No step may be faked — the attestation record is machine-checked and every
document it references must physically exist.

Measured pending list at any time:

```bash
python3 scripts/verify-legal-transfer.py            # human-readable
python3 scripts/verify-legal-transfer.py --json     # machine-readable
```

---

## Step A — identity (owner, 2 minutes of typing, legally decisive)

1. Open `legal/LICENSOR.txt` and replace the empty value:
   ```
   LICENSOR_NAME=<your exact legal name, or registered entity name>
   ```
   Examples the file itself gives: `LICENSOR_NAME=Jane Q. Doe` or
   `LICENSOR_NAME=Doe Trading (sole proprietorship)`.
2. Use the name exactly as it appears on your government ID / registration
   papers — the Bill of Sale and this name must match character-for-character
   (the verifier enforces the match against the attestation record).
3. Do NOT edit the tracked `LICENSE` copyright line by hand: it intentionally
   says "The Licensor" and `scripts/build-release-package.sh` substitutes the
   name into the packaged copy when `LICENSOR_NAME` is set.

## Step B — counsel review (owner engages counsel; cannot be done in-repo)

1. Hand `legal/SOURCE-CODE-BILL-OF-SALE.md`, `legal/IP-ASSIGNMENT-TEMPLATE.md`,
   `LICENSE` and `legal/MAINTENANCE-AND-SUPPORT-TERMS.md` to a lawyer
   admitted in your jurisdiction. **This document set is a template, not
   legal advice.**
2. Counsel chooses the transfer model — License (Option A) or Assignment
   (Option B) — and strikes the other in §4 of the Bill of Sale.
3. Counsel resolves every bracketed placeholder in the transfer-defining
   documents. The verifier currently enumerates:
   - `legal/SOURCE-CODE-BILL-OF-SALE.md` lines 4, 40
   - `legal/IP-ASSIGNMENT-TEMPLATE.md` line 5
   - `legal/MAINTENANCE-AND-SUPPORT-TERMS.md` lines 5, 70, 96 (advisory;
     resolve when a support contract is actually sold)
   - per-deal fields (`[NUMBER]`, `[DATE]`, `[SELLER...]`, `[BUYER...]`,
     `[AMOUNT]`, `[ADDRESS]`, ...) are filled from the real transaction.
4. The current `C1` placeholder regex flags `[PLACEHOLDERS]` /
   `[AMOUNT + CURRENCY]` / `[GOVERNING LAW / FORUM]` occurrences — including
   the instructional ones in the document headers. When counsel finalises the
   deal copy, those lines disappear naturally; the verifier re-measures.

## Step C — execute the sale (owner + buyer, off-platform)

1. Sign the finalised Bill of Sale (and IP assignment, if Assignment model):
   physical or qualified electronic signature per your jurisdiction.
2. Receive the payment per the executed document; keep the escrow receipt /
   wire reference.
3. Deliver the package: release archive + `SNAPSHOT-MANIFEST.sha256` +
   deployment notes, per the Bill of Sale's delivery clause.

## Step D — record the execution attestation (owner fills the JSON)

Fill `evidence/legal/ip-transfer-execution.json` with the truth:

```json
{
  "transfer_executed": true,
  "model": "assignment",
  "bill_of_sale_no": "BOS-2027-001",
  "effective_date_utc": "2027-03-01T00:00:00Z",
  "signed_by_licensor": true,
  "signed_by_buyer": true,
  "counsel_reviewed": true,
  "licensor_name": "<EXACTLY the LICENSOR_NAME string>",
  "transfer_ref": "escrow receipt ER-2027-77 / wire ref",
  "status": "PASSED"
}
```

Rules enforced by the verifier: `licensor_name` must match `LICENSOR_NAME`
character-for-character; `effective_date_utc` must be RFC3339 and not in the
future; every boolean must really be true; `transfer_ref` must be a real,
non-empty reference. **Never fabricate.**

## Step E — verify

```bash
python3 scripts/verify-legal-transfer.py && echo LEGAL_READY
python3 scripts/verify-price-evidence.py   # C1 flips to VERIFIED only when ready
./scripts/verify-delivery.sh
```

The server startup preflight (`legal_transfer_readiness`, Warn-only) reads the
same documents and attestation, so a half-filled or reverted transfer is loud
at every boot.

---

## Honesty boundary

Until Steps A–D are physically performed, `C1_legal_transfer_ready` stays
`FAILED`, the attestation stays `NOT_RUN`, and no sales material may claim the
IP was transferred. The verifier prints the exact pending items so the next
person knows precisely what remains.

# KEY-ROTATION-RUNBOOK — leaked staking_suite keypair

**Scope.** Commit `3a97f18` of the public remote
(`Ainul-550Islam/Sniper-Bot-Copy-Trading-Bot`) published a real 64-byte Solana
keypair at `work/artifacts/staking_suite-keypair.json`. It was removed from the
tip in `e622faa`, but a documented local history rewrite was never force-pushed,
so every clone of the remote still contains the raw secret. The key must be
treated as **permanently compromised** — even a perfect history purge cannot
un-leak it. Fingerprints (safe, public material — also pinned in
`crates/server/src/ops/key_hygiene_guard.rs`):

* pubkey (base58): `8tpPo8PMU4e8VdsScd3Wnb9w3CEVV8uRvYiSitoWNZbp`
* keypair SHA-256: `30c27eb74bddb0729db1faeb32dd4c72425d641abe1a79932806795b18ba85da`

**Never generate the replacement key on a shared machine, in a container, in
CI, or inside this repository workspace.** Use an air-gapped machine or a
hardware wallet.

---

## Step 1 — generate the replacement keypair offline

On an offline machine with the Solana CLI:

```bash
solana-keygen new --no-bip39-phrase --force \
  --outfile /secure/keys/staking-suite-new-keypair.json
solana-keygen pubkey /secure/keys/staking-suite-new-keypair.json   # record
```

Write the new pubkey down, then move the file to durable offline storage.
The machine that generated it should never touch the internet with the file
still attached.

## Step 2 — move all value off the leaked key

Templates — verify each on devnet first:

```bash
# SOL sweep (leave nothing; rent-exempt remainder included)
solana transfer <NEW_PUBKEY> ALL --from <OLD_KEYPAIR_PATH> --allow-unfunded-recipient

# SPL token accounts: move balances, then re-point and revoke authorities
spl-token transfer <MINT> <AMOUNT> <NEW_PUBKEY> --fund-recipient
spl-token authorize <MINT> owner <NEW_PUBKEY>
spl-token revoke <MINT>          # remove delegate approvals, if any

# Program/staking authorities, if the leaked key held any:
# update upgrade/upgrade-authority to the new key via the deploy tooling.
```

Confirm every balance reads zero on the old key before continuing.

## Step 3 — revoke every authority the leaked key held

Enumerate delegates/approvals (token delegates, program upgrade authorities,
staking vote accounts, multisig members) and revoke or re-point each one to
the new key. Revocation must be **on-chain**; deleting files is not enough.

## Step 4 — purge the public remote history

```bash
git clone --mirror https://github.com/<owner>/Sniper-Bot-Copy-Trading-Bot.git
cd Sniper-Bot-Copy-Trading-Bot.git
git filter-repo --invert-paths --path work/artifacts/staking_suite-keypair.json
git push --force --all
git push --force --tags
```

Then, on GitHub: run the "Removing sensitive data from a repository" checklist
(<https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/removing-sensitive-data-from-a-repository>)
**and open a support ticket asking GitHub to purge cached views and orphaned
commits** of the blob. Note: forks and old clones keep the secret forever.

## Step 5 — attest

Fill `evidence/security/key-rotation.json` with the *truth*:

* `rotated_at_utc` — RFC3339 UTC instant of the completed rotation;
* `funds_transferred: true`, `authorities_revoked: true`;
* `history_purge: "force_pushed_and_support_confirmed"` (only after the
  support ticket confirms cache removal; otherwise keep `force_pushed`);
* `new_pubkey_base58` — the new public key (public material, safe);
* `attestation_ref` — the support ticket id and/or the sweep transaction
  signature. **Never fabricated**;
* `status: "PASSED"` only after every line above is real.

The startup gate (`ops::key_rotation_attestation`) reads this file
(override the path with `KEY_ROTATION_ATTESTATION_PATH`) and stays
**Warn-only** until the attestation is complete — a buyer who never held the
leaked key can always start the server, and the denylist in
`key_hygiene_guard` fails closed on the compromised material forever.

## Step 6 — verify

```bash
./scripts/verify-delivery.sh
cargo test -p server key_rotation   # full toolchain only
# restart the server: the preflight check must show
# leaked_key_rotation = pass only when the attestation is real
```

## Honesty boundary

Until Steps 1–5 are physically performed by the key holder, the leak gate
`E1_public_key_leak_absent` stays `FAILED` in
`scripts/verify-price-evidence.py` and the rotation attestation stays
`NOT_RUN`. No document, changelog or sales material may claim the key was
rotated before this file's attestation is complete.

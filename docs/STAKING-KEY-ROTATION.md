# Staking key rotation

How to rotate every key that controls the staking program (Module 4), what
**cannot** be rotated and why, and what to do in a compromise. Read alongside
[`STAKING.md`](STAKING.md) (economics, accounts, instructions) and
[`STAKING-PROGRAM-ID-VALIDATION.md`](STAKING-PROGRAM-ID-VALIDATION.md).

> **Honest scope.** This is an operator runbook. The two-step admin transfer is
> exercised by the program's validator e2e suite; the Solana CLI upgrade-authority
> rotation is a standard cluster operation, not a staking-program instruction, and
> is **not** exercised in this environment. No rotation has been performed against
> a live cluster here. Commands below are the canonical Solana CLI forms — verify
> against your cluster and toolchain before use.

## 1. Key inventory

| Key / authority | What it controls | Where it lives | Rotatable? |
|---|---|---|---|
| **Admin** | `UpdateParams`, `Pause`/`Unpause`, `TransferAdmin`, `GenesisMint` (once), `CreateTokenMetadata` (once) | `Config.admin` (config PDA) | **Yes** — two-step, on-chain |
| **Program upgrade authority** | Deploying new program code | BPFLoaderUpgradeable `ProgramData` | **Yes** — `solana program set-upgrade-authority` |
| **Program id / deploy keypair** | The program's on-chain identity; every PDA is keyed off it | `target/deploy/staking_suite-keypair.json`, declared in `declare_id!` | **Only before deployment** (see §5) |
| **Mint authority** | Minting reward tokens | **The config PDA** (program-owned) | **No** — by design (see §4) |
| **Freeze authority** | Freezing token accounts | **None** — never set | N/A |
| **Treasury wallet** | Receiving collected deposit fees | `Config.treasury` (set at `Initialize`) | **No on-chain path** (see §6) |
| **Staker wallet** | A staker's own principal + rewards | The staker's own keypair; Stake PDA seeded by staker | The staker rotates their own key; the platform never custodies it |

## 2. Admin rotation (two-step, on-chain)

Control can never be handed to an unowned key: the proposed admin must **sign**
to accept.

1. **Current admin proposes** the new admin pubkey:
   `TransferAdmin { new_admin }` (admin-only). This writes `Config.pending_admin`;
   the current admin keeps control until acceptance.
2. **New admin accepts** by signing `AcceptAdmin`. Only the proposed key can
   accept; on success `Config.admin` becomes the new key and `pending_admin`
   clears.

Safety properties:

* A wrong/typo'd `new_admin` is harmless until that key signs `AcceptAdmin` —
  which it cannot do if nobody controls it. Re-propose to correct.
* Until acceptance, the **old** admin is still authoritative. Do not destroy the
  old key until `AcceptAdmin` is confirmed on-chain.
* Verify afterwards: read the config PDA and confirm `admin == new_admin` and
  `pending_admin` is empty.

Client builders: `staking_suite::instruction::admin_ix` covers `TransferAdmin`
and `AcceptAdmin` (same two-account shape as `Pause`/`Unpause`/`CancelParams`).

## 3. Program upgrade authority rotation

The upgrade authority is a **Solana loader** concept, independent of the staking
program's admin. Rotate it with the CLI:

```bash
# Move upgrade authority to a new key (e.g. a hardware wallet or multisig):
solana program set-upgrade-authority <PROGRAM_ID> \
  --upgrade-authority <CURRENT_AUTHORITY_KEYPAIR> \
  --new-upgrade-authority <NEW_AUTHORITY_PUBKEY>

# Or finalize the program (NO upgrade authority — code becomes immutable):
solana program set-upgrade-authority <PROGRAM_ID> \
  --upgrade-authority <CURRENT_AUTHORITY_KEYPAIR> \
  --final
```

* Prefer a **multisig** (e.g. Squads) as the new upgrade authority for production.
* `--final` is **irreversible**: the program can never be upgraded again. Use it
  only when you intend the deployed code to be permanent.
* This does **not** change `Config.admin`, the mint, or any PDA.

## 4. Mint authority — deliberately NOT rotatable

The mint authority is the **config PDA**, not an external key. There is no
instruction to hand minting to an outside wallet, and **no freeze authority** is
ever set. This is a security feature, not a gap:

* A compromised admin **cannot** mint arbitrary tokens: reward minting is
  performed by the program, clamped to the immutable `max_supply` headroom
  (`max_supply - live_supply`). `max_supply` is final at `Initialize`.
* Token metadata is created **immutable** (`is_mutable = false`); nobody —
  including a compromised admin — can rewrite it.

If you need different minting economics, that is a **new deployment**, not a key
rotation.

## 5. Program id / deploy keypair

The program id is declared once in `programs/staking-suite/src/lib.rs`
(`declare_id!`). Every PDA (config, stake, vault, treasury, metadata) derives from
it. Use `scripts/staking-identity.sh`:

* `verify` — all references agree, and whether the id is still the documented
  pre-deployment placeholder.
* `set-id` — when you generate the **final** program keypair, atomically updates
  the declaration and every buyer-facing document, then re-verifies. Historical
  records and `release-manifest.json` are deliberately **not** rewritten.
* `deploy` — deploys only when the supplied keypair's pubkey equals the declared
  id, the binary matches the source, and (off localhost) the id is no longer the
  placeholder.

**After deployment the program id cannot be rotated** — it *is* the program's
identity, and all PDAs are bound to it. Changing it means a new deployment and a
migration of state. Guard the deploy keypair accordingly; once deployed, the
*upgrade authority* (§3) is what you rotate, not the id.

## 6. Treasury wallet — no on-chain rotation path

`Config.treasury` is fixed at `Initialize`. It is **not** part of `PendingParams`
/ `UpdateParams`, so there is no timelocked instruction to change it. Plan for
this **before** launch:

* Make the treasury a **multisig or hardware-wallet-controlled** ATA from day one,
  so the treasury's *signing* keys can be rotated at the wallet layer without any
  on-chain change to the staking config.
* If the treasury key is compromised: `Pause` (admin) **blocks new deposits**
  immediately. `Unstake`/`Claim` can never be paused, so user funds are never
  frozen. Fees already collected sit in the treasury ATA; their safety depends on
  the treasury wallet's own controls (hence the multisig recommendation).
* There is no admin action that redirects future fees to a new treasury without a
  redeployment. Treat treasury selection as a launch-time decision.

## 7. Staker keys

Each staker controls their own wallet; the Stake PDA is seeded by the staker's
pubkey. The platform **never custodies staker keys**. A staker who rotates their
wallet interacts with their existing position according to the program's owner
guards; the platform cannot move a staker's principal or rewards.

## 8. Compromise response (summary)

| Compromised key | Immediate action | Then |
|---|---|---|
| Admin | `Pause` deposits (if still controlled) | Two-step `TransferAdmin`→`AcceptAdmin` to a clean key (§2) |
| Upgrade authority | — | `set-upgrade-authority` to a clean multisig, or `--final` (§3) |
| Treasury | `Pause` deposits | Rely on treasury wallet's own key rotation; assess collected fees (§6) |
| Deploy keypair (pre-deploy) | Discard, regenerate | `staking-identity.sh set-id` with the new keypair (§5) |
| Staker wallet | The staker's own incident | Platform cannot and does not intervene (§7) |

## 9. Verification status (honest)

* **Exercised:** the two-step admin transfer (propose → accept, wrong-key
  refusal) is covered by the staking validator e2e suite (`STAKING_E2E=1`,
  Agave 2.1.21). See `STAKING.md` §Testing status.
* **Not exercised here:** live upgrade-authority rotation, `--final`
  finalization, and any mainnet rotation. These are operator CLI operations; run
  them against a devnet/staging cluster first and verify the resulting on-chain
  authority before touching production.
* No key material is stored in this repository. The gitleaks policy
  (`.gitleaks.toml`, batch-10 rules `solana-keypair-json-array` and
  `funded-keypair-env-assignment`) fails the scan if a funded keypair is ever
  committed.

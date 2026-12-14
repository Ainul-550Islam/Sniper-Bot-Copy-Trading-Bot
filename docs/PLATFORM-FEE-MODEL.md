# Platform fee model

How the platform charges for trading activity, and — more importantly — how a
*charged* fee becomes *recognized revenue*. This document describes the model
as implemented in the code; it is not a pricing sheet and not a forecast.

> **The one rule that everything else serves: an assessed fee is not revenue.**
> A fee instruction in a transaction, a Jupiter quote with a fee account, or a
> builder field on an order all mean *"we asked for a fee."* Revenue exists only
> when a confirmed fill or a realized settlement proves the economics, and it is
> recognized **exactly once** per `(organization, intent, surface)`.

## 1. Configuration (`PlatformFeeConfig`, `crates/core/src/config.rs`)

| Field | Meaning |
|---|---|
| `vault` | Fee vault, base58. **Empty = on-chain fee collection disabled.** There is no default vault: it is operator-specific and must never ship with a value that could receive funds by accident. |
| `jupiter_fee_account` | An initialized **WSOL token account** for Jupiter-route fees. Separate from the native-SOL system-account `vault` used by direct transfers. |
| `bps` | Fee in basis points of swap notional. `100` = 1%. |
| `min_fee_lamports` | Dust guard: fees below this are skipped, because collecting them would cost more in rent/egress than they are worth. |

## 2. Assessment math (`compute_fee`, `crates/solana-kit/src/fee_transfer.rs`)

```
fee = (notional_lamports * bps) / 10_000      # HALF-UP rounding
```

* The multiplication is done in `u128`, so a notional of `u64::MAX` lamports
  cannot overflow.
* **HALF-UP**: if `remainder * 2 >= 10_000`, round up by one lamport.
* Outcome is one of:
  * `Disabled` — `vault` empty **or** `bps == 0`. No fee, no instruction.
  * `Dust` — computed fee is `0` or below `min_fee_lamports`. No fee.
  * `Charged` — a fee instruction is prepared.

### Fail-closed guards (`crates/module-copy/src/platform_fee.rs`)

* **Self-transfer refused.** A System Program transfer from an account to itself
  cannot establish revenue. If `vault == payer`, the route is rejected *before
  broadcast* (`copy.platform_fee.assessed … status=rejected_self_transfer`),
  rather than later treating the no-op as a collected fee.
* **Invalid vault fails closed.** A `Charged` decision with no buildable
  instruction is rejected (`status=rejected_invalid_vault`); the fee is never
  silently omitted while still being claimed.

## 3. Two fee legs

* **Direct route** — a native SOL System Program transfer to `vault`.
* **Jupiter route** — a fee taken into the `jupiter_fee_account` WSOL token
  account.

Both are *instructions*. Preparing them is **not** proof that a transaction
landed.

## 4. Freeze the policy at intent time (migration 0077)

`freeze_direct_fee_policy` (`crates/module-copy/src/platform_fee.rs`, snapshot
store `crates/core/src/trading_repository/fee_policy_snapshot.rs`) records the
**intent-time rate before broadcast**. Consequences:

* The caller **never supplies the fee** — it supplies the *notional*. The fee is
  recomputed from the policy frozen at intent time.
* A later config change, a different plan, or an inflated argument **cannot
  restate history or inflate revenue**.

## 5. Recognize revenue only on proof (migration 0081, `crates/core/src/billing/revenue.rs`)

After the fee leg is **verified**, the platform side is recognized through
`bot_core::billing::revenue`, once per `(org, intent, surface)`. Three properties
a caller cannot bypass:

1. **The caller never supplies the fee** (see §4) — recomputed from the frozen
   policy.
2. **Live revenue needs proof.** `RevenueEvidence::PaperModel` is refused for a
   live intent. A paper row is written only when the operator explicitly enabled
   `platform_revenue.post_paper` (default **false**, `PlatformRevenueConfig`).
   Paper revenue is never labelled live.
3. **No silent success.** Every path returns an explicit outcome — `posted`,
   `replayed`, `skipped` (with reason), or `refused` (with reason) — each metered
   and audited. "Nothing happened" is never reported as "posted".

Fee surfaces (`FeeSurface`, `crates/core/src/billing/platform_fee.rs`):
`Sniper`, `Copy`, `TelegramSwap`, `Polymarket`. Amounts are carried in micro-units
(`lamports_to_micros`) so the ledger never loses precision to floating point.

## 6. Operator read of realized revenue (`crates/server/src/saas/platform_revenue.rs`)

A platform-scope operator asking *"what did this tenant actually pay us, proven
by a confirmed fill or realized settlement?"* — **not** a projection of assessed
fees, a forecast, or a payout instruction. Enforced rules:

* **Operator only.** A tenant session is refused (`operator_only`); revenue is
  the operator's book, not a tenant-visible number.
* **Explicit tenant.** The organization is required; there is no "all tenants"
  aggregate that could leak one tenant's economics into another's view.
* **Paper is labelled.** `mode` is required, so a paper model can never be read
  as live money by omission.
* **Bounded export.** `csv_max_rows = 0` refuses the export outright; a requested
  limit above the ceiling is clamped, and the response says what was clamped.
* **CSV is escaped and defanged.** Fields are quoted, and a value that would
  start a spreadsheet formula is prefixed, so an intent id or reference cannot
  execute in Excel.

## 7. What this model deliberately does NOT do

* It does not collect money by preparing an instruction.
* It does not turn an assessed fee into revenue.
* It does not let a config change restate a past intent's fee.
* It does not label paper revenue as live.
* It does not expose one tenant's revenue to another tenant.

## 8. Verification status (honest)

* Host unit tests cover the assessment math (HALF-UP, overflow saturation, dust
  and disabled guards), the self-transfer / invalid-vault refusals, the
  freeze-then-recompute path, and the once-per-`(org,intent,surface)` recognition
  with paper/live evidence rules. See `crates/module-copy/tests/copy_platform_fee.rs`
  and the `bot_core::billing::revenue` tests.
* The operator revenue read is covered by the SaaS route tests.
* **No live mainnet fee collection or settlement has been exercised in this
  environment.** Any live revenue figure requires a confirmed fill / realized
  settlement and a PASSED live-validation run; none is claimed here.

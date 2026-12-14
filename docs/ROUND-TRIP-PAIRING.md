# Round-trip pairing + why `copy_events` is not the source (Part A batch 13)

Batch 12 added `DiscoveryRefresh` with a `RoundTripSource` seam and no
implementation, because the scorer consumes **closed round trips** and nothing
produced them. Batch 13 adds the missing **pure** step and records, explicitly,
the shortcut that was considered and refused.

```text
observed legs (integer)  --pair()-->  RoundTrip  --score_all-->  leader_stats  -->  discovery API
        ^ observer still OPEN            ^ batch 13            ^ batch 5/12        ^ batch 11
```

## 1. `module_copy::discovery::round_trips::pair`

Input: `Leg { leader, mint, quote_asset, side, base_raw, quote_micros, ts,
counterparty, leg_id }`. Output: `PairReport { trips, refused, open_lots,
open_base_raw, open_cost_micros }`.

Rules enforced in the module, not left to the caller:

| Rule | Behaviour |
|---|---|
| Integer only | raw base units + quote **micros**; no `f64` anywhere in the path |
| No invented entry | a sell not covered by observed open inventory is refused **whole** (`sell_without_inventory`); inventory is left untouched, never partially applied |
| FIFO cost basis | oldest lot first; `hold_secs` measured from the oldest lot the sell consumed |
| Exact conservation | partial allocation is `lot_cost × taken / lot_base` in i128, floored, with the residual cost left on the lot. Only the sold units' cost basis is charged ⇒ `Σ realized − remaining_cost == Σ proceeds − Σ buy_cost`, reducing to `Σ realized == Σ proceeds − Σ buy_cost` when inventory closes |
| One trip per closing leg | `realized = proceeds − allocated_cost`; may be negative |
| Re-delivery is not inventory | duplicate `leg_id` ⇒ `duplicate_leg` refusal |
| Books never mix | keyed by `(leader, mint, quote_asset)`; a sell cannot borrow another book's inventory |
| Deterministic | legs ordered by `(ts, leg_id)`, so delivery order cannot change the result |
| Open inventory is not a result | unsold lots are counted and reported, never emitted with an unrealized number |
| Wash inputs preserved | the sell's `counterparty` travels into the trip so the scorer can still see a self-transfer |

Refusal reasons: `empty_leader`, `empty_mint`, `empty_quote_asset`,
`empty_leg_id`, `non_positive_base`, `negative_quote`, `duplicate_leg`,
`sell_without_inventory`. Every refusal carries the leg id and leader — nothing
is silently dropped.

The caller (a future observer) is responsible for supplying legs whose
`quote_micros` already include fees, and for deciding which quote assets it
supports. This module never fetches, never prices, and never moves money.

## 2. Decision record — `copy_events` was considered and refused

The obvious-looking shortcut was to implement `RoundTripSource` over the
existing durable ledger `copy_events` (migration 0013). **It was not taken**, for
two independent reasons that are properties of the schema, not of effort:

1. **It cannot support exact integer PnL.** `copy_events.token_amount` and
   `copy_events.sol_amount` are `double precision`, mirroring
   `LeaderTradeEvent`'s `f64` "UI units, best effort" fields. Realized PnL for a
   public scorecard must be integer quote micros; deriving it from floats would
   be float→money math, which this codebase forbids everywhere else.
2. **It is tenant-scoped, `leader_stats` is PUBLIC.** `copy_events` gained
   `organization_id` in migration 0023. One organization's observation set
   reflects *which wallets it tracks and what its feed saw*. Republishing
   derived scorecards from it into the public table would leak a tenant's
   tracking activity across organizations. A public track record needs a public
   observation policy, not a silent lift from one tenant's rows.

### Prerequisites before a ledger-backed observer may exist

* A migration adding **integer** leg columns (raw base quantity, quote micros,
  decimals, fee micros) to the observed-trade ledger, populated by the feed at
  observation time — not back-filled by converting the old floats.
* An explicit **publication decision**: either a public, org-neutral observation
  ledger, or a documented rule that only org-neutral observations may be
  scored into `leader_stats`.
* A chain/venue decoder whose layout is verified (the standing rule: an
  unverified layout or endpoint is refused, not guessed).

Until those exist, `DiscoveryRefresh` correctly reports `no_source` and writes
nothing, and `pair` is ready and proven for whichever source lands.

## 3. Gate determinism fix in the same batch

Batch 12 observed a real pre-existing flake: `paddle_handles_missing_url` failed
once in a full run because the process-global `LIVE_BILLING` flag was set by a
concurrent test. Batch 13 closes it:

* One test-only lock, `crate::test_env::LIVE_BILLING` (a `tokio::sync::Mutex`),
  declared in **both** crate roots (lib and bin) because the billing/ops modules
  compile into each; each test binary is its own process, which is exactly the
  scope of the environment being guarded.
* **21 tests** across `billing/stripe_adapter.rs` (10),
  `billing/paddle_adapter.rs` (9), `saas/billing.rs` (1) and
  `ops/network_policy.rs` (1) now hold that lock for their **whole body** —
  async via `.lock().await`, the one sync canary via `blocking_lock()`.
* This is stronger than the older `custody::test_support::ENV_LOCK` precedent,
  which only covers the mutation, not the test body. A tokio mutex is used so an
  async guard may be held across `.await` without tripping
  `clippy::await_holding_lock`.
* Tests that only use `LiveBillingConfig::stub(...)` (the live-provider contract
  unit tests) read no environment and are deliberately left untouched.

## 4. Verification status (honest)

* `round_trips` unit tests cover: exact single trip, negative PnL, FIFO across
  lots, **indivisible partial sells conserving value**, residual cost on open
  inventory, sell-without-inventory refused whole, oversized sell not consuming
  the lot, all six validation refusals, duplicate leg, book isolation,
  delivery-order independence, self-transfer counterparty, close-time ordering,
  empty input.
* The guard change is test-only; no production behaviour is altered.
* **NOT_RUN / still open:** any real PostgreSQL run, any chain observation, the
  observer itself, and therefore any actual filling of `leader_stats`. No live
  billing call is made or claimed by the guarded tests — they assert the
  opposite (live paths refuse without explicit opt-in).

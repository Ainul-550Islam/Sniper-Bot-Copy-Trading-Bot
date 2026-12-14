# Batch 27 — a tenant-executed copy fill reaches the acting organization's own accounting history

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the first of the two residuals Batch 26 recorded for
`crates/module-copy/src/tenant_executor.rs`: *"a test asserting a tenant-executed
copy fill reaches the accounting ledger under the right organization."*
Investigating that residual found a real defect, not just a missing test.

---

## 1. The defect

The copy engine books a mirrored fill **once**:

* `mirror.rs` builds the `Trade`, calls `state.record_trade(...)` (the
  deployment-scoped operational book) and submits one typed
  `AccountingEvent` through `state.submit_ledger_event(...)`;
* `AccountingRepo::record_event` binds
  `organization_id = public.deployment_organization_id()` — the global ledger is
  deployment-scoped by design (migration 0033 keeps `ledger_events` tenant-local
  in *identity*, but the legacy writer is the deployment organization);
* the tenant copy executor projected its mirror **outcomes** (`copy_events`) and
  its **positions** (`positions`) through `TenantCopySink`, and nothing else.

So for a tenant copy execution, `trades` — the acting organization's own fill
history, described in `trading_repository/positions/trades.rs` as *"the
authoritative execution data PnL reconstruction replays"* — stayed **empty**,
while that tenant's `positions` rows carried `realized_pnl_quote`. Nothing
failed, nothing logged: the accounting was simply absent. The per-tenant reads
that expose it (`GET .../trades`, `list_for_position`, `list_between` volume/fee
reporting) had nothing to return.

Polymarket already had the missing door (`TenantPolySink::record_fill` →
`poly_fills`). Copy did not.

**Why the fix is an attribution, not a second booking.** The engine still books
the fill exactly once in the operational book and the global ledger. The new
row is the *tenant's own history* of that same fill — same id, same figures —
written through the organization-bound repository. No PnL is recomputed and no
second `AccountingEvent` is emitted, so the double-counting hazard Batch 26
flagged is not introduced.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/module-copy/src/tenant_executor.rs` | `TenantCopySink` gains a **required** `record_fill(context, trade)`; `OwnedPositions` becomes `OwnedBook` (positions + mirror signatures + a bounded FIFO of already-booked trade ids); the projection pump handles `AppEvent::Fill`; a post-mirror pass books the fill synchronously; an unbookable fill fails closed |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `RepoCopySink` carries `TenantTradeRepo` and implements `record_fill` (scope check → `tenant_trade_from_core` → `append`); `build_copy` wires it; new mapper `tenant_trade_from_core` refuses non-finite money and out-of-range integers |
| `crates/server/tests/global_risk_reservation_renewal_pg.rs` | doc §3 corrected: it still said *"There is no renewal RPC"*, which Batch 25 made false |

### Ownership: how a fill is attributed

`Position` and `Trade` carry no organization column, and a position-bearing
`AppState` may be shared by two tenants' executors — the hazard Batch 26 closed
for positions applies verbatim to fills. A fill is offered to this tenant's sink
only when:

1. it names a position **this executor opened** (the exit path — including the
   background sweeper, which never goes through `process_trade`), **or**
2. it carries the signature of **this executor's own mirror** (the entry path).

Rule 2 is necessary because of ordering: `record_trade` publishes the fill
**before** the mirror creates the position and before `process_trade` claims
ownership. An event-pump-only projection therefore sees the entry fill while it
is still unowned and drops it — which is why the fix also books synchronously
after the mirror returns. Both paths share one bounded dedup set, so the double
`Fill` publish (`record_trade` + `mirror.rs`) and a lagged-stream replay do not
produce repeated writes; the repository is idempotent regardless.

The synchronous pass runs only for the terminal fill stages (`Filled`,
`ExitMirrored`): scanning the shared trade window (default 1,000 rows) for every
refused or duplicate leader event would clone the whole book on the hot path for
nothing. Older fills are re-offered by the pump's startup and lag passes. The
inverted witnesses were re-run against this final shape.

### Fail-closed behaviour

* a sink that refuses the fill ⇒ `record_error`, `set_running(Copy, false, true)`
  and the event's terminal outcome carries `tenant fill accounting: …`. Money
  that already moved is never undone, but a tenant whose own book is incomplete
  does not keep trading as if it were whole;
* a `Filled` outcome whose trade row is absent from the shared window ⇒ the same
  failure (`tenant copy fill is absent from the shared trade book`);
* a failed fill is **not** marked projected, so a fresh process offers it again;
* `record_fill` has **no default implementation**: a sink cannot silently drop
  tenant accounting by forgetting to implement it.

## 3. Regression suites (new)

### `crates/module-copy/tests/tenant_fill_accounting.rs` — 5 tests, hermetic

Real issued tenant contexts, real funding wallets, the real staged pipeline
against the scripted mock node, a tenant-capable risk oracle (so the risk gates
stay active rather than being bypassed):

1. `a_tenants_own_mirror_fill_is_booked_into_its_own_accounting` — one mirror ⇒
   exactly one offered row, offered **for the bound organization**, with the
   engine's own figures, **synchronously** (no settle/wait: this is what proves
   the ordering fix);
2. `a_fill_booked_by_another_tenant_is_never_offered_to_this_tenants_sink` — two
   tenants on ONE `AppState`; each sink sees only its own signature, and the
   shared book demonstrably holds both fills;
3. `a_background_exit_fill_of_an_owned_position_is_booked_once` — the exit trade
   is attributed through the owned position, and re-publishing the same trade
   adds nothing;
4. `a_fill_this_executor_does_not_own_is_offered_to_nobody` — a foreign copy fill
   and another module's fill are both refused;
5. `a_fill_the_sink_refuses_stops_the_module_and_fails_the_outcome` — the module
   is stopped, `last_error` names the accounting failure, the outcome is not a
   clean fill.

### `crates/server/tests/copy_tenant_fill_accounting_pg.rs` — 4 tests, real PostgreSQL

1. `a_tenant_executed_copy_fill_lands_in_the_acting_tenants_trade_history` —
   **end to end**: a live runtime row + active signer binding + a
   `TenantModuleFactory`-built copy engine (the object production builds, with
   the sink the factory installs and the default live fence) runs a real mirror
   against the mock node; the fill appears in tenant A's `trades` with the
   mirror's signature and the engine's figures, tenant B sees nothing, the
   position and copy-event rows are still written, a replayed leader event is
   deduped, and a direct re-append is idempotent;
2. `a_fill_naming_a_position_the_tenant_does_not_own_books_nothing`;
3. `a_trade_id_another_organization_owns_is_never_overwritten` — `trades.id` is a
   GLOBAL primary key: the conflict branch must not overwrite tenant B's
   figures;
4. `a_sink_built_for_another_tenant_refuses_the_fill_before_the_database`.

Plus one unit test in the factory:
`tenant_fill_projection_preserves_the_engines_figures_and_rejects_non_finite_money`
(NaN/±inf price and `u64::MAX` slippage refused).

## 4. Inverted witnesses (RED → GREEN)

Each inversion was applied to the real source, run, and restored byte-for-byte
(sha256 verified). Logs: `/home/user/b27-inverted-witness.log`,
`/home/user/b27-inverted-witness-pg.log`. Runners:
`/home/user/run-b27-inverted-witness.py`,
`/home/user/run-b27-inverted-witness-pg.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B27 shape | no fill projection at all (post-mirror pass, pump arm, startup and lag passes removed) | **RED** exit 101 — 4 of 5 module tests fail, including the end-to-end accounting assertion |
| **W2** — naive fix | `owns_fill` reduced to `source == Copy` (ownership filter removed) | **RED** exit 101 — cross-tenant and foreign-fill tests fail |
| **W3** — durable half | `RepoCopySink::record_fill` acknowledges without writing | **RED** exit 101 — 3 of 4 PG tests fail, including the end-to-end row assertion |
| restored | batch 27 code in place | **GREEN** — module 5/0, PG 4/0 |

W1 is the honest "before" witness: with the batch reverted, a tenant mirror
reports `FILLED` and its own trade history stays empty.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `module-copy --test tenant_fill_accounting` (new) | **5 / 0** |
| `module-copy --test tenant_execution` | **13 / 0** |
| `module-copy --test tenant_position_isolation` | **4 / 0** |
| `module-copy --test copy_platform_fee` | **12 / 0** |
| `module-copy --test copy_buy_prebroadcast_fencing` | **8 / 0** |
| `sniper-suite --test copy_tenant_fill_accounting_pg` (new) | **4 / 0** |
| `sniper-suite --test tenant_module_factory_pg` | **6 / 0** |
| `sniper-suite --test global_risk_reservation_renewal_pg` | **10 / 0** |
| `module-copy --lib` | **147 / 0** |
| `sniper-suite --lib` | **1100 / 0** (was 1099; +1 mapper test) |

Log: `/home/user/b27-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**, not just the touched suites: `run-b27-full-coverage.py` builds one
target, runs it, records the real result and deletes the binary before the next
(disk-bounded), with `POSTGRES_URL`, the RLS logins, `POSTGRES_MIGRATION_URL` and
`REDIS_URL` set and every live-venue variable removed.

| Run | Result |
|---|---|
| **Full coverage** — every integration target in the workspace | **235 targets · 1,409 passed / 0 failed / 0 ignored · 10 NOT_RUN · 1,859 s** |
| Per crate (targets / passed) | bot-core 40/241 · module-copy 21/135 · module-polymarket 16/107 · module-sniper 21/148 · module-telegram 13/120 · sniper-suite 103/463 · solana-kit 21/195 |
| **Workspace lib tests** | **3,474 passed / 0 failed / 0 ignored** (core 899, copy 147, poly 185, sniper 256, telegram 297, sdk 34, suite 1,100, kit 556) |
| Combined | **4,883 assertions green**, zero failures on the first pass |
| **Release gates** (`run-b27-final-gates.sh`) | **13 / 13, EXIT=0** — fmt, fmt --check, clippy `--workspace --all-targets -D warnings`, generate-stats, sync-doc-stats, regen-open-remaining, regen-snapshot, update-release-manifest, verify-package-clean, verify-migration-graph, audit-test-env-guards, export-openapi --check, check-protocol-drift |

The **10 NOT_RUN** are the five live-gated targets (`live_funded_preflight`,
`live_latency_probe`, `live_polymarket_roundtrip`, `live_pumpfun_roundtrip`,
`live_pumpswap_roundtrip`), each printing two `NOT_RUN` lines. They are recorded
as NOT_RUN, never as passes: no funded wallet and no live venue exists here.

Logs: `/home/user/b27-full-coverage.tsv`, `/home/user/b27-coverage-raw.log`,
`/home/user/b27-lib.log`, `/home/user/b27-final-gates.log`.
Manifests after this batch: product files **2,278**, Rust files **940**,
docs **182**, migrations **90**.

### Post-evidence re-verification

After this document was finalized the snapshot and release manifests were
regenerated and the packaging gate re-run: `verify-package-clean` **CLEAN**
(2,280 files audited), `cargo fmt --all --check` clean, and the document/manifest
contracts re-proved — `batch6_transaction_readiness` **12/0**,
`release_manifest_integration` **4/0**, `buyer_package_integration` **3/0**.
All three inverted witnesses were re-run against the FINAL formatted source with
the same RED → GREEN verdicts (`cargo fmt` had reflowed two of the patched
regions; the witness anchors were updated and the runs repeated, not assumed).
No `INVERTED WITNESS` marker remains anywhere in `crates/` (grep count 0).

## 7. Limits — what this does NOT prove

* **The global accounting ledger is still deployment-scoped.** This batch adds
  the tenant's own `trades` history; it does not make `GlobalLedger` /
  `ledger_events` per-organization, and it does not emit a second accounting
  event. A per-tenant global ledger is a separate, larger change.
* **A shared deployment persistence pump would contend for the same id.**
  `trades.id` is a global primary key and `persist.rs` writes fills under the
  deployment organization. If that pump is attached to the SAME `AppState` a
  tenant engine uses, it can claim the id first; the tenant append then returns
  a conflict and the executor fails closed (visible, not silent). Separating
  those planes — per-tenant state, or a tenant-aware pump — is out of scope here.
  The same global primary key is also what makes double-counting structurally
  impossible: one fill id can exist under exactly ONE organization, so no
  cross-organization report can sum the same fill twice. Witness 3 in the
  PostgreSQL suite pins the conflict branch down (tenant B's figures survive).
* **Ownership is in-process state**, seeded from the tenant-scoped link journal,
  not a column on `Trade`/`Position`. A crash between the broadcast and the
  tenant write leaves the fill in the operational book only; recovery re-offers
  it in a fresh process (the dedup set is per-process and the repository is
  idempotent), but no crash/restart end-to-end PostgreSQL witness was run for
  that path in this batch.
* **Copy still has no persisted frozen-policy artifact** — the other Batch 26
  residual. `process_trade` takes config as a per-call snapshot; that is
  unchanged here.
* Paper mode against a mock node: no broadcast, no venue-proven fees, no
  multi-process or partition evidence. The `fee` field of a copy fill remains
  `0.0` — "not separately reported", not "proven free".

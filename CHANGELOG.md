# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The canonical version lives in `[workspace.package].version` in the root
`Cargo.toml`; the `VERSION` file mirrors it and `scripts/release-check.sh`
fails the release if they ever disagree.

## [Unreleased]

### Sniper Raydium LaunchLab entry projects the tenant's fee under the LaunchLab venue (2026-11-26, batch 40)

A WIRING batch extending the tenant fee-projection journal (GAP 114) to the sniper's
Raydium LaunchLab entry route. The LaunchLab entry arm already assessed the atomic
platform fee and froze the intent-time policy (exactly as the curve arm batch 36
and the CPMM arm batch 39 wired), but never recorded the tenant's immutable
projection. It now does.

#### Evidence
- `evidence/claim-gate/tenant-sniper-launchlab-entry-fee-projection-batch40-2026-11-26.md`.
  The LaunchLab arm records the projection after the fee + freeze, passing
  `Venue::RaydiumLaunchLab.as_str()` (the venue parameter is batch 39's; no
  signature change). `sniper_fee_projection_pg` grows to **11/0**: a factory-built
  tenant LaunchLab snipe projects one fee (venue raydium-launchlab, surface sniper,
  paper non-cash, charge sniper-fee:{intent}, frozen intent policy, cross-tenant
  empty), using a synthetic Fund-status LaunchLab pool fixture built from
  solana-kit's public encoders (pool state + global config + platform config,
  canonical vault-authority bump). One inverted witness RED→GREEN: removing the
  LaunchLab projection call leaves the LaunchLab test red, the other ten green.
  module-sniper lib +1 hermetic venue test (260). Limits: only the LaunchLab entry
  route is newly wired and only its Fund-status (open curve) pool (PumpSwap /
  Raydium AMM v4 / Jupiter entry routes + non-curve exit seams open); sniper fee
  RECOGNITION (row 111) open; paper-mode mock node + synthetic pool; factory not
  wired into `main.rs` startup; no multi-process proof; projection writes best
  effort.

### Sniper Raydium CPMM entry projects the tenant's fee under the CPMM venue (2026-11-26, batch 39)

A WIRING batch extending the tenant fee-projection journal (GAP 114) to the sniper's
Raydium CPMM entry route. The CPMM entry arm already assessed the atomic platform
fee and froze the intent-time policy (exactly as the direct-curve arm batch 36
wired), but never recorded the tenant's immutable projection. It now does.

#### Evidence
- `evidence/claim-gate/tenant-sniper-cpmm-entry-fee-projection-batch39-2026-11-26.md`.
  `build_sniper_fee_charge` / `project_tenant_sniper_fee` gain a venue parameter: the
  charge is attributed to the executing route (`pump.fun` for the curve seams —
  unchanged; `raydium-cpmm` for the CPMM entry). The deterministic charge id stays
  intent-derived (venue-agnostic). `sniper_fee_projection_pg` grows to **10/0**: a
  factory-built tenant CPMM snipe projects one fee (venue raydium-cpmm, surface
  sniper, paper non-cash, charge sniper-fee:{intent}, frozen exit policy,
  cross-tenant empty), using a synthetic CPMM pool fixture built from solana-kit's
  public encoders. One inverted witness RED→GREEN: removing the CPMM projection call
  leaves the CPMM test red, the other nine green. module-sniper lib +1 hermetic
  venue test (259). Limits: only the CPMM entry route is newly wired (other entry
  routes + non-curve exit seams open); sniper fee RECOGNITION (row 111) open;
  paper-mode mock node + synthetic pool; factory not wired into `main.rs` startup;
  no multi-process proof; projection writes best effort.

### Sniper take-profit / trailing-stop / kill-switch exits proven to project the fee (2026-11-26, batch 38)

A PROOF batch closing a limit batch 37 recorded: the take-profit, trailing-stop and
kill-switch triggers use the same `check_exit` → `sell_position` → `sell_on_curve`
seam batch 37 projection-wired, but only the stop-loss trigger had been driven end
to end. This drives each of the other three protective triggers through the tenant
sniper's own sweep. **No product code changed.**

#### Evidence
- `evidence/claim-gate/tenant-sniper-exit-triggers-fee-projection-batch38-2026-11-26.md`.
  `sniper_fee_projection_pg` grows to **9/0**: a take-profit exit, a trailing-stop
  exit and a kill-switch flattening exit each project a distinct tenant fee (venue
  pump.fun, surface sniper, paper non-cash, charge `sniper-fee:{exit_intent}`,
  frozen exit policy, cross-tenant empty). One inverted witness RED→GREEN: removing
  the `sell_on_curve` projection call leaves all four exit-projection tests red
  (stop-loss + the three new triggers), the other five green. Limits unchanged from
  batch 37: only the exit direct-curve route; sniper fee RECOGNITION (row 111) open;
  paper-mode mock node; factory not wired into `main.rs` startup; no multi-process
  proof; projection writes best effort.

### Sniper exit direct-curve seam projects the tenant's fee (2026-11-26, batch 37)

Batch 36 wired the sniper ENTRY direct-curve fee projection. The sniper EXIT
direct-curve seam (`sell_on_curve`) assessed an atomic platform fee on the sale
proceeds and persisted the closed position, but never wrote the acting tenant's
immutable fee projection (0076). This wires the exit seam, mirroring the entry
(batch 36) and the copy exit (batch 33), driven end to end by the sniper's own
protective sweep.

#### Changed
- **`Sniper::sell_on_curve`** (`crates/module-sniper/src/exit.rs`): records the
  tenant fee projection on the sale-proceeds notional after the fee instruction,
  before the exit broadcast (best effort, never fails the exit). The tenant
  intent-time policy is frozen by the adapter under the tenant write scope.
- **`TenantSniperExecutor::sweep_once`**
  (`crates/module-sniper/src/tenant_executor.rs`): a delegator driving ONE
  protective-exit sweep on the inner sniper, which already carries the
  factory-bound broadcast guard, position sink and fee-projection sink — so the
  exit is tenant-scoped end to end.

#### Evidence
- `evidence/claim-gate/tenant-sniper-exit-fee-projection-batch37-2026-11-26.md`.
  `sniper_fee_projection_pg` grows to **6/0**: a factory snipe projects the entry
  fee, then a deterministic stop-loss sweep projects a distinct exit fee (venue
  pump.fun, surface sniper, paper non-cash, charge `sniper-fee:{exit_intent}`,
  frozen exit policy, cross-tenant empty); a disabled fee projects nothing on
  entry or exit. One inverted witness RED→GREEN: removing the exit call leaves the
  sweeper-exit test red, the other five green. No new adapter/migration; projection
  ≠ revenue (0081 untouched); operator mode unchanged. Limits recorded: only the
  exit direct-curve route (other exit seams + entry routes open); sniper fee
  RECOGNITION (row 111) open; paper-mode stop-loss; factory not wired into
  `main.rs` startup; no multi-process proof; projection writes best effort.

### Sniper entry direct-curve seam projects the tenant's fee (2026-11-26, batch 36)

Batches 32–35 execution-wired the copy fee-projection journal (entry/exit, curve +
Jupiter, background sweeper). The sniper surface assessed an atomic platform fee
and froze the intent-time rate but never wrote the acting tenant's immutable fee
projection (0076): a tenant's snipes were assessed fees while its own per-surface
fee statement stayed empty. This wires the sniper ENTRY direct-curve (PumpCurve)
seam, mirroring the copy entry seam (batch 32).

#### Added
- **`module-sniper::platform_fee`** (`crates/module-sniper/src/platform_fee.rs`):
  the `SniperFeeProjection` trait + `FeeProjectionStatus` audit vocabulary, the
  deterministic `build_sniper_fee_charge` (`sniper-fee:{intent}` identity, policy
  mirroring `freeze_sniper_fee_policy`, surface Sniper, venue pump.fun) and
  `project_tenant_sniper_fee` (stamps the acting org, audits the outcome; no-op
  without a tenant context or bound sink). Two hermetic unit tests.
- **`TenantSniperFeeProjection`**
  (`crates/server/src/module_runtime/tenant_sniper_fee_projection.rs`): the
  PostgreSQL adapter over the tenant intent-policy (0077) + projection
  (0076/0078) stores, bound to one tenant's write scope; org-asserts, freezes
  idempotently, records, meters failures. The exact shape of the copy adapter.

#### Changed
- **`Sniper`** (`crates/module-sniper/src/lib.rs`): a `fee_projection` field +
  `with_fee_projection` / `set_fee_projection`, carried into the exit-sweeper fork.
- **`Sniper::prepare`** (`crates/module-sniper/src/entry.rs`): the PumpCurve arm
  records the projection after the fee instruction + intent-policy freeze, before
  broadcast (best effort, never fails the snipe).
- **`TenantSniperExecutor::with_fee_projection`**
  (`crates/module-sniper/src/tenant_executor.rs`) and **`build_sniper`**
  (`crates/server/src/module_runtime/tenant_module_factory.rs`): bind the adapter.

#### Evidence
- `evidence/claim-gate/tenant-sniper-fee-projection-batch36-2026-11-26.md`.
  New `sniper_fee_projection_pg` **4/0**: a factory snipe projects the tenant's fee
  (venue pump.fun, surface sniper, paper non-cash, charge `sniper-fee:{intent}`,
  frozen policy, cross-tenant empty); a replayed launch does not double-project; a
  disabled fee projects nothing; operator mode with a bound sink projects nothing.
  One inverted witness RED→GREEN: unbinding the factory sink leaves the two
  positive tests red, the other two green. No new migration; projection ≠ revenue
  (0081 untouched); operator mode unchanged. Limits recorded: only the entry
  direct-curve route (PumpSwap/Jupiter sniper routes + exit seam open); sniper fee
  RECOGNITION (row 111) open; paper-mode mock node; factory not wired into
  `main.rs` startup; no multi-process proof; projection writes best effort.

### Background exit sweeper's TP/SL exit proven to project the fee (2026-11-26, batch 35)

Batches 33–34 bound the sweeper's fee-projection sink and wired its Jupiter exit
seam, but no test drove the background sweeper's own protective exit end to end.
This closes that proof gap for both the curve and Jupiter routes.

#### Changed
- **`CopyBot::exit_sweeper()`** (`crates/module-copy/src/lib.rs`): an async builder
  that constructs the sweeper exactly as `run` binds it — `ExitSweeper::new` +
  journal guard + fee-projection sink + (tenant mode) tenant broadcast guard, fail
  closed on a wallet mismatch. `run` now calls it and spawns the result; the
  fail-closed stop behaviour is unchanged (behaviour-preserving refactor).
- **`ExitSweeper::set_jupiter`** (`crates/module-copy/src/exit.rs`): swaps the
  sweeper's Jupiter client so its mark + Jupiter exit can use a scripted quote
  server offline. Production default unchanged.

#### Evidence
- `evidence/claim-gate/tenant-copy-sweeper-fee-projection-batch35-2026-11-26.md`.
  `copy_fee_projection_pg` grows to **9/0**: a deterministic stop-loss sweep
  projects a distinct exit fee on the curve route (venue pump.fun) and the Jupiter
  route (venue jupiter), each tied to its own frozen intent policy (cross-tenant
  empty). One inverted witness RED→GREEN: unbinding the sweeper sink leaves the two
  sweeper tests red, the other seven green. Limits recorded: paper-mode stop-loss
  (TP/trailing and the live journal-guard branch not separately driven);
  sniper/Telegram/Polymarket surfaces open; factory not wired into `main.rs`
  startup; no multi-process proof; projection writes best effort.

### Copy Jupiter route projects the tenant's fee too (2026-11-26, batch 34)

Batches 32–33 wired the tenant fee projection at the copy ENTRY and EXIT
direct-curve seams; a graduated token routes the mirror through the Jupiter
aggregator, whose entry (`buy_via_jupiter`) and exit (`sell_via_jupiter`) assessed
the fee inside the quote request (a WSOL token-account fee leg) but never
projected it. This closes that limit for the Jupiter copy route.

#### Changed
- **Shared route charge builder + Jupiter projection**
  (`crates/module-copy/src/platform_fee.rs`): `build_route_fee_charge` factors the
  deterministic `copy-fee:{intent}` identity / policy / assessment;
  `build_jupiter_fee_charge` carries the aggregator venue + WSOL fee account;
  `project_tenant_charge` factors the projection terminal with a new
  `project_tenant_jupiter_fee` wrapper. Same acting-org re-bind, fail-closed
  adapter and audit vocabulary as the direct route.
- **Entry + exit Jupiter seams** (`mirror.rs`, `exit.rs`): `buy_via_jupiter` uses
  the bot's Jupiter client and projects the SOL-input fee; `sell_via_jupiter`
  takes the projection sink and projects the probe-quote SOL-output fee;
  `sell_position` threads the sink into the Jupiter branch.
- **`CopyBot::set_jupiter`** (`lib.rs`): swaps the quote/swap client on a built bot
  so a factory-built tenant engine can be pointed at a scripted quote server for
  offline proof. Production default unchanged.

#### Evidence
- `evidence/claim-gate/tenant-copy-jupiter-fee-projection-batch34-2026-11-26.md`.
  `copy_fee_projection_pg` grows to **7/0**: a Jupiter entry projects one fee
  (venue jupiter) and an end-to-end Jupiter exit projects a second, distinct fee
  tied to its own frozen intent policy (cross-tenant empty). module-copy lib +2
  hermetic charge tests (156). One inverted witness RED→GREEN: both Jupiter calls
  removed leaves the two Jupiter tests red, the other five green. Limits recorded:
  the sniper/Telegram/Polymarket surfaces remain open; the Jupiter proof is
  paper-mode against a scripted quote server (no verified WSOL leg, no realized
  revenue); the sweeper's Jupiter exit shares the proven seam but has no dedicated
  TP/SL PG test; factory not wired into `main.rs` startup; no multi-process proof;
  projection writes best effort.

### Copy exit seam projects the tenant's fee too (2026-11-26, batch 33)

Batch 32 wired the tenant fee projection at the copy ENTRY direct-curve seam;
the EXIT seam assessed and froze the exit fee but never projected it, so a
tenant's mirrored exit incurred a fee its own per-surface statement did not
show. This closes that limit for the direct-curve exit route.

#### Changed
- **`sell_position` / `sell_on_curve` thread the projection sink**
  (`crates/module-copy/src/exit.rs`): the exit direct-curve seam records the
  acting tenant's fee projection right after the rate freeze, via the same
  `project_tenant_direct_fee` helper and `TenantCopyFeeProjection` adapter as the
  entry. The three callers pass it: `mirror_exit` (`event.rs`), `reconcile_exit`
  (`lib.rs`), and the `ExitSweeper`, which gains its own `fee_projection` field +
  `set_fee_projection` bound in `CopyBot::run`. No new adapter, no migration.

#### Evidence
- `evidence/claim-gate/tenant-copy-exit-fee-projection-batch33-2026-11-26.md`.
  `copy_fee_projection_pg` grows to **5/0**: an end-to-end mirror-exit projects a
  second, distinct fee tied to the exit's frozen intent policy (cross-tenant
  empty), and a disabled fee projects nothing on entry or exit. One inverted
  witness RED→GREEN: the exit-seam call removed leaves only the entry projection;
  the other four tests stay green. Limits recorded: only the direct-curve copy
  routes are wired (Jupiter route + sniper/Telegram/Polymarket surfaces open);
  the sweeper shares the proven seam but was not driven by a dedicated TP/SL PG
  test; factory not wired into `main.rs` startup; no multi-process proof;
  projection writes best effort.

### Tenant copy fee projection journal is execution-wired (2026-11-26, batch 32)

The tenant fee PROJECTION journal (`platform_fee_projections`, 0076) existed and
was tested in isolation, but no execution path wrote it: a tenant's copy mirrors
were assessed platform fees and froze the intent-time rate, yet the tenant's own
per-surface fee statement stayed empty. This narrows GAP row 114's "projection
still not execution-wired" residual for the copy entry direct-curve route.

#### Added
- **`CopyFeeProjection` trait + `TenantCopyFeeProjection`**
  (`crates/module-copy/src/platform_fee.rs`,
  `crates/server/src/module_runtime/tenant_copy_fee_projection.rs`): the acting
  tenant's immutable fee projection, frozen against the intent-time policy
  (0077) and recorded through `TenantFeeProjectionStore::record_for_intent`
  under the tenant's write scope. Best-effort (logged + metered
  `copy_fee_projection_errors_total`, never fails the mirror); refuses a foreign
  charge before SQL. A projection is NOT revenue: paper/simulate rows are
  non-cash, and realized revenue stays the separate confirmation-gated ledger
  (0081).
- **`build_direct_fee_charge`**: deterministic `copy-fee:{intent_id}` charge whose
  policy mirrors the freeze exactly; fail-closed on an out-of-bound rate.

#### Changed
- **`build_copy` binds the projection** and the entry direct-curve seam
  (`mirror.rs`) records it right after the rate freeze. Operator mode (no tenant
  context / no bound sink) is unchanged. No migration (0076/0077 already exist).

#### Evidence
- `evidence/claim-gate/tenant-copy-fee-projection-batch32-2026-11-26.md`.
  Hermetic charge tests **2/0** (module-copy lib) + new `copy_fee_projection_pg`
  **3/0** (factory engines, real PostgreSQL): own-org projection tied to the
  frozen policy + cross-tenant empty, replay does not double-project, a disabled
  fee projects nothing. One inverted witness RED→GREEN: the binding removed (the
  pre-batch shape) leaves the journal unwritten; the disabled-fee test stays
  green. Limits recorded: only the copy ENTRY direct-curve seam is wired (exit
  seam, Jupiter route, sniper/Telegram/Polymarket surfaces open); factory not
  wired into `main.rs` startup; no multi-process proof; projection writes best
  effort.

### Tenant copy cold-restart book reconstruction (2026-11-26, batch 31)

The operational position book (`AppState`) is in-process memory, so a real
process restart started empty: the batch-29 signature re-seed claimed nothing,
and the engine's exit path (`state.find_open(Copy, mint)`) refused the leader's
sell with `NoPositionToExit` — the tenant kept holding a mirrored token it could
no longer manage, even though its own durable `positions` row said it was open.
This closes the cold-restart limit batch 30 recorded.

#### Added
- **`tenant_copy_restore`** (`crates/server/src/module_runtime/tenant_copy_restore.rs`):
  `tenant_position_to_core` (fail-closed converter: unknown source/venue/mode/status
  labels, non-finite figures and negative entry latency refuse that row, metered
  `copy_book_restore_errors_total{op}`) and `restore_tenant_copy_book` (reads
  `TenantPositionRead::list_open` under the acting organization's
  `TradingQueryScope`, keeps only `source == "copy"`, never overwrites a live
  in-process record, inserts via `state.restore_positions`; a failed read
  restores nothing).

#### Changed
- **`build_copy` restores the tenant's book before the executor is built**, so
  the journal/sink projection and the engine both start from the restored book.
  The deployment-scoped `PositionRepo::list_open` / `persist::restore` are NOT
  used (they bind the deployment organization). No migration: the tenant
  `positions` table already holds every field.

#### Evidence
- `evidence/claim-gate/tenant-copy-cold-restart-book-batch31-2026-11-26.md`.
  Hermetic converter tests **3/0** (sniper-suite lib) + new
  `copy_cold_restart_book_pg` **4/0** (fresh empty operational book, factory
  engines, real PostgreSQL): restore identity/signature, cold-restart leader
  exit mirrored into tenant history (2 trade rows, open link closed), another
  tenant restores/exits nothing (`NoPositionToExit`), a live position is never
  clobbered. One inverted witness RED→GREEN: the restore call removed (the
  pre-batch shape) leaves the book empty and the exit refused; the cross-tenant
  and warm-clobber tests stay green. Limits recorded: factory still not wired
  into `main.rs` startup; no multi-process proof; the restore is one-shot at
  build time; journal writes stay best effort.

### Tenant copy journal is durable in PostgreSQL (2026-11-26, batch 30)

The tenant module factory attached the copy accounting sink but never a durable
journal, so every factory-built copy engine fell back to the in-process
`MemoryCopyStore`: leaders, processed events and the leader↔follower position
links lived only for the lifetime of the process. A real restart lost the link
journal, and the batch-29 entry-fill re-seeding had nothing durable to read.
This closes the production wiring limit batch 29 recorded.

#### Added
- **`TenantCopyStore`** (`crates/server/src/module_runtime/tenant_copy_store.rs`):
  a `module_copy::recovery::CopyStore` over the tenant-scoped copy repositories
  (`TenantCopyWrite`/`TenantCopyRead`/`TenantCopyEventRepo`) under the acting
  tenant's write scope. Every write binds the acting organization; every read is
  scoped to it. Best-effort writes (logged + metered, never fail the trade);
  reads answer `None` when the backend is unavailable; a `u64` slot/sequence that
  does not fit `i64` is refused fail-closed.
- **`TenantCopyWrite::close_link`**: guarded `open → closed/orphaned/mismatch`
  transition scoped to the acting organization; zero rows → `Ok(false)`.

#### Changed
- **`build_copy` binds the durable journal before the sink**, so the ownership
  projection seeds from the tenant's PostgreSQL journal, not the in-process
  default. No migration: the copy tables are already tenant-local (0029).

#### Evidence
- `evidence/claim-gate/tenant-copy-durable-journal-batch30-2026-11-26.md`.
  Hermetic adapter tests **4/0** (sniper-suite lib) + new
  `copy_durable_journal_pg` **3/0** (factory-built engines, real PostgreSQL, NO
  shared in-memory store). One inverted witness RED→GREEN: the binding removed
  (the pre-batch shape) leaves the journal neither durable nor restart-readable;
  the cross-tenant test stays green. Limits recorded: a cold restart with an
  EMPTY operational book still needs ledger reconstruction; the factory is still
  not wired into `main.rs` startup; no multi-process proof; journal writes are
  best effort.

#### Fixed (test isolation, found during coverage)
- `leader_discovery_pg::ranked_is_eligible_only_and_deterministic` and
  `discovery_api::the_ranked_feed_serves_persisted_scorecards_with_provenance`
  flaked on the shared database: their global TOP-N `ranked` query used a fixed
  `method_version`, so accumulated eligible rows scoring `>= 500` pushed the
  seeded `a` (500) past the `LIMIT 100`. Not a copy-journal regression (neither
  test touches copy code). Each now seeds and ranks under a per-run unique
  `method_version` namespace; ordering/eligible-only assertions unchanged.
  Re-runs 2/0 and 8/0.
- `global_risk_reservation_renewal_pg::an_expired_reservation_stops_consuming_capacity_and_is_purged`
  asserted the durable reservation window within 0.01 s of the 1.0 s TTL, but
  `expires_at` is app-side while `created_at` is the DB INSERT time, so the
  measured window is the TTL minus the app→DB round-trip (read 0.966 s under
  load). Also unrelated to the copy journal. The sanity-check tolerance was
  widened to 0.5 s; the expiry behaviour itself is proved by the wait-loop.
  Re-run 10/0. All three are test-only fixes; the integration surface is green.

### Tenant copy restart re-books its own entry fills (2026-11-26, batch 29)

A restarted tenant copy executor re-projected exits but silently dropped its
own ENTRY fills. An entry fill is booked before the position exists
(`position_id: None`), owned only by the mirror signature; the startup
projection claimed positions from the tenant link journal but never re-seeded
those signatures. The fills most likely to be in flight when the process
stopped between broadcast and tenant write were therefore lost from the
tenant's accounting on restart. This closes the copy crash-restart residual
B24/B27/B28 recorded.

#### Fixed
- **`spawn_tenant_projection` re-seeds the mirror signature.** When it claims a
  journaled link it now also reads the owned position from the position book and
  claims its non-empty `entry_signature`, so the reconcile pass re-attributes
  this executor's own entry fills. A position absent from the book seeds nothing
  (fail-closed). The link's own `entry_signature` is the LEADER's signature and
  cannot serve here; the follower's lives on the position.

#### Evidence
- `evidence/claim-gate/tenant-copy-entry-fill-restart-batch29-2026-11-26.md`.
  New suites: `tenant_entry_fill_restart` **3/0** (hermetic) and
  `copy_entry_fill_restart_pg` **2/0** (factory-built engine, real mirror, real
  PostgreSQL). One inverted witness RED→GREEN in both: the re-seeding removed
  (the pre-batch shape) drops the entry fill while the cross-tenant tests stay
  green. Limits recorded: the operational book must be available (a cold restart
  with an empty book still needs ledger reconstruction); the factory does not yet
  bind a durable `CopyStore` / call `recover_after_restart` in `main.rs`; no
  multi-process/SIGKILL proof.

### Tenant copy frozen-policy artifact (2026-11-26, batch 28)

A tenant copy mirror decided under a policy — the leader's sizing rule, the
copy config, the risk envelope, the execution mode — but nothing persisted
WHICH policy produced the decision. After a hot reload the mirror was
unexplainable, and replaying the same leader event under a changed policy was
indistinguishable from the original. This closes the A033 "freeze policy"
residual Batch 26 recorded.

#### Added
- **Migration 0091** — `copy_policy_artifacts` (content-addressed,
  `cpol_` + sha256 of canonical sorted-key JSON) and `copy_event_policy`
  (one binding per event, composite FK RESTRICT). Both append-only:
  RLS ENABLE+FORCE, `REVOKE UPDATE/DELETE` from `bot_app`.
- **`TenantCopyPolicyStore`** (`bot-core`): `freeze` verifies the acting
  organization, the document shape and that the id IS the document's digest
  before SQL; an existing artifact must itself hash to its address; an
  already-decided event replays only when `(policy_id, leader, mode)` are
  identical — a changed policy is `Conflict`, never an overwrite.
- **`CopyPolicySnapshot`** (`module-copy`): captures `leader_rule` + `copy`
  (wallets emptied — other leaders neither change this address nor leak into
  it) + `risk` + the broadcast-deciding `execution` flags.
- **`RejectReason::PolicyUnavailable`** (`ALL` 30 → 31), terminal stage
  `Failed`.

#### Changed
- **`TenantCopySink::record_policy` is now a required method.** The tenant
  executor freezes the policy AFTER tenant-local dedup and BEFORE the
  pipeline can size, build or broadcast. A failed freeze rejects the event
  (`POLICY_UNAVAILABLE`), releases only the LOCAL sighting so a retry can
  ask again, records `last_error`, and books nothing. An unfollowed leader
  freezes nothing (`LEADER_UNKNOWN` as before).
- **`RepoCopySink`** carries the policy store (5-arg constructor) and
  persists the freeze through it; `build_copy` wires it.

#### Evidence
- `evidence/claim-gate/tenant-copy-policy-snapshot-batch28-2026-11-26.md`.
  New suites: `tenant_policy_freeze` **5/0** (hermetic) and
  `copy_policy_snapshot_pg` **5/0** (factory-built engine, real mirror, real
  PostgreSQL), plus 8 unit tests (core 3, copy 5). Three inverted witnesses
  RED→GREEN: freeze gate removed (the pre-batch shape), digest guard removed
  (a borrowed address is accepted), conflict turned into an overwrite.
  Limits recorded: the artifact explains decisions, it does not authorize
  trades; the B27 ledger/pump/ownership limits are unchanged.

### Tenant copy fill accounting (2026-11-26, batch 27)

A tenant-executed copy mirror reported `FILLED` while the acting organization's
own trade history stayed empty. The engine books a fill once — into the
deployment-scoped operational book and the deployment organization's ledger —
and the tenant sink persisted only `copy_events` and `positions`. The tenant's
`trades` rows, the data its own PnL reconstruction replays, were never written.

#### Fixed
- **`TenantCopySink::record_fill` is now a required method.** A sink cannot
  silently drop tenant accounting by forgetting to implement it.
- **Fill ownership.** `OwnedPositions` became `OwnedBook`: a fill is offered to
  this tenant's sink only when it names a position this executor opened (the
  exit path, including the background sweeper) or carries the signature of this
  executor's own mirror (the entry path). A `source == Copy` filter alone
  cross-attributes fills on a shared `AppState`, exactly as it did positions.
- **Ordering.** `record_trade` publishes the entry fill BEFORE the mirror
  creates the position and before ownership is claimed, so an event-pump-only
  projection drops it. A synchronous post-mirror pass books it; a bounded dedup
  set keeps the double `Fill` publish and lagged-stream replays from repeating
  writes.
- **`RepoCopySink` writes the tenant's `trades` row** through `TenantTradeRepo`:
  organization-scope checked, idempotent on the app-assigned id, a foreign
  position link refused, a trade id another organization owns is a conflict and
  never an overwrite. The new `tenant_trade_from_core` mapper preserves the
  engine's figures and refuses non-finite money and out-of-range integers.
- **Fail closed.** A fill the sink refuses (or a `Filled` outcome with no trade
  row in the shared book) records an error, stops the copy module and merges the
  detail into the event's terminal outcome. Money that moved is never undone.

#### Documentation
- `global_risk_reservation_renewal_pg.rs` doc §3 no longer claims "There is no
  renewal RPC" — batch 25 added `RiskStore::renew_entry_reservation`.

#### Evidence
- `evidence/claim-gate/tenant-copy-fill-accounting-batch27-2026-11-26.md`.
  New suites: `tenant_fill_accounting` **5/0** (hermetic) and
  `copy_tenant_fill_accounting_pg` **4/0** (factory-built engine, real mirror,
  real PostgreSQL). Three inverted witnesses RED→GREEN: no projection at all
  (the pre-batch shape), ownership filter removed, sink acknowledging without
  writing. Limits recorded: the global ledger stays deployment-scoped, a shared
  deployment persistence pump can still claim the same global `trades.id` first
  (the tenant append then conflicts and fails closed), and copy still has no
  persisted frozen-policy artifact.

### Gap table re-verified against the tree (2026-11-26, batch 26)

No product code changed. Four gap rows still described the tree as it was on
2026-11-09; two named defects that later batches had already fixed. A gap table
that understates what is closed misleads a hand-off as much as one that overstates
it, so each status was re-derived from the current source and a fresh run.

#### Changed
- **Tenant copy shared-position projection isolation → DONE.** The projection now
  asserts ownership before forwarding: an `OwnedPositions` set claimed only where
  the executor produced the position id, filtered in both the event pump and the
  full snapshot, seeded at startup from the tenant-scoped link journal (an
  unreadable journal seeds nothing). Polymarket mirrors it with the order journal.
  The old unsafe witness was **inverted, not deleted** —
  `a_shared_app_state_position_is_projected_into_neither_tenant_sink`.
  Runs: `tenant_execution` 13/0, `tenant_position_isolation` 4/0. Residual recorded:
  ownership is an in-process set seeded from a tenant-scoped journal, not a column
  on `Position`.
- **Risk oracle completeness and aggregate snapshot → DONE.** `db/claims.rs` pins
  `REPEATABLE READ READ ONLY` before any read, so completeness and the PnL
  aggregate cannot straddle two snapshots, and a failure to pin fails closed.
  Run: `risk_oracle_snapshot_pg` 4/0.
- **Copy / Polymarket `tenant_executor.rs` → PARTIAL, re-scoped.** Both files exist
  (737 / 906 lines) and are tested. The vague "missing" claims were replaced with
  what the source actually shows: copy takes config as a per-call snapshot (no
  persisted frozen-policy artifact) and books fills once through the shared engine
  rather than re-posting; Polymarket estimates and compares builder fees but has
  **no posting path at all**, so builder revenue is never recognized.

#### Notes
- OPEN rows fell from 7 to **3** (image digests and Polymarket builder revenue are
  external-dependency rows; exhaustive review remains unestablished). Inventory:
  139 rows — DONE 82 / OPEN 3 / PARTIAL 38 / other 16.
- "DONE" here means the named defect is closed and re-proven locally, not that the
  surrounding feature is exhaustively verified. No live venue, chain or funded
  wallet was used. See `evidence/claim-gate/stale-open-rows-batch26-2026-11-26.md`.

### Entry-risk reservations are renewable leases (2026-11-26, batch 25)

GAP row "Global-risk reservations and switch durability" — the reservation half is
closed. An accepted entry reserves aggregate capacity before any position exists;
that reservation had a fixed expiry and **nothing renewed it**.

#### Fixed
- **An in-flight entry could lose its capacity mid-trade.** The lease expired after
  `global_risk.entry_reservation_ttl_secs` (default 300s) while the entry was still
  waiting: `reserved_entry_usage` skips expired entries and
  `DbRiskStore::active_entry_reservations` **deletes** expired rows. Meanwhile
  `execution.send_retries` (1..=5) × `execution.confirm_timeout_ms` (default 60s, no
  upper bound) reaches or exceeds that window. A second replica was then admitted
  against capacity that was still committed — over-admission of the aggregate cap.
  Proved against real PostgreSQL before the fix: with a live holder and a 1s
  window, the second replica was admitted.
- `RiskStore::renew_entry_reservation(id, expires_at)` is now a CAS on a
  **still-active** row; a late renewal returns `false` and never resurrects a purged
  row. `GlobalRiskReservation::renew()` extends the local book and the durable row;
  `with_heartbeat()` returns a `ReservationHeartbeat` renewing every `ttl/3` that
  holds only a **weak** reference to the lease, so it cannot outlive its entry.
  Dropping it aborts the task and releases the capacity.
- **All three entry paths hold the heartbeat:** sniper (`Approved._reservation`,
  across the confirmation wait), copy (`process_event`, across the mirror buy's
  confirmation wait) and Polymarket (`process_signal`, across `POST /order` — not
  across settlement).
- **A lost lease fails closed.** A renewal that fails while the lease is still held
  refuses new entries with the new reason `reservation_lease_lost`
  (`RiskCode::GlobalUnavailable`) until a renewal succeeds. The concern is tracked
  **per reservation**, so a healthy renewal of one entry does not clear another's,
  and a finished entry clears its own. Metrics
  `global_risk_reservation_renewed_total` / `..._renewal_lost_total`.

#### Notes
- This reverses a documented decision ("There is no renewal RPC"), so the crash
  path had to survive it: the existing crash test simulates death with
  `std::mem::forget`, which never runs `Drop`. A detached timer holding the lease
  would have renewed forever and broken that model. The heartbeat is weak and
  holder-owned, and the crash test spawns no heartbeat at all — it **passes
  unchanged**.
- Not established: multi-process / multi-host / `SIGKILL` behaviour, live venue or
  chain latency, and Polymarket capacity across settlement. See
  `evidence/claim-gate/reservation-lease-batch25-2026-11-26.md` §5.

#### Tests
- `global_risk_reservation_renewal_pg` **10/0** over real PostgreSQL — five new:
  a live holder keeps capacity past the original TTL, a late renewal never
  resurrects a purged lease, a lost renewal refuses new entries until one succeeds,
  a healthy renewal does not clear another entry's lost lease, and the heartbeat
  stops when the guard drops.
- New `reservation_lease.rs` in each of sniper, copy and polymarket (1/0 each),
  driving the real entry path with a 1s window. **RED for each** with only
  `.with_heartbeat()` removed from that module.
- New `post_delay_ms` knob on the Polymarket mock venue models a slow CLOB post.

### Token decimals, graduated copy routing, unresolved-exit evidence (2026-11-26, batch 24)

GAP row 108 — "copy exits assume six decimals" — is closed, and testing it uncovered
a second defect: the copy aggregator path could never run at all.

#### Fixed
- **Marks and copy order sizing assumed 6 decimals.** pump.fun curve mints have 6;
  graduated mints keep whatever decimals they were created with. The quote
  reference for "one whole token" and the copy sell/buy raw conversion were both
  hard-coded to `1_000_000`. For a 9-decimal mint the mark read **0.002 SOL instead
  of 2.0** — a 1000× understatement that makes a healthy position look like a 99.9%
  loss and fires the stop-loss; for a 2-decimal mint it is 10⁴× too high and fires
  take-profit. Worse, the sell was **sized** wrong: a 2-whole-token holding asked the
  aggregator for `2_000_000` raw instead of `2_000_000_000` — 0.1% of the holding —
  and then booked the position closed. New `bot_core::maths::one_whole_token_raw`
  (saturating) plus `exit_base_decimals()` in `module-copy/src/exit.rs`: the curve
  branch uses the named protocol invariant `PUMP_CURVE_DECIMALS`, the graduated
  branch reads `rpc.token_decimals`, and an unreadable mint is an error, never a
  fallback guess. Both `MARK_REFERENCE_RAW` constants are gone; the sniper mark
  follows the same rule. The mirrored Jupiter buy reads the chain before booking.
- **The graduated copy exit and buy were unreachable.** `PumpContext::load` is the
  strict loader and returns `Err` on `CurveRefusal::Graduated`, but both copy money
  paths called it *before* branching on `ctx.curve.complete` to pick Jupiter. A copy
  position in a graduated token could not be sold; the sweeper retried a permanent
  error every round. Both now use `load_observed` and refuse only
  `CurveRefusal::EmptyReserves`, where no price exists.
- **A rule-driven ambiguous exit left no durable evidence.** `ExitSweeper` recorded
  an unproven exit broadcast only in an in-process latch, so after a restart
  reconciliation — which reads the copy journal, not the execution ledger — reported
  no `UnresolvedExit` finding and auto-exit stayed armed. The sweeper now writes a
  durable `copy_events` row (`sell`/`AMBIGUOUS`, position and intent named, `leader`
  empty so it cannot impersonate a leader sale) before latching, and reports a
  journal error if the write fails.

#### Notes
- The working hypothesis that this journal gap allowed a **double sale** after
  restart was tested and is **false**: `sell_position` already refuses while the
  execution ledger holds a live exit for the wallet+mint, and the server rehydrates
  that ledger at startup. An inverted witness with the journal write removed still
  blocked the second sale. The proven effects are the reconciliation finding and an
  independent durable input for the degraded ledger-restore path.
- Not established: live venue behaviour, transfer-fee/Token-2022 hook mints, rolling
  upgrade with lease expiry, and a real process restart against PostgreSQL.
  See `evidence/claim-gate/token-decimals-batch24-2026-11-26.md` §5.

#### Tests
- New `crates/module-copy/tests/exit_decimals.rs` (5/0): 9-decimal mark = 2.0 SOL with
  a `1_000_000_000` quote reference, 6-decimal control unchanged, 2-decimal case,
  curve marks issue no quote, and a graduated exit sized `2_000_000_000` raw through
  the real exit path.
- New `intent_execution::sweeper_ambiguous_exit_is_reconcilable_after_a_restart`
  (suite 29/0).
- Witnesses: mark reference reverted ⇒ 9dp/2dp fail while the 6dp control and curve
  pass; sizing reverted ⇒ `[2000000, 2000000]`; strict load restored ⇒ `[]` (no quote
  issued); journal write removed ⇒ 0 rows and a reconciler report of `[]`.
- Copy regression sweep 15 targets **108/0**; copy lib 147/0, sniper lib 256/0,
  core lib 899/0, `distributed_integration` 4/0, sniper `exit_sweeper` 5/0.

### One verdict for a reconciled entry (2026-11-26, batch 23)

GAP row 107 / ledger A067 — "sweeper classifies every Reconciled state as held
without examining failure" — is closed. `Reconciled` is a **verdict**: the chain
was asked about a signature and answered, and the answer is the record's
`failure` class. Two copies of `entry_fate` read only the state, so an entry the
chain proved never landed stayed in the position book.

#### Fixed
- **A proven-absent entry was marked to market and sold.** With the old rule the
  sniper sweeper treated a reconciled-as-failed entry as a holding: the inverted
  witness books `StoppedOut` with a realized loss of `-0.00806113` SOL on tokens
  that never existed. The question now lives in ONE place —
  `ExecutionRecord::provably_not_landed()` (failed / expired / reconciled **with**
  a failure class) and `landed()` (confirmed / reconciled **without** one) in
  `crates/core/src/execution/mod.rs`. `can_rearm()` delegates to the same
  predicate, so re-arming and position fate cannot disagree. `entry_fate` in
  `module-sniper/src/exit.rs` and `module-copy/src/recovery.rs` takes the
  **record**, not the state, and both classify through core.
- **Copy recovery reconstructed holdings out of proven failures.** The
  unbooked-fill review accepted `Confirmed | Reconciled` without reading the
  failure class, so an AMBIGUOUS journal event that reconciliation settled as
  *failed* was turned back into a position. It now skips any record that
  `provably_not_landed()`, and plans `CleanupFailedEntry` for the phantom.
- **Copy reconciliation auto-sold an entry that never landed.** The A035 guard
  vetoed `MirrorExit` only for `EntryFate::Unknown`. `EntryFate::Failed` now joins
  it: the finding stays `leader_exited_we_hold` with action `Flag` and the detail
  "our entry never landed … recovery owns the cleanup", so reconciliation does
  not race `CleanupFailedEntry`.
- **A failed RLS run poisoned the global audit chain for every later suite.**
  `rls_isolation` seeds audit rows with placeholder hashes and deletes them at
  the end; when it failed partway (as it did in batch 22 under a wrong login
  role) those rows stayed and `db_integration::audit_chain_*` then reported
  tampering this test had written. Both suites now clear those placeholders on
  entry (`clear_foreign_placeholder_rows()` in `db_integration`), keyed on the
  placeholder pair only — never a real event. Re-runnability was proved by
  injecting a placeholder by hand and re-running: `audit_chain` **3/0**.
- **`migrations_apply_clean` is not re-runnable against a migrated database.**
  Its contract is to refuse one that already holds objects, so the coverage
  runner now recreates the empty `bot_migrations` database immediately before
  that target instead of reporting a false failure.

#### Added
- `crates/module-sniper/tests/reconciled_failure_fate.rs` (A067's named harness,
  2 tests) drives the real `reconcile_signature` path against the mock node and
  asserts both the position status and the broadcast counter.
- Every new test is paired with its **landed control**, so a blanket "never
  sell / never hold" regression cannot pass: sniper retire ↔ sniper hold, copy
  flag ↔ copy mirror, recovery cleanup-only ↔ review-still-happens.
- `the_reconciled_verdict_is_decided_by_its_failure_class` walks all 8 execution
  states × 5 failure classes and pins `provably_not_landed`, `landed`,
  `can_rearm`, and the invariant that nothing is both landed and proven absent.

#### Verification
- New/affected harnesses: sniper `reconciled_failure_fate` **2/0**, sniper
  `exit_sweeper` **5/0**, sniper `--lib exit::` **5/0**, copy `reconciliation`
  **10/0**, copy `--lib recovery::` **11/0**, core `--lib execution::` **39/0**.
- **RED** with the state-only rule re-injected into core: 4 tests fail across 3
  harnesses (sniper sells the phantom; copy mirrors the exit; recovery plans no
  cleanup and reconstructs the position). Witness reverted, all green again.
- `cargo test --workspace --lib` ⇒ **3472 / 0 / 0** (8 suites, exit 0).
- **Full integration coverage re-run from a fresh TSV: 229 / 229 targets exit 0
  — 1386 passed / 0 failed / 0 ignored**, 10 `NOT_RUN` lines in the 5 live-gated
  targets. With the lib run that is **4858 passing, 0 failures**. The first pass
  found 4 state/contract drifts (audit-chain placeholders, a migrated
  `bot_migrations`, a stale `rust_files` manifest count, and `rls_isolation`'s
  base role); each was fixed at its source and re-run green.
- **Final gates 13 / 13 exit 0** — fmt, fmt --check, clippy --workspace
  --all-targets -D warnings, generate-stats, sync-doc-stats,
  regen-open-remaining, regen-snapshot-manifest, update-release-manifest,
  verify-package-clean, verify-migration-graph, audit-test-env-guards,
  export-openapi --check, check-protocol-drift.
- Evidence: `evidence/claim-gate/entry-fate-batch23-2026-11-26.md`.
- No live chain or venue was contacted; live round-trip suites stay `NOT_RUN`.

#### Documentation
- `docs/SNIPER-ENGINE.md` §8, `docs/COPY-TRADING-ENGINE.md` (A035 section) and
  `docs/COPY-TRADING-RECOVERY.md` row F now state the record-based rule and name
  the shared core predicates.
- `GAP-MISSING-FILES.md` row 107 → DONE; `docs/OPEN-REMAINING.md` and
  `docs/GAP-INVENTORY.csv` regenerated (**139 rows: DONE 80 / OPEN 9 /
  PARTIAL 34 / other 16**).

### Money-path correctness: the last six Part-A gaps closed (2026-11-26)

Part A batch 22 closes A026, A027, A029, A045, A046, A051 and A124–A127, and
re-runs the batch-21 PostgreSQL suites for real. The requirement ledger now
reads **DONE 167 · REFUSED 3 · RUN 1 = 171, with 0 MISSING and 0 PARTIAL**. The
three refusals (A059, A060, A066) are deliberate: an unverified venue
layout/endpoint is refused rather than guessed. No live chain or venue was
contacted — every broadcast in this batch went to a scripted local mock.

#### Fixed
- **Tenant broadcast-guard vetoes were invisible in the tenant counters.** Both
  `module-copy/src/tenant_executor.rs` and `module-sniper/src/tenant_executor.rs`
  decided whether a rejection was a guard veto by searching the detail text for
  the prose `"tenant broadcast denied"`. No producer emits that string any more:
  the guard returns `TenantBroadcastDeny::detail()`, which leads with a stable
  machine label (`runtime_fenced:`, `signer_inactive:`, `wallet_mismatch:`, …).
  Every veto — a rotated runtime, a revoked signer, a foreign wallet — was
  therefore counted as an ordinary rejection, and `guard_denied` stayed **0**
  forever. Classification now goes through
  `solana_kit::tenant_broadcast_guard::is_tenant_broadcast_denial()`, keyed on the
  published `TENANT_DENY_LABELS`, with unit tests that fail if a new deny variant
  is not published or if the classifier starts matching prose. Two negative
  assertions that had become vacuous (`tenant_signing_boundary`,
  sniper `tenant_execution`) use the classifier too.
- **A tenant's copy position could be projected into another tenant's book
  (A045, limitation #22).** Both tenant executors now claim the positions they
  themselves opened and seed that set from their own recovery; the projection
  pump forwards only claimed ids. Proven with two organizations following the
  SAME leader and mint on one position-bearing shared `AppState`, plus an
  inverted witness that reproduces the old cross-attribution when ownership is
  removed.
- **The risk oracle read completeness and its sum in two snapshots (A027,
  limitation #44).** `db/claims.rs` now serves both from one
  `REPEATABLE READ READ ONLY` transaction, so a fill landing between the reads
  can no longer make an incomplete day look complete.
- **Platform revenue lost sub-microsecond ordering and could overflow its fee
  sum (A026).** `db_micros()` normalises with `round_subsecs(6)` and the fee
  aggregate is cast `::bigint`.
- **A reservation-journal failure let the global risk engine continue silently
  (A029).** `global_risk/engine.rs` latches a degraded state and writes a
  `journal_write_failed` audit.
- **The A029 PostgreSQL suite could only be run once.** Its kill-switch test
  engaged a durable operator stop and then released it, but `release()` clears
  the flag and keeps the row, so the next run restored a switch the previous run
  had created and failed its own clean-plane assertion (`restore()` returned 1
  where the test expected 0). The harness now resets the durable kill-switch
  plane before the two tests that require a clean plane and clears it again at
  the end. Verified by running the suite twice in a row against the same
  database: 5/0 and 5/0. The tests that need a persisted stop still engage one
  themselves and prove it survives a restart.

#### Added
- **`copy_buy_prebroadcast_fencing` (A046, 8 tests).** A live positive control
  really reaches the mock node, so the refusals mean something. A PAPER pipeline
  snapshot cannot broadcast through a LIVE executor and a LIVE snapshot cannot
  upgrade a PAPER deployment; an engaged kill switch refuses; withdrawing
  `allow_live_trading` stops the broadcast and the resulting simulation is never
  booked as live exposure; a runtime rotated or a signer binding revoked AFTER
  the executor was constructed is refused at the last gate with a named veto; an
  unreachable fence is a refusal, never a pass.
- **`builder_revenue_fills` (A051, 8 tests).** Real mock-CLOB fills (signed POST
  → status polling → durable fill journal) feed the builder-fee comparison.
  Each confirmed fill is estimated once; re-polls, a redelivered match and a
  restart replay add nothing; a duplicate or blank fill id fails closed instead
  of inflating a total; an unobserved fee stays `MissingObservation`; an
  out-of-bounds observation is a `Mismatch`; the liquidity role — not buy/sell —
  selects the rate. **The module estimates and compares; it posts no ledger
  entry**, so the proof is *attributed once / posted never*, and the last test
  asserts the fill path emits no posted-revenue artifact and calls no
  builder/payout endpoint.
- **`persist_append_failure` (A125, 7 tests).** Real `JournalPump` on the real
  event bus: a blocked journal parks the payload after three attempts with the
  OS error, the money row is parked separately while the event journal stays
  intact, the pump keeps writing later records, an 8 000 + 512 event flood
  produces an explicit `gap`/`consumer_lagged` with no fabricated row, shutdown
  writes or parks its last words, and with both files unwritable the pump stays
  alive and recovers.
- **`module_control_ambiguous_write` (A126, 4 tests).** Commit-phase failure is
  injected with a `DEFERRABLE INITIALLY DEFERRED` constraint trigger, so the
  write fails where a real commit would: `applied: null` / `uncertain`, zero
  durable rows, and a retry that applies once the injection is gone. A
  statement-phase rejection stays a definite `not_applied`; an uncertain write
  never becomes a replayable idempotent outcome; an unreachable store before the
  write is definite, not uncertain.
- **`ha_startup_readiness` (A127, 7 tests).** Real router and `/ready`: proven
  recovery answers 200, while an unreadable accounting journal, an unreadable
  kill-switch journal, an unavailable HA store, an unexplained ledger gap, a
  worker that never recovered and invalid/pending journal events each answer 503
  naming the blocker — and return to 200 once it is fixed.
- **`platform_revenue_api` (A124, 8 tests)** and **`platform_revenue_ledger_pg`
  (A026, 6)**, **`risk_oracle_snapshot_pg` (A027, 4)**,
  **`global_risk_reservation_renewal_pg` (A029, 5)**,
  **`tenant_position_isolation` (A045, 4)** against local PostgreSQL 17.

#### Verification
- Workspace library suite **3467 passed / 0 failed / 0 ignored** and **all 228
  integration targets** run: **1382 passed / 0 failed**, with **10 `NOT_RUN`
  lines** in the five live-gated targets, which are recorded as refused, never
  as passes. Combined: **4849 passing assertions, zero failures**.
  `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --
  -D warnings` both exit 0; every packaging/contract gate exits 0 (package
  CLEAN, 90 contiguous migrations, OpenAPI current at 213 paths, protocol drift
  STATIC_OK).
- Full coverage needed a disk-bounded runner (build one target, run it, delete
  its binary, move on) because 228 debug binaries cannot fit this sandbox at
  once. Redis 8 was installed and the PostgreSQL roles the suites document
  (`sniper`, `sniper_app`, `sniper_system`, NOLOGIN `bot_app`/`bot_system`, a
  dedicated empty migration database) were provisioned, so service-gated suites
  ran instead of skipping. Live credentials were never set.

#### Fixed (found only by running every target)
- **The document-count contract was 13 documents stale.**
  `batch6_transaction_readiness` pins `ls docs/*.md`; batches 19-22 took the
  tree from 169 to 182 without bumping the pin, so the contract had been failing
  unnoticed since 2026-11-09. Bumped deliberately, with the dated note the file's
  convention requires.
- **Two work items were glued into one row of `GAP-MISSING-FILES.md`.** Two
  physical lines each held two rows joined by ` || `, so the inventory
  generator counted 139 work items while the contract test counted 137 physical
  rows and the appendix could never match. The source table was repaired rather
  than either checker; both now agree on 139 and the inventory was regenerated.
- **`strategy_lifecycle` could only be run once.** `BacktestWorker::run_once`
  claims the deployment-wide queue, so queued rows from earlier runs were
  claimed too (`processed` was 3 where the test asserted 1). The harness retires
  pre-existing queued rows before creating its own run; verified 2/0 on two
  consecutive runs against the same database.

#### Documentation
- `docs/KNOWN-LIMITATIONS.md` **#22** and **#44** moved to *EXECUTED locally* with
  their residual scope stated: the core `Position` still has no tenant column,
  and the lifecycle sink still cannot report a write failure.
- `docs/EVIDENCE-INDEX.md` no longer claims that no run logs ship in this tree —
  178 raw logs and 18 batch claim-gate notes do, and they are now indexed.
- `evidence/claim-gate/money-path-batch22-2026-11-26.md` records every command,
  count and open limit for this batch.

### Money-path correctness: offsetting findings, version-guarded marks, control idempotency (2026-11-26)

Part A batch 21 closes three ledger entries (A028, A035, A111). A real
PostgreSQL 17.12 was installed for this batch, so the money-path PG harnesses
**ran for real** instead of printing `NOT_RUN` — and immediately exposed a
latent defect in migration 0085 that no amount of static checking had caught.

#### Fixed
- **Migration 0085 used a reserved SQL keyword as a column name.** `window` is
  reserved in PostgreSQL, so `CREATE TABLE leader_stats (... window text ...)`
  was a syntax error: the migration chain could not be applied to a real
  database at all, and every PG-gated harness had been silently skipping over
  it. The column is now `stat_window` (the API field stays `window`), and
  `db/leader_stats.rs` uses the new identifier in its INSERT, ON CONFLICT,
  SELECT and WHERE clauses. The full **0001–0090** chain now applies cleanly
  (131 tables), and applies **twice** without error.
- **A copy mark could undo a concurrent fill (A035).** `exit.rs` read a
  position, spent an RPC round trip fetching a price, then `upsert_position`ed
  the whole pre-RPC snapshot with the new mark attached — restoring the OLD
  quantity, cost basis and status over whatever a mirrored fill, a partial
  exit or the reconciler had committed in between.
- **Reconciliation could auto-sell an unproven holding (A035).** `MirrorExit`
  was gated on an ambiguous previous EXIT but not on an ambiguous ENTRY, so a
  position whose entry was still live in the execution ledger
  (`EntryFate::Unknown`) could be market-sold for tokens the chain may never
  have delivered.

#### Added
- **`offsetting_mismatch` accounting finding (A028).** Scoping the quantity
  comparison stopped one wallet hiding another, but a single scope could still
  hide TWO wrong positions: +50 on one and −50 on another leave the scope total
  unchanged, so `quantity_mismatch` stayed silent while both positions were
  wrong. When a scope's total agrees, `reconcile.rs` now replays the
  inventory-moving events per `position_id` — same kinds, same default side and
  the same sell clamp as `PositionBook::apply`, in journal order — and reports
  each offending position separately, naming its counterparts. A one-sided
  error, or deltas that do not cancel, stay with the aggregate check so one
  fact is never counted twice. Nothing is repaired (`action = reported`).
  **Migration 0089** widens the `accounting_recon_findings.kind` CHECK from
  eight kinds to nine; without it the INSERT would be rejected and the finding
  would exist only in one replica's RAM.
- **`Position.version` + `AppState::mark_position_versioned` (A035).** An
  in-process optimistic-concurrency token that every state write advances
  (`upsert_position`, `with_position`, `close_position`). The mark compares and
  writes under ONE lock: a stale version writes nothing and returns the live
  record, the sweeper rebases ONCE, `trailing_high_water` only ever rises, a
  terminal position is never re-marked, and a non-finite/non-positive price is
  refused without advancing the version. The token is process-local by design
  (cross-replica money truth stays with the ledger), so it is not a persisted
  column and legacy rows decode as `0`.
- **Idempotency token + authoritative read-back for module controls (A111).**
  `POST /api/tenant/{sniper,copy,polymarket}/controls` accepts an
  `Idempotency-Key` header (or `idempotency_key` in the body). The first request
  claims `(organization, module, token)` BEFORE writing, so two simultaneous
  retries cannot both perform the action; the outcome is recorded AFTER the
  write and its read-back, and a retry replays it verbatim
  (`control_result.idempotency.replayed: true`) without writing again. A
  different action under the same token is `409 idempotency_token_reused`; an
  action still running is `409 idempotency_action_in_flight`; a failed action
  releases its claim so the caller can retry. Every response now carries
  `control_result.read_back` (authoritative state, version, error) and
  `confirmed`, and a write that committed but was immediately superseded is
  `409 module_control_state_changed` instead of a clean success.
  **Migration 0090** adds `tenant_module_control_idempotency` with forced RLS,
  a per-tenant/per-module token namespace and a CHECK that refuses a claim
  pretending to be complete. `idempotency.durable: false` still tells the truth
  when no database is attached.

#### Verification (real commands, real output)
- `accounting_reconcile_offsetting_pg` **3/3 PASSED** on PostgreSQL 17.12;
  `psql` confirms 2 `offsetting_mismatch` rows (150 vs 100, 50 vs 100,
  `action = reported`), 1 `quantity_mismatch` row, and the widened 9-kind CHECK.
- `module_control_idempotency_pg` **6/6 PASSED** on PostgreSQL 17.12, including
  "a replayed retry must not advance the control version" and the 0090 CHECK
  refusals.
- `accounting::reconcile` **21/21** (7 new offsetting tests),
  `state::mark_version_tests` **7/7**, copy `reconcile` **9/9** (3 new),
  `module_controls` **10/10** (6 new).
- `scripts/check-rls-coverage.sh` **PASS** on local PostgreSQL 17 (99 tenant
  tables FORCE RLS, migrations applied twice) — previously `NOT_RUN`.
- `cargo fmt --all -- --check` clean; `cargo clippy --all-targets -D warnings`
  exit 0; OpenAPI regenerated at contract **2.4.0 / 213 paths**.


### Server data-plane surfaces: token detail, wallet tracker, discovery feed, crypto routing (2026-11-26)

Part A batch 20 closes six ledger entries (A104, A105, A113, A114, A130, A131)
and wires the eleven `TradeCommandPort` menu views on the real deployment
port. Before it, the token-detail and wallet-tracker REST surfaces did not
exist, the discovery feed had no dedicated contract/scoping/WS harness, the
fiat checkout wrote a dangling record for `provider=crypto`, and every account
menu inherited the generic `Unavailable` default.

#### Added
- **`trading_data_plane/token_detail.rs` (A113)** — `GET /api/tenant/tokens/:mint`
  and `GET /api/tenant/tokens/:mint/candles`. The market block serves an exact
  **integer `price_micros`** with provenance only for a fresh real bucket; a
  stale, gap-only, zero-trade or absent bucket is `unavailable` with a reason,
  never a fabricated price. Candles page oldest→newest with an exclusive
  `before` cursor. `holders` and `risk` report `unavailable` by design — there
  is no persisted observation source (those are entry-time measurements), so
  the surface refuses rather than claiming "clear". 9 unit tests;
  `tests/token_detail_pg.rs` (4) env-gated.
- **`trading_data_plane/wallet_tracker.rs` (A114)** — CRUD + activity over
  migration 0084: list/track/get/update/stop-tracking/activity. Create is
  always `Manual` and provenance survives edits; the replay cursor only moves
  forward and survives a disable; delete is `set_enabled(false)` and retains
  the row. 5 unit tests; `tests/wallet_tracker_pg.rs` (5) env-gated with a
  non-bypass RLS probe role.
- **`tests/discovery_api.rs` (A130)** — the discovery feed contract, tenant
  scoping and event-websocket smoke in one harness: 5 hermetic tests (anonymous
  refusal, plane-first 503, closed-tenant/foreign-confirm refusal, a real
  loopback WS upgrade with the RFC 6455 accept token + hello + published
  copy-event frame, and the copy frame contract) plus 3 PG-gated feed tests.
- **Crypto routing in the fiat checkout (A104)** — `provider=crypto` at
  `/api/saas/checkout` is now refused with `409 use_crypto_checkout` **before
  any durable write**, naming `/api/saas/crypto/checkout`, the frozen-quote
  fields it requires, and the settlement-state vocabulary (including the
  terminal non-credit states `underpaid`/`expired`). A legacy dangling crypto
  record replayed through the fiat path is routed the same way. No rate is
  invented and no fiat record is created. 3 unit tests; `CryptoRoutingRefusal`
  schema.
- **Linked crypto settlement on invoices (A105)** — `/api/saas/invoices` and
  `/api/saas/invoices/{id}` attach the newest linked `crypto_settlement`
  (tenant-scoped), surfacing `underpaid`/`expired` and the rest of the crypto
  vocabulary with integer raw units serialized as strings. A deployment
  without the crypto table installed gets `null`, not an error; any other
  storage failure is an honest 503, never a silent "no settlement". 3 unit
  tests; `CryptoSettlementSummary` schema on `InvoiceView`.
- **Eleven `DeploymentTradePort` view overrides** — `wallets` (the configured
  wallet's public address + an RPC balance that is `None`, never `0`, when the
  node does not answer), `positions` (real open positions, explicit
  pagination), `open_orders` (the OMS's resting orders, honest `Unavailable`
  when no OMS is attached), `copy_settings` and `snipe_settings` (live config,
  integer lamports). The capabilities this single-wallet, observe-only port
  genuinely lacks — `switch_wallet`, `create_wallet`, `cancel_order`,
  `apply_copy_action`, `apply_snipe_action`, `referral_summary` — refuse with a
  **specific** typed reason naming the real boundary (custody registry /
  durable control plane / billing), not the generic default. 5 unit tests.

#### Verified
- `sniper-suite` lib **1093/0** (was 1068; +25), clippy `--all-targets -D
  warnings` clean, `cargo fmt --check` clean.
- Unchanged-crate baselines hold: module-telegram **418/0**, bot-core lib
  **882/0**, module-copy lib **141/0**, module-sniper lib **255/0**, solana-kit
  lib **554/0**.
- OpenAPI artifact regenerated and `--check` current: **213 paths** (+5 path
  items / +8 operations / +16 schemas vs batch 19), router conformance **3/3**,
  protocol drift **STATIC_OK**.

#### Not proven
- `tests/wallet_tracker_pg.rs` (5), `tests/token_detail_pg.rs` (4) and the 3
  PG-gated `discovery_api.rs` feed tests printed **NOT_RUN** (`POSTGRES_URL`
  unset). Database-layer RLS isolation and the persisted feed reads are **not**
  proven here; `REQUIRE_POSTGRES=1` / `REQUIRE_RLS=1` turn the absent
  prerequisites into hard failures.
- `holders`/`risk` have no persisted observation source attached; the detail
  card refuses them honestly. Wiring a live provider is a separate, verified
  data path, not approximated here.
- No migration was added; the next number remains **0089**.

See `evidence/claim-gate/server-data-plane-batch20-2026-11-26.md`.

### Telegram account menus: wallets, positions, orders, copy, snipe, referral (2026-11-26)

Part A batch 19 closes ten ledger entries (A075, A080–A085, A092, A093, A128).
Before it, the bot had only a settings menu and a token panel: no wallet
switching, no paginated positions, no order/copy/snipe/referral surface, and a
bare mint pasted into chat produced "Unknown command".

#### Added
- **`port_views.rs`** — the read-only shapes the menus exchange with the port.
  `WalletSummary` has **no field capable of carrying key material**; balances
  and caps are integer **lamports**, referral money is integer **cents**, and
  quantities/prices/PnL arrive pre-formatted from the backend. `None` renders
  as "unknown"/"unset", never as `0`.
- **Eleven defaulted `TradeCommandPort` view methods** — `wallets`,
  `switch_wallet`, `create_wallet`, `positions`, `open_orders`, `cancel_order`,
  `copy_settings`, `apply_copy_action`, `snipe_settings`, `apply_snipe_action`,
  `referral_summary`. Every default returns `PortError::Unavailable`, so an
  unwired deployment refuses instead of rendering an empty list as fact. The
  five existing methods and the defaulted `place` are unchanged.
- **`wallets.rs` (A080)** — list / switch / create through custody, integer SOL
  labels, and a mandatory "private keys are never shown" notice.
- **`positions_view.rs` (A081)** — explicit pagination (page, page size, total,
  next/prev only when they exist); a row tap opens the token card so the
  existing sell presets apply. No PnL arithmetic in the menu.
- **`orders_menu.rs` (A082)** — limit/DCA tabs, an order detail card, and a
  **confirmed** cancel. Order creation is deliberately not a button.
- **`copy_menu.rs` (A083)** — mirror-sizing presets (1000/2500/5000/10000 bps),
  unfollow, pause/resume, integer caps. New-leader follows stay a console flow.
- **`snipe_menu.rs` (A084)** — on/off with **both caps restated in the ON
  prompt**, filter toggles by remembered index, integer caps.
- **`referral_menu.rs` (A085)** — read-only code/link/earnings/pending/status.
  `usd_label` renders integer cents exactly, preserves a clawback's sign, and
  handles `i64::MIN` without overflow. There is no payout button.
- **`menu_state.rs`** — bounded (2048), TTL-checked, per-`(chat,user)` memory of
  what a menu showed, plus a **single-use staged action**. `take_pending` is
  destructive, so a replayed confirm cannot apply a change twice.
- **Free text → panel (A075)** — `commands::is_free_text_paste` plus a
  dispatcher branch. A bare mint or an accepted token link opens the card;
  every `/command`, the consent flow and ordinary chat keep their exact
  meaning.
- **75 new `UxAction` variants** (90 codes total), all two characters and inside
  the 52-char payload / 64-byte cap, all covered by the round-trip test.
- **`TelegramBot::with_menu_context`** — attaches the port and the
  chat→organization resolution. Without it the main menu shows no account
  buttons and every account tap is refused.
- **Harnesses** — `tests/settings_wallets_flow.rs` (A092, 9 tests),
  `tests/menus_flow.rs` (A093, 17 tests), `tests/free_text_paste_flow.rs`
  (11 tests), and `crates/server/tests/telegram_panel_port.rs` (A128, 5
  env-gated PG/RLS tests).
- **118 new locale keys per language** (en = bn = 196).

#### Changed
- `ux.rs` menu helpers now take a `TapContext` / `MenuRender<'a>` struct instead
  of eight-to-ten positional arguments. This satisfies clippy's
  `too_many_arguments` **without** an `#[allow]`, and makes it impossible to
  pair one operator's chat id with another's locale.
- `FakeTradePort` gained `FakeViews` and `set_views`/`clear_views`/
  `views_snapshot`. Its default is "available but empty", which is deliberately
  different from `Unavailable`.

#### Verified
- `cargo test -p module-telegram` — **418 passed / 0 failed / 0 ignored** across
  15 targets (was 291 across 12).
- `cargo test -p sniper-suite --lib` — **1068 passed / 0 failed** (unchanged).
- `cargo clippy -p module-telegram --all-targets -D warnings` — clean.
- `cargo clippy -p sniper-suite --all-targets -D warnings` — clean.
- Every menu test asserts `port.call_count() == 0`: **no menu tap places an
  order.**

#### Not proven
- `crates/server/tests/telegram_panel_port.rs` printed **NOT_RUN** for all five
  tests (`POSTGRES_URL` unset). Tenant isolation under RLS is **not** proven
  here. Repo-wide PG count is now **20 NOT_RUN**.
- `DeploymentTradePort` still inherits the eleven `Unavailable` defaults, so on
  a real deployment every account menu refuses honestly until the server-side
  reads are wired (A113/A114, batch 20).
- No migration was added; the next number remains **0089**.

See `docs/TELEGRAM-MENUS.md` and
`evidence/claim-gate/telegram-menus-batch19-2026-11-26.md`.

### Telegram token panel: paste intake, position/gate card, buy-sell presets (2026-11-26)

Part A batch 18 closes six ledger entries (A086–A091). Before it, `/panel`
accepted only a bare mint, had no URL detection, no position or gate block, and
no preset buttons at all.

#### Added
- **`panel/paste_ca.rs`** — a pasted mint **or** a token-page URL now resolves to
  a canonical mint: pump.fun `/coin/<mint>` and `/<mint>`, solscan.io
  `/token/<mint>`. Nine typed refusals cover everything else, each with its own
  localized message.
- **`panel/keyboards.rs`** — buy **0.1 / 0.5 / 1 / X SOL** and sell
  **25 / 50 / 100 / X %** presets, plus a back button. Amounts are stored as
  integer **lamports** and **basis points**; labels are derived by integer
  division, so no floating-point money exists in the panel.
- **`panel/token_card.rs`** — the card gained an optional **position summary**
  and **pre-trade gate summary** (`PanelPosition`, `PanelGates`, `CardSections`).
  Absent observations render `Position: unknown` / `Gates: unknown`, never
  "flat" or "clear"; an empty gate list has verdict `Unknown`.
- **`panel/context.rs`** — bounded (4096), TTL-checked, per-`(chat, user)` memory
  of the mint on screen, because Telegram's 64-byte `callback_data` cap cannot
  carry a mint. At capacity the newcomer is refused, never another operator's
  entry evicted.
- **`panel/mod.rs`** — `compose_panel(&PanelRequest)` orchestration and
  `resolve_preset`, the single place that decides when presets are offered.
- **`PanelDataSource::position()` / `gates()`** with default `Ok(None)` so an
  existing source keeps compiling and reports "unknown" until the server
  supplies those views.
- **Harnesses** `tests/panel_paste_ca_flow.rs` (5) and
  `tests/panel_keyboard_flow.rs` (5), both driving the real `TelegramBot::run`
  loop. The keyboard harness taps the exact payload the bot sent on the wire.
- 29 new i18n keys in **both** `en` and `bn` (78 each, parity enforced).

#### Security
- **A DexScreener chart URL is detected and REFUSED** (`pair_address_not_mint`).
  Its path segment is the pair/pool address, not the token mint; accepting it
  would aim a card and a pre-filled buy at the wrong account. A solscan
  `/account/` page is refused as ambiguous for the same reason.
- **Host matching is exact.** `pump.fun.attacker.tld`, `notpump.fun` and
  `evil.tld/?ref=pump.fun/...` are refused; userinfo (`pump.fun@evil.tld`) is
  rejected outright; only `http`/`https` schemes are accepted.
- **Presets cannot execute.** A tap resolves to console command TEXT and the
  reply states that nothing ran and consent plus `/confirm` are still required.
  Both harnesses assert `port.call_count() == 0` after every tap, including a
  forged-signature tap and a tap from another operator or chat.

#### Verified
- `module-telegram`: **291 passed / 0 failed / 0 ignored** across 12 targets
  (lib 207). `sniper-suite` lib regression **1068 / 0**.
- `cargo clippy -p module-telegram --all-targets -D warnings` and
  `-p sniper-suite`: clean. `cargo fmt --check`: clean.
- OpenAPI `--check` 0, migration graph 88, env-guard audit 0 new gaps,
  `verify-package-clean` **CLEAN** (2230 files).
- Details: `docs/TELEGRAM-PANEL.md`.

### Confirmed crypto settlement now credits its invoice — and a cheap quote can't (2026-11-26)

Batch 9 stopped at `Confirmed` on purpose ("the invoice / entitlement credit is a
downstream step"). That step now exists, and wiring it exposed a hole worth
closing first.

#### Fixed
- **The checkout link was a claim treated as an authority.**
  `POST /api/saas/crypto/checkout` took a caller-supplied `invoice_id` **and** a
  caller-supplied `amount_cents` with nothing tying them together: quote 1 cent,
  link a 1000-dollar invoice, pay the cent, reach `Confirmed`, and the large
  invoice would be marked paid. `check_checkout_link` now refuses such a checkout
  with `409 invoice_link_refused` before any row is written, and the credit
  decision independently re-derives the expected transfer from the linked
  invoice's own cents at the frozen rate, so a row forced past the first guard
  still cannot credit.

#### Added
- `crates/core/src/billing/crypto_credit.rs` — pure `decide_credit` /
  `apply_credit` with a closed 12-label refusal vocabulary. Only `Confirmed`
  credits; `detected` is not money; underpaid/overpaid/expired/canceled never
  credit; no link, cross-tenant, non-crypto provider, partial payment,
  unpriced/unproven quote, unverifiable quote and proof-less rows are refused.
  `paid_at` is the settlement's `confirmed_at`, never "now". Re-crediting is an
  idempotent `already_paid`, and every safety check runs BEFORE that shortcut.
- `crates/server/src/saas/crypto_credit.rs` — tenant-scoped I/O on the **caller's**
  transaction. A confirmed settlement and its credit commit together; a refusal
  is reported and leaves the fiat row untouched; a database error rolls the whole
  observation back. The credit UPDATE is a compare-and-set
  (`status <> 'paid' AND amount_paid_cents=0`), so concurrent observations cannot
  both credit.
- The observe response gains a `credit` object (`credited` / `already_paid` /
  `refused` / `not_attempted` + machine-readable reason).
- 19 pure tests, 7 server tests, and 4 gated PostgreSQL cases
  (`crates/server/tests/crypto_credit_pg.rs`).
- `docs/CRYPTO-CREDIT-WIRING.md`.

#### Not established
No PostgreSQL run here (all 4 PG cases NOT_RUN); **currency parity is not
verified** because `crypto_invoices` stores no quote currency; no chain reader is
added; entitlements, subscription activation, dunning, revenue recognition,
refunds and `payment_transactions` are untouched — a paid invoice is not an
activated entitlement, and no accounting entry reconciles it to the chain
transfer.

### Landing router reached the executor — and a 429 no longer means "dead" (2026-11-26)

Batch 8 shipped `crates/solana-kit/src/landing/` (tip policy, standard
`sendTransaction` route, six newer provider labels behind `layout_verified`,
parallel first-acceptance, circuit breakers, `LandingService`) but **nothing
called it**: `LandingConfig` documented "use the landing router instead of the
executor's built-in broadcast modes" while no code consulted it.

#### Fixed
- **`classify_send_error` contradicted the typed path on a gateway rate limit.**
  Its private word table treated `429` / `rate limit` / `too many requests` as
  `Definite` and let that beat every transport marker, while
  `SendError::from_rpc` deliberately maps `RpcErrorClass::RateLimited` to
  `Ambiguous` ("a gateway can rate-limit after forwarding the transaction").
  A 429 arriving after a forward therefore recorded a possibly-landed trade as
  failed, and a retry on top of it could double-spend. Because `Definite` won
  outright, a transport error merely containing `invalid` (e.g. `invalid peer
  certificate`) was also called definite. The landing routes report failures as
  text, so wiring them without this fix would have imported the unsafe verdict.
  `classify_send_error` now delegates to `provider::classify_message` — the typed
  path's source of truth — and maps it exactly as `from_rpc` does, keeping
  unknown text `Ambiguous`. A red test
  (`a_gateway_rate_limit_is_ambiguous_on_every_path`) demonstrated the
  disagreement before the change.
- `classify_send_error_matrix` asserted the unsafe expectation for two rate-limit
  messages; those entries moved to the ambiguous list with the reason inline.
  This corrects a wrong expectation rather than relaxing a test — the sibling
  typed test in the same file already required `Ambiguous`.

#### Added
- `BroadcastMode::Landing`, selected by `exec_policy_from_config` when
  `landing.enabled` is on (it supersedes `use_jito` / `jito_race`).
- `Executor::with_landing`, `Executor::landing_route_count`, and
  `attach_landing(executor, &cfg)` — a no-op when landing is disabled.
- Landing attached at all four trading-module executor constructions: copy
  entries, copy exit sweeper, sniper entries and the sniper exit sweeper.
- `broadcast_landing` in both dispatch sites (`run` and `run_prebuilt`). It sends
  the bytes exactly as built, returns OUR signature, and records the accepting
  route plus its provider receipt in the durable ledger reason and an `info!`
  log. Acceptance still only reaches `Pending`; the chain confirms.
- Fail-closed refusals: `LANDING_NOT_CONFIGURED` and `LANDING_UNSIGNED` are
  definite; `LANDING_SIGNATURE_MISMATCH` is **ambiguous** (a route echoing a
  different signature does not prove ours was not forwarded). Unlike `Race`,
  landing **never** falls back to plain RPC.
- Eight hermetic tests using a scripted `LandingProvider` and offline signing.
- `docs/LANDING-EXECUTOR-WIRING.md`.

#### Not established
No live landing proof (no provider account, no funded wallet, no mainnet send);
the six newer vendor layouts remain unverified and still refuse by default; no
tip instruction is inserted by the landing arm; ShredStream stays gated.

### Polymarket copy-follow: the engine now has a live caller (2026-10-31)

`crates/module-polymarket/src/copy.rs` shipped a full copy-follow decision
engine, but **nothing ever called it**: `CopyEngine::new` / `CopyEngine::evaluate`
appeared only inside `copy.rs`'s own tests, so "follow these wallets" was
configuration with no consumer. That gap is closed.

#### Added
- `crates/module-polymarket/src/copy_feed.rs` — `CopyFeedClient`, the leader
  trade source: `GET {data_url}/trades?user=<wallet>&limit=50` on Polymarket's
  public data API (no key). The row parser is pure and total: a malformed body
  or a non-2xx response is an **error**, never "no trades"; a row missing a
  required field is dropped and **counted**, never treated as a fill. The
  endpoint reports no liquidity or tick size, so neither is invented.
- `crates/module-polymarket/src/copy_run.rs` — `PolyBot::copy_poll_once`, the
  engine's production call site: poll each followed wallet → resolve the market
  (scanner cache, then Gamma by condition id) → price through the **same**
  quote path strategies use → `CopyEngine::evaluate` → `PolyBot::process_signal`.
  Copy entries therefore pass the identical risk / exposure / collateral /
  idempotency / ownership / signing gates; the copy path adds none and bypasses
  none. `CopyPollReport` counts feed errors, dropped rows, every `CopySkipReason`
  and what reached the venue.
- `PolyBot::run` gained a `Tick::Copy` arm on
  `copy_poll_interval_secs` (min 5s), gated like the scan (module enabled, kill
  switch released).
- `PolymarketConfig`: `copy_followed_wallets` (empty default = no engine, no
  feed, no copy order), `copy_poll_interval_secs` (15), `copy_size_multiplier`
  (1.0), `copy_min_stake_usd` (1.0), `copy_max_stake_usd` (25.0),
  `copy_max_price` (0.95), `copy_slippage_tolerance_bps` (300) — documented in
  `config.toml.example`, `config.toml` and `docs/POLYMARKET-ENGINE.md` §12a, and
  asserted by `bundled_example_config_parses`.
- `crates/module-polymarket/tests/copy_follow.rs` — 8 integration tests against
  the mock venue: a followed leader BUY becomes a `strategy="copy"` signal that
  fills through the real pipeline in paper mode (position + journal + OMS);
  re-polling the same page mirrors once; a leader sell is `LEADER_SELL`; an
  unfollowed wallet is `NOT_FOLLOWED_WALLET`; a runaway price is
  `SLIPPAGE_EXCEEDED`; an HTTP-500 feed is an error and produces no signal; no
  followed wallets means no request at all; malformed rows are counted while the
  valid row still mirrors. The mock harness gained a `/data-api/trades` route.

#### Honest limits (unchanged)
- Entries only. A followed leader's **sell** is an explicit skip, not an
  implicit close — the module has no automated Polymarket exit.
- Mirroring is not filtered by `leaders.rs` leader-quality statistics; the
  operator chooses the wallet list.
- No live CLOB / data-API round-trip was executed against Polymarket: the tests
  run against the in-process mock, so the banner that live trading is
  unverified still stands.

### Backup, restore and durability (P1 batches 3–6, 2026-10-02)

#### BREAKING — contract version 1.0.0 → 2.0.0
- `GET /api/saas/backup/status` no longer returns `retention_configured`
  or `protection`. Both were hard-coded literals: the endpoint reported
  every tenant as protected while **nothing in this repository took a
  backup**. They are removed rather than deprecated because a deployment
  that is not backing anything up has no honest value to put in them.
  Replacement fields: `state`, `protected`, `offsite`, `pitr`,
  `rpo_estimate_seconds`, `rpo_basis`, `summary`.
  `crates/saas-sdk` is updated in the same change; a 1.x client breaks on
  this deliberately.

#### Added
- `scripts/backup-postgres.sh` — scheduled `pg_dump`, checksum, optional
  `age` encryption (fail-closed), retention prune after success only, and
  an append-only ledger record for **every** run including failures.
- `scripts/verify-backup-restore.sh` — restore drill into a throwaway
  database (checksum, `--exit-on-error`, migration high-water, required
  tables), `--check` for overdue drills, `--from-offsite` to drill the
  remote copy.
- `scripts/backup-offsite-sync.sh` — S3/rclone copy with post-upload
  verification; `BACKUP_OFFSITE_INCLUDE_PITR=true` also mirrors the base
  backups and WAL archive.
- Point-in-time recovery: `scripts/archive-wal.sh` (POSIX sh — it runs
  inside `postgres:16-alpine`, which has no bash), `backup-basebackup.sh`,
  `prune-wal-archive.sh`, `restore-pitr.sh` (`--verify`, `--check`), and
  `deploy/compose/docker-compose.pitr.yml`. RPO moves from the dump
  interval (up to 24h) to the WAL segment interval.
- `crates/server/src/ops/backup_ledger.rs` — derives the posture from the
  ledger on three independent axes (recoverable / off-site / PITR) with
  22 unit tests.

#### Changed
- `GET /api/saas/security/summary`: `custody_mode` now comes from
  `[signing].provider` and `audit_available` from whether the audit trail
  is DB-chained. `mfa_status` reports `not_supported` instead of
  `unknown` — there is no MFA implementation, and `unknown` implied there
  might be.

#### Removed
- `ops/backup_verification.rs` and `ops/restore_verification.rs`: unused
  in-memory models that persisted nothing. An unused "verification"
  module reads as evidence that verification happens.

### PROMPT 2–5 arc — multi-tenant SaaS completion (consolidated 2026-09-30)

#### PROMPT 5 — custody, billing, customer SaaS, buyer release (2026-09-30)
- **Custody**: REAL Vault-transit and AWS-KMS adapters
  (`server/src/custody/{vault,kms}/`; KMS SigV4 verified against the
  AWS-documented test vector, Ed25519 `EDDSA_SHA_512`; redacted
  credentials) wired through the provider registry behind
  `CUSTODY_PROVIDER` + `LIVE_CUSTODY=1`; guard-ordered sign boundary;
  HSM stays fail-closed unimplemented. P0 fix: custody rotation resolves
  the REAL profile (synthetic ids impossible). No live round-trip
  performed (GAP-002 narrows to live validation).
- **Billing**: authoritative `BillingView` behind
  `GET /api/saas/billing/status`; REAL Stripe/Paddle adapters
  (signature-verified, idempotent provider events); idempotent
  `POST /api/saas/checkout`; `GET /api/saas/invoices`;
  `GET /api/saas/usage/limits` fully rewritten to store-derived data
  (real subscription → plan, real usage totals, no-subscription →
  `plan_code:"none"` — acceptance criterion I).
- **Customer SaaS**: 21 authenticated `/api/tenant/*` routes + module
  controls + telegram binding; 8 customer pages under `/trading/*` +
  5 components + `lib/customer-trading-api.ts` (refuses paths outside
  `/api/tenant/*`).
- **Buyer release**: rebuild/integrity/parity/claims scripts + parity
  regression test; evidence docs (`CUSTODY-STATUS-2026`,
  `CURRENT-BUYER-STATE`, …); final acceptance audit A–T all PASS
  (criterion I and P fixed); full workspace 3312 passed / 0 failed /
  14 ignored; stale-documentation sweep + dated `docs/archive/AUDIT.md` remediation
  notes (§13.8, §14.6, §15.5, §16).

#### PROMPT 4 — the tenant execution boundary (2026-09-29/30)
- Tenant signing context + transaction metadata (`solana-kit`), with the
  fail-closed tenant broadcast guard at the executor; sniper/copy wired
  for tenant-scoped execution; tenant-local dedup/counters; server
  module factory with repository-backed sinks (proven against live
  PostgreSQL).
- Polymarket V3 + async surfaces (spec §A–D, as flat equivalents in
  `module-polymarket`): `exchange_v3.rs` (domain `v"3"`, `positionID`
  XOR `tokenID`), position orders, async commit/trade resolution
  (`tradeIDs`), backfill, async reconciliation, tenant context/executor;
  V2 regression green throughout.

#### PROMPT 3 — enterprise tenant isolation of the trading core (STEP 10)
- Tenant-scoped `trading_repository` (bot-core); authenticated tenant
  trading data plane (`/api/tenant/*`); nine atomic PK/arbiter swaps
  (migrations 0026–0034); cross-tenant attack program — 18 live-PG
  tests + 2 route-level tests through the real axum router.

#### PROMPT 2 — multi-tenant execution foundation (STEP 3)
- 72 planned files audited file-by-file (runtime registry incl. the
  dedicated reaper, tenant execution contexts, store surfaces); all
  green incl. PostgreSQL-backed suites; zero regressions.

### TASK 7B — SaaS product surface (2026-09-23)

Exactly 21 new source paths were added — 20 numbered files plus the tree's
`apps/control-plane/public/logo.svg` — and 5 existing files received the
minimal integration edits required for compilation/routing. No existing
public path, type or behaviour was changed.

#### Added — tenant web console (`apps/control-plane`, Next.js 15 App Router)
- `package.json` (dev/build/start/lint/typecheck scripts, no bloat),
  `tsconfig.json` (strict + `noUncheckedIndexedAccess` + `@/*` aliases),
  `next.config.ts` (env-driven API origin only; no secrets in client env).
- `src/app/layout.tsx` (metadata/providers/global styles), `src/app/page.tsx`
  (auth-aware landing: sign-in/sign-up when signed out, the shell when in).
- `src/lib/api.ts` — typed API client: every refusal becomes a typed
  `ApiError {kind, reason, status}`; the session token and tenant hint travel
  ONLY in headers (`Authorization`, `x-organization`), never in URLs.
- `src/lib/auth.ts` — session get/login/register/logout/refresh/expiry wired
  to the TASK 7A model; the token lives in tab memory only (no
  localStorage/sessionStorage/cookies); the tenant selector is restricted to
  the memberships the server itself reports.
- `src/components/AppShell.tsx` — fourteen sections (Dashboard, Bots,
  Orders, Positions, Risk, Accounting, Reconciliation, Workers, Wallets,
  Team, Audit, Billing, Usage, Settings); trading-truth sections call only
  endpoints that exist and explain the operator-console boundary when a
  tenant session is refused. No routes are invented.
- `src/components/TenantSwitcher.tsx` — the ONLY tenant chooser: the user's
  own organizations, no free-text organization id (the browser is never an
  authorization boundary).
- `src/styles/globals.css` (responsive + a11y: skip link, focus rings,
  semantic structure; no inline style blocks in components) and
  `public/logo.svg`.

#### Added — server SaaS layer (`crates/server/src/saas/`)
- `provider.rs` — the provider-neutral billing adapter boundary REUSING the
  TASK 7A `BillingProvider`/`Subscription` types (no competing abstraction):
  `BillingProviderAdapter` with a default HMAC webhook verification
  (`hex(HMAC-SHA256(secret, "{timestamp}.{body}"))`, ±300 s freshness,
  constant-time compare), a `ManualProvider` adapter that honestly has no
  checkout and no webhooks, a `ProviderRegistry`, and a redacted-`Debug`
  `WebhookSecret`.
- `billing_webhook.rs` — `POST /api/saas/billing/webhooks/:provider`:
  verify-signature → parse `{id,type,data}` → idempotency by durable
  provider event id (migration-0018 runtime records; process-local only
  without a database, documented) → whitelisted transitions
  (`plan.changed`, `subscription.payment_failed|renewed|canceled|expired`)
  through the existing TASK 7A domain methods → entitlements (via the plan
  assignment) → audit → 200 `applied|ignored|duplicate`. Invalid signature =
  401 with zero state change; unknown type = deterministic `ignored`;
  client-supplied status is never trusted; the accounting ledger is never
  touched.
- `openapi.rs` — `GET /api/saas/openapi.json`: stable `operationId`s, typed
  request/response schemas, `writeOnly` one-time secrets, no internal
  endpoint and no secret material in the document.
- `wallet_access.rs` — the tenant → wallet → strategy boundary:
  public-data-only bindings (no field exists for signing material), every
  answer = ownership ∧ live binding ∧ `wallet.manage` ∧ module entitlement;
  cross-tenant access is refused before existence is disclosed. Durable via
  the runtime-record store when PostgreSQL is attached.
- `export.rs` — `GET /api/saas/exports?kind=…`: seven deterministic,
  tenant-scoped sections (`profile`, `members`, `api_keys` as metadata only,
  `usage`, `subscription`, `wallets`, `audit` bounded at 500 rows), each
  audited; session rows, hashes and secrets are unrepresentable in the
  output.

#### Added — server security (`crates/server/src/security/`)
- `headers.rs` — CSP (no wildcard hosts; the dashboard's single inline
  script is the documented reason for `script-src 'unsafe-inline'`),
  `X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`,
  `Permissions-Policy`, HSTS when TLS, `Cache-Control: no-store` on `/api/*`.
  Appends headers only; never blocks the websocket upgrade.
- `websocket.rs` — `GET /api/saas/events`, the PRIMARY tenant event stream:
  session/API-key auth before the upgrade (401, no socket) or a browser
  first-frame auth (10 s window); tenant-scoped delivery (`saas.*` frames
  carry the organization; market-global frames pass); 60 s revalidation
  closes revoked/expired credentials with 1008. The legacy `/api/events`
  keeps its exact previous behaviour.

#### Added — documentation (`docs/`)
- `SAAS-PRODUCT.md`, `SAAS-SECURITY.md`, `SAAS-OPERATIONS.md` — describing
  ONLY implemented behaviour; both security and operations docs state
  explicitly that NO external security audit has been performed and no
  institutional production-readiness is claimed.

#### Changed (minimal integration edits)
- `crates/server/src/main.rs`: inline `mod security { … }` parent (keeps the
  mandated file tree — no extra `security/mod.rs`).
- `crates/server/src/api.rs`: one `route_layer` for the security headers.
- `crates/server/src/saas/mod.rs`: five `pub mod` declarations + route
  merges (openapi.json, webhooks, wallet-access, exports, saas events).
- `crates/server/Cargo.toml`: `hmac`, `sha2`, `hex` (already workspace deps
  used by bot-core) for webhook signature verification.
- `Cargo.lock` follows.

#### Verification
- Frontend: `tsc --noEmit` clean under `strict` +
  `noUncheckedIndexedAccess`; `next build` succeeds (types validated,
  static prerender).
- Backend: `cargo fmt --all --check` PASS; `cargo clippy -p sniper-suite
  --all-targets` — 0 warnings; new-file unit/integration tests: webhook
  idempotency & replay, signature tampering, WS auth resolution, wallet
  isolation & entitlement gate, export determinism & isolation, header set.
- Full workspace with the TASK-7A methodology (`cargo test --workspace -j 2
  -- --test-threads=1`, PostgreSQL 17.11 live): **1183 passed / 0 failed /
  1 ignored** across 51 test binaries (1153 → 1183).
- Environment note (pre-existing, not a TASK 7B change; `crates/core` is
  byte-identical to the previous deliverable): the three
  `db_integration` `audit_chain_*` tests verify the SHARED audit table and
  can transiently observe each other's deliberate tamper when run in
  parallel against one database; under the established
  `--test-threads=1` methodology (and in isolation) they are deterministic
  and green — 26/26.

#### Corrected (same-day continuation audit)

- The audit continuation (FILE 14/15 of the line-by-line pass) surfaced that
  the 7B contract, product doc and web console referenced four billing-read
  endpoints that the server never mounted (`/api/saas/plans`,
  `/api/saas/subscription`, `/api/saas/entitlements`, `/api/saas/usage/:period` —
  the TASK 7A store has the methods but 7A scoped its routes to
  identity/organizations/api-keys). Removed all four from
  `crates/server/src/saas/openapi.rs` (with their now-orphaned schemas) and
  from `docs/SAAS-PRODUCT.md`; the console's Billing and Usage sections now
  read the REAL deterministic exports (`?kind=subscription`, `?kind=usage`),
  and the contract's description states where billing/usage reads live.
  Every documented route now exists on the server. Gates re-run: fmt,
  clippy, `cargo test -p sniper-suite`, `tsc --noEmit`, `next build` — all
  green (20 operations remain in the public contract).

### TASK 7A specification conformance pass (2026-09-22)

#### Verified
- All 25 TASK 7A files were re-checked one by one against the phase spec:
  migration 0017 (12 tables, hash-only secrets), the tenant / membership /
  session / billing / provisioning / authorization domain modules, the
  server `saas/` boundary, vocabulary completeness (8 roles, 22+1
  permissions, 8-value decision set, 7 provisioning states, 4 plan tiers),
  and the A–L test matrix in `crates/core/tests/saas_control_plane.rs`.
- The SaaS/TASK-5 and SaaS/TASK-6 boundaries gained unit-level regression
  tests inside the authorization module itself: an `ALLOW` from the SaaS
  layer cannot move the TASK 5 global-risk verdict, and no authorization
  decision can renew, verify, or release a TASK 6 lease it does not hold
  (stale generations stay fenced after takeover).
- The durable restart test now also proves the API-key guarantees against
  real PostgreSQL: a key created before the restart still authenticates
  after it (hash-only lookup), a cross-replica revocation stops the key
  with the stable `api_key_revoked` reason, and an expired key stops with
  `api_key_expired`.

#### Verification
- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --workspace --all-targets -- -D warnings`: PASS.
- Full workspace (`CARGO_PROFILE_TEST_DEBUG=0 cargo test --workspace -j 2
  -- --test-threads=1`) with PostgreSQL 17.11 live: **1153 passed /
  0 failed / 1 ignored** across 51 test binaries; the ignored test is the
  opt-in replay fixture generator. Executed against PostgreSQL:
  `db_integration` 26/26, the copy two-replica mirror, both durable SaaS
  tests, and the A–L SaaS suite; Redis-dependent and explicitly
  live-network/broadcast gates self-skipped as designed.
- Full server suite: **49 passed / 0 failed**; bot-core: 349 unit tests
  green.

### File-by-file integrity pass (2026-09-22)

#### Verified
- The canonical tree was re-inventoried file by file (342 files): every Rust
  `mod`, `#[path]`, `include_str!`, and `include_bytes!` declaration resolves
  (209 Rust files, zero missing module files; the three
  `tests/common/mod.rs` harnesses are declared by their integration tests),
  all 7 workspace members exist, all 18 migrations are contiguous
  `0001`–`0018`, no `TODO`/`FIXME`/`todo!()`/`unimplemented!()`/placeholder
  markers remain in code or config, no tracked file is empty, and all release
  scripts are executable.
- Completion and limitation documentation was re-synchronised with the
  current evidence (`docs/TESTING.md`, `docs/EVIDENCE-INDEX.md`,
  `docs/BUYER-DUE-DILIGENCE.md`, `docs/FINAL-KNOWN-LIMITATIONS.md`,
  `docs/REPOSITORY-MAP.md`, `docs/DELIVERY-MANIFEST.md`): the historical
  537-test counts are now explicitly dated, and the current 1028-test
  PostgreSQL-verified state is recorded where a reader looks first.
- `release-manifest.json` gained the integrity-pass record; documented counts
  now match the tree (342 files, 18 migrations, 63 docs).

#### Verification
- `cargo fmt --all -- --check`: PASS.
- `cargo check --workspace`: PASS.
- `cargo clippy --workspace --all-targets -- -D warnings`: PASS.
- `scripts/verify-delivery.sh`: **7 PASS / 0 FAIL** (342 files, 18
  migrations, 63 docs).
- Workspace test evidence stands at **1028 passed / 0 failed / 1 ignored**
  with PostgreSQL 17.11 from the SaaS durability pass earlier the same day;
  this pass changed documentation and metadata only, so that run remains the
  current code evidence.

### SaaS durability completion (2026-09-22)

#### Added
- Migration `0018_saas_runtime_records.sql` and a PostgreSQL repository for
  users, organizations, memberships, sessions, tenant API keys, plans,
  subscriptions, entitlements, usage events, and provisioning jobs.
- PostgreSQL-gated restart and replica tests for the durable SaaS projection.

#### Fixed
- Production `SaasStore` reads now use PostgreSQL as the authority; runtime
  identities, revocations, usage idempotency, and provisioning request keys
  therefore survive restarts and are shared between replicas.
- Subscription assignment and replacement of plan-derived entitlements now
  commit atomically. Plan catalogue seeding is restart-safe and race-safe.
- Release migration checks and metadata now cover contiguous `0001` through
  `0018`.

#### Verification
- PostgreSQL 17.11: 26/26 core database integration tests passed.
- Server: 49/49 tests passed, including the PostgreSQL-gated all-record
  two-replica test and durable-store restart/atomic-plan test.
- Full workspace: **1028 passed / 0 failed / 1 ignored** with PostgreSQL
  17.11; the ignored test is the opt-in replay fixture generator.
- Workspace check and all-target Clippy with `-D warnings`: passed.

### TASK 7A completeness and repository-integrity pass (2026-09-22)

#### Fixed
- Restored six files omitted from the canonical `sniper-suite/` tree:
  `docs/archive/AUDIT.md`, `docs/{DELIVERY-MANIFEST,EVIDENCE-INDEX,FINAL-DELIVERY,
  FINAL-RELEASE-AUDIT,FORENSIC-FILE-INVENTORY}.md`. This repairs every
  broken handover path and brings the manifest's 63-document count back in
  sync with the tree.
- The deployment organization was described as startup-created but was never
  created. Startup now seeds it before the API is served, so legacy
  deployment credentials can use `/api/saas/*` as documented.
- Human platform administrators could not actually cross tenant boundaries:
  middleware required a membership in the target tenant before it could
  construct platform scope. A persisted `platform_admin` user now receives a
  genuine platform context for the path/header target; ordinary users still
  require exact membership and receive the same non-enumerating refusal.
- Tenant API-key creation compared permission-set *lengths*, which can miss
  different privileges of equal cardinality. Creation now proves the
  requested effective permission set is a subset of the creator's effective
  set, rejects platform roles, unknown scopes, and empty labels.
- Release migration checks now cover contiguous `0001` through `0017` and no
  longer print `0017` as octal `0015`. Delivery/release scripts are executable.
- Formatted the previously unformatted TASK 7A files and resolved every new
  Rust 1.98.1 `clippy -D warnings` finding without changing trading logic.

#### Verification
- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --workspace --all-targets -- -D warnings`: PASS.
- `cargo test -p bot-core -p sniper-suite -j 1 -- --test-threads=1`:
  **492 passed / 0 failed** (all directly changed core/server surfaces).
- `scripts/verify-delivery.sh`: **7 PASS / 0 FAIL**, 63 docs, 17 migrations.
- A full all-crate test link was attempted; the sandbox's 25 GB filesystem
  filled while linking the Solana integration binaries. This is recorded as
  an environment limit, not converted into a passing claim. The unchanged
  staking host suite had already passed 71/71 in this audit session.
- Known boundary kept explicit: migration 0017 defines durable SaaS tables,
  but the current server `SaasStore` adapter remains in-process memory and is
  not yet wired to PostgreSQL; runtime SaaS identities do not survive restart.

### HA — TASK 6 integration completeness pass (2026-09-22)

Audit of the TASK 6 layer against its own specification. Two integration
gaps found and closed; no behaviour removed.

#### Fixed
- `crates/server/src/main.rs` — **the cluster-singleton jobs still ran
  unleased on every replica.** The venue/chain reconciliation sweep
  (`RecoveryWorker`), the hourly retention housekeeping (`run_maintenance`)
  and the periodic position re-verification sweep now run as fenced
  `LeasedWorker`s under the `reconciliation`, `recovery` and `state_sync`
  leases, joining `accounting_maintenance` — four leased singletons. Two
  replicas can no longer race on the same reconciliation claim, delete the
  same retention rows, or enqueue the same position check N times. The
  three remaining unleased loops (reconciliation-backlog snapshot,
  runtime-flag sync, position-book sync) are per-worker local views by
  design and stay per-worker.
- `crates/module-copy/src/feeds.rs` — **the copy poll loop re-seeded its
  cursor with "newest signature now" on every start**, which silently
  skipped every leader trade that happened while the process was down. It
  now resumes each wallet from its durable `copy_logs:<wallet>` cursor and
  advances that cursor after each batch (warm-up seeding is kept only for a
  wallet with no durable position, so a brand-new wallet does not replay its
  history).
- `crates/module-polymarket/src/ws.rs` — **the authenticated user channel
  had no durable position.** It now continues a local delivery counter from
  the `polymarket_user` cursor across process lives, suppresses a replayed
  delivery and records a skipped delivery as a `FeedGap` instead of letting
  it vanish (the fill journal remains the money-level authority).
- Test: `feed_wiring_shapes_survive_a_restart` (opaque per-wallet cursor
  resumes and keeps scopes independent; the sequenced channel cursor
  continues its numbering and reports the gap).
- Docs re-synchronised: `HA-ARCHITECTURE.md` §4 (which singleton jobs are
  leased) and §6 (which feeds are wired and why the other three are not),
  `DISTRIBUTED-OPERATIONS.md` §6b, `FEATURE-TRACEABILITY.md`, `TESTING.md`,
  `release-manifest.json`.

#### Verification
`cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets
-- -D warnings` clean; `cargo test --workspace -j 2 -- --test-threads=1`
**1026 passed / 0 failed / 1 ignored across 50 binaries** (was 1025);
`scripts/verify-delivery.sh` 7 PASS / 0 FAIL (313 files, migrations
0001–0016, 63 docs).

### HA / crash recovery / distributed reliability — TASK 6 (2026-09-22)

One trading system, several workers, one durable state: crash-safe,
deterministic recovery, distributed ownership with fencing, no duplicate
execution, no silently lost events. No new strategy, no new venue; the
TASK 1–5 engines are unchanged except where they needed to become
recoverable/distributed.

#### Added
- `crates/core/src/ha/` — the reliability substrate, one concern per file:
  `worker.rs` (worker identity, registration, heartbeat, the 9-state
  machine `starting → recovering → ready ⇄ running ⇄ degraded`,
  `lease_lost`, `recovery_required`, `draining`, `stopped`; HA modes),
  `lease.rs` (singleton ROLE leases — reconciliation, recovery,
  accounting maintenance, state sync, one per feed — with strictly
  increasing fencing `generation`s and the typed `FenceError`),
  `cursor.rs` (durable feed cursors with duplicate suppression, gap
  detection that is never silently skipped, and deliberate replay),
  `recovery_plan.rs` (the PURE §5/§6 matrices: 12 crash boundaries × 8
  order situations → exactly one deterministic action, and no action that
  resubmits), `store.rs` (`HaStore` contract + `MemoryHaStore` with the
  same atomicity), `runtime.rs` (`HaRuntime`: registration, heartbeat,
  lease guards, `guarded` fenced execution, cursors, the readiness verdict,
  graceful shutdown), `metrics.rs`, `audit.rs`.
- `crates/core/migrations/0016_ha_workers_leases_cursors.sql` — additive:
  `ha_workers` (+ `ha_worker_events`), `ha_leases` (+ `ha_lease_events`,
  fencing generations, one-statement atomic acquisition), `ha_cursors`,
  `ha_feed_gaps`, `ha_recovery_records`.
- `crates/core/src/db/ha.rs` — `HaRepo` over 0016; the acquisition is ONE
  `INSERT … ON CONFLICT DO UPDATE … WHERE expired OR released OR self`, so
  two workers racing cannot both win; renew / release / verify are
  compare-and-set on `(role, holder, generation)`; `now()` exposes the
  shared database clock every liveness comparison uses.
- `crates/server/src/ha.rs` — `DbHaStore`, `attach`, `register_and_recover`
  (journals one deterministic action per unfinished order at startup, plus
  ledger / cursor scope records), `spawn_heartbeat` (heartbeat + stale
  survey + readiness refresh), `LeasedWorker` (acquire → renew → **fence
  before every tick** → step down on loss → release on exit), `shutdown`.
- `GET /api/ha` — worker identity / generation / state / readiness with
  reasons, held roles, the cluster registry with heartbeat ages, all leases
  with holder / generation / expiry, cursors with lag, unresolved gaps and
  recent recovery records.
- `[ha]` configuration: `mode` (`single` / `active_passive` /
  `active_active`), `heartbeat_secs`, `heartbeat_timeout_secs`,
  `role_lease_secs`, `required_roles`; validation refuses an unknown mode,
  an unknown role and a clustered mode without `[database].enabled`.
- Tests: `crates/core/tests/ha_distributed.rs` (17 offline tests against
  real `AppState` workers sharing one store, including the critical proof —
  the same execution event reaching two workers yields exactly one
  execution, one order intent and one ledger effect), 37 unit tests in
  `ha/*`, 4 `[ha]` config tests and a server probe test for the new
  `worker` readiness component.
- Docs: `docs/HA-ARCHITECTURE.md`, `docs/DISTRIBUTED-OPERATIONS.md`,
  `docs/CRASH-RECOVERY.md`; `REPOSITORY-MAP.md`, `FEATURE-TRACEABILITY.md`,
  `BACKUP-RESTORE.md`, `TESTING.md`, `API.md`, `release-manifest.json`,
  `scripts/verify-delivery.sh` (3 more required docs, migrations 0001–0016)
  updated.

#### Changed
- `crates/core/src/state.rs` — `AppState` owns an `HaRuntime`
  (`state.ha()`), built from `[ha]`; the server attaches the durable store
  before registration and recovery.
- `crates/server/src/main.rs` — HA store attached before restore; worker
  registered and recovery journaled right after the TASK 5 ledger recovery;
  heartbeat loop; the accounting maintenance pass now runs as a
  lease-guarded, fenced `LeasedWorker` (exactly one worker in the cluster);
  a dedicated `ha-drain` shutdown phase releases leases and persists cursors
  before the pumps flush.
- `crates/server/src/obs.rs` — the readiness probe gained a `worker`
  component: a worker that has not registered, has not finished recovery,
  lost a required lease (re-verified against the store, never from cache) or
  has an unhealthy dependency never reports READY.
- `crates/server/src/accounting.rs` — the unleased maintenance loop was
  replaced by the leased one; `maintenance_tick` is now that job's body.

#### Verification
`cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets
-- -D warnings` clean; `cargo test --workspace -j 2 -- --test-threads=1`
green; `scripts/verify-delivery.sh` 7 PASS / 0 FAIL (313 tracked files,
migrations 0001–0016, 63 docs). No live venue, funded wallet, database or
multi-host cluster was used — nothing here is a claim of safety,
profitability or institutional production readiness.

### Global risk + accounting — TASK 5 completeness pass (2026-09-22)

File-by-file audit of the TASK 5 layer against the specification. One gap
found and closed; no behaviour removed.

#### Fixed
- `crates/core/src/accounting/reconcile.rs` — **the order layer was missing
  from accounting reconciliation.** Spec §5 requires reconciliation between
  *orders*, fills, ledger and positions; the engine compared trades,
  positions, events and pending ids only, so a `Filled` / `PartiallyFilled`
  OMS order whose fill never reached the ledger (a module fill site failing
  to submit, a crash between the venue fill and the ledger write) produced
  no finding unless a module trade record also existed. `ReconInputs` now
  carries `orders`; an order that reports money moved and that no ledger
  event references — by correlation id (the OMS order id the modules stamp),
  venue signature, external id, or through a module trade naming it
  (`oms=<id>`) — is reported as `unresolved_financial_event` (or
  `missing_ledger_entry` when its trade exists and is itself unbooked).
  Intent-only states (created / validated / queued / submitted / accepted /
  failed / cancelled / expired / unknown / reconciled) are never reported:
  the ledger books fills, not intents. A ledger event whose correlation id
  names a known order is no longer an orphan.
- `AccountingFinding` gained `order_id` (part of the finding identity
  digest and of the audit line); migration `0015` gained the matching
  `accounting_recon_findings.order_id` column and
  `crates/core/src/db/accounting.rs` writes / reads it.
- `crates/server/src/accounting.rs` — the maintenance pass feeds the last
  5,000 OMS orders alongside the positions and trades.
- Tests: `filled_orders_without_a_ledger_event_are_reported`,
  `a_filled_order_matched_by_correlation_signature_or_trade_is_in_sync`,
  `a_ledger_event_explained_only_by_its_order_is_not_an_orphan` (unit),
  `the_order_layer_is_reconciled_against_the_ledger` (integration, against a
  real `OrderManager`), plus an `order_id` round-trip assertion in the gated
  PostgreSQL suite.
- Docs re-synchronised: `ACCOUNTING-LEDGER.md` §7 (four-layer diagram and
  the order rule), `RISK-OPERATIONS.md` §5 (operator response for an
  order-layer finding), `GLOBAL-RISK.md`, `FEATURE-TRACEABILITY.md`,
  `TESTING.md`, `REPOSITORY-MAP.md`, `release-manifest.json`.

#### Verification
`cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets
-- -D warnings` clean; `cargo test --workspace -j 2 -- --test-threads=1`
**966 passed / 0 failed / 1 ignored across 49 binaries** (was 962);
`scripts/verify-delivery.sh` 7 PASS / 0 FAIL (297 files, migrations
0001–0015, 60 docs).

### Global risk + accounting / ledger — TASK 5 (2026-09-21)

One authoritative global risk and accounting layer over the TASK 1–4
engines. No new bot, no new venue, no strategy change; the existing
`RiskEngine`, OMS, execution ledger, reconciliation and recovery paths are
kept and extended. Every new limit defaults to off, so an unconfigured
suite behaves as before.

#### Added
- `crates/core/src/global_risk/` — `GlobalRiskEngine` (`engine.rs`): the
  ONE portfolio-level decision `RiskEngine::check_entry` takes first (step
  2b) before the module checks — process / venue / strategy kill switches,
  reference-rate presence (fail closed), `max_open_positions`,
  `max_order_notional_ref`, portfolio / wallet / venue / strategy / asset
  exposure caps, `max_daily_loss_ref`, `max_drawdown_ref` /
  `max_drawdown_pct`; 14 closed `GlobalRejectReason`s and a journaled
  `DecisionSnapshot` (`decision.rs`); per-venue / per-strategy
  `KillSwitches` (config-pinned or operator-engaged, durable, restored on
  start; `kill_switch.rs`); `RiskStore` + `MemoryRiskStore` (`store.rs`);
  `global_risk_*` metrics; `global.risk.reject` / `global.kill_switch.*`
  audit actions.
- `crates/core/src/accounting/` — the global ledger: typed
  `AccountingEvent` (fill, fee, settlement, deposit, withdrawal, transfer,
  funding adjustment, correction) with the deterministic `event_id` = ONE
  idempotency identity (`event.rs`); balanced double-entry postings per
  event (`posting.rs`); `PositionBook` aggregation per module / venue /
  wallet / strategy / asset / quote / mode with average-cost realized PnL,
  fees and exposure (`book.rs`); `GlobalLedger::submit` — validate, dedup,
  post, book, journal, audit under one lock, pending queue when the journal
  is unavailable (`ledger.rs`); `PortfolioView` in reference units with
  per-venue / wallet / strategy / asset / module slices, utilization and
  `missing_rates` (`view.rs`); `LedgerStore` + `MemoryLedgerStore`
  (`store.rs`); accounting reconciliation with 8 finding kinds that are
  reported, never repaired (`reconcile.rs`); replay-safe restart recovery
  with gaps reported (`recovery.rs`); `global_ledger_*` /
  `global_portfolio_*` metrics; `global.ledger.* / global.position.* /
  global.recon.* / global.recovery.*` audit actions.
- `crates/core/src/db/accounting.rs` — `AccountingRepo` over migration
  `0015_global_risk_accounting.sql` (`ledger_events`, `ledger_postings`,
  `global_positions`, `global_risk_decisions`, `kill_switches`,
  `kill_switch_events`, `accounting_recon_findings`; additive only). The
  event + postings insert is one transaction, idempotent on the event id.
- `crates/server/src/accounting.rs` — `DbLedgerStore` / `DbRiskStore`,
  startup `attach` + `recover` (kill switches, ledger rebuild against the
  restored positions, one reconciliation pass, gauges), periodic
  maintenance loop (`accounting_reconcile_interval_secs`).
- API: `GET /api/accounting/portfolio`, `GET|POST /api/accounting/events`
  (operator-entered deposits / withdrawals / transfers / funding / fees /
  corrections through the same ledger door; fills refused), `GET
  /api/accounting/findings`, `GET /api/risk/global`, `POST
  /api/risk/kill-switch` (venue / strategy scopes).
- `[global_risk]` configuration section (`config.rs::GlobalRiskConfig` +
  `validate_global_risk`, `config.toml.example`): `reference_asset`,
  `reference_rates`, `capital_base_ref`, the limits above,
  `killed_venues`, `killed_strategies`, `accounting_reconcile_interval_secs`.
- `EntryRequest.wallet` / `EntryRequest.strategy` (attribution for the
  global layer); `RiskCode::{GlobalKillSwitch, GlobalExposure,
  GlobalDailyLoss, GlobalDrawdown, GlobalUnavailable}`;
  `AppState::ledger()`, `AppState::global_risk()`, `AppState::marks()`;
  `Ord` on `BotModule`, `Venue`, `ExecutionMode`.
- Tests: `crates/core/tests/global_risk_accounting.rs` (18), 37 unit tests
  in the new modules + 3 config tests, `db_integration.rs::
  global_ledger_repo_round_trips_and_is_idempotent` (gated), 2 API tests,
  ledger assertions in `module-sniper/tests/concurrency.rs`,
  `module-copy/tests/dedup_ordering.rs`,
  `module-polymarket/tests/order_pipeline.rs`.
- Docs: `docs/GLOBAL-RISK.md`, `docs/ACCOUNTING-LEDGER.md`,
  `docs/RISK-OPERATIONS.md`; `REPOSITORY-MAP.md`,
  `FEATURE-TRACEABILITY.md`, `TESTING.md`, `API.md`, `MODULES.md`,
  `BACKUP-RESTORE.md`, `release-manifest.json`,
  `scripts/verify-delivery.sh` (3 more required docs) updated.

#### Changed
- `module-sniper/src/{entry,exit}.rs`, `module-copy/src/{mirror,exit}.rs`,
  `module-polymarket/src/lifecycle.rs` — every fill site submits one typed
  `fill_event_for_trade(..)` to `state.ledger()` after the module's own
  idempotency and position update (signature / venue fill id / paper
  reference as the identity; intent / OMS order id as the correlation).
  Modules never touch the book or the journal.
- `module-sniper/src/{entry,replay}.rs`, `module-copy/src/event.rs`,
  `module-polymarket/src/pipeline.rs` — `EntryRequest` now carries the
  wallet and the strategy label (`sniper`, `copy:<leader>`, the Polymarket
  strategy); `from_risk_code` maps the new global codes onto the existing
  reject vocabularies.
- `crates/core/src/risk.rs` — `check_entry` step 2b calls the global
  engine; `is_exposure_limit` includes the global exposure / daily-loss /
  drawdown codes.
- `crates/core/src/state.rs` — `AppState::new` constructs the ledger and
  the global engine (memory journals until the server attaches PostgreSQL);
  `update_config` re-applies `[global_risk]` to the running engine.

#### Verification
`cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets
-- -D warnings` clean; `cargo test --workspace -j 2 -- --test-threads=1`
green (counts in `release-manifest.json`); `scripts/verify-delivery.sh` 7
PASS / 0 FAIL. No live venue, funded wallet, database or price feed was
used; nothing here is a claim of safety or profitability.

### Polymarket engine — module layout aligned with TASK 1–3 (2026-09-21)

Structure only — no behaviour change, no new features, no public API
change. `crates/module-polymarket/src/lib.rs` (3,892 lines: engine,
lifecycle, reconciliation, recovery, journal, metrics, audit, funding and
venue session in one file) is split into one file per concern, the layout
`module-copy` already uses. Every function body was moved verbatim; the
only code edits are visibility (`pub(crate)` where a sibling file now calls
a helper) and the repeated inline metric registrations, which now go
through one helper per series in `metrics.rs` (same names, help texts and
labels — `/metrics` output is unchanged).

#### Added
- `module-polymarket/src/discover.rs` — `scan_once`, `discover`,
  `quotes_for`, `process_market`, `build_signal`.
- `module-polymarket/src/pipeline.rs` — `process_signal`, `run_pipeline`,
  `sign_signal`, `post_live`, `record_outcome`, `PipelineCtx`, the
  in-flight guard, `new_tracked`.
- `module-polymarket/src/lifecycle.rs` — `apply_observation`, `book_fill`,
  `poll_orders_once`, `apply_user_event`, `cancel_tracked_order`,
  `cancel_all_tracked`, `finish_locally`, `confirm_fill_and_kill_quantity`,
  tracker-map and OMS-transition helpers, `TERMINAL_RETENTION_SECS`.
- `module-polymarket/src/reconcile.rs` — `ReconKind`, `ReconFinding`,
  `reconcile_once`.
- `module-polymarket/src/recovery.rs` — `RecoveryAction`, `RecoveryReport`,
  `recover_after_restart`.
- `module-polymarket/src/funding.rs` — `CollateralSnapshot`,
  `available_collateral`, `read_collateral`, `ensure_live_funding`,
  `resolve_sizing_balance` (+ its five unit tests), `PAPER_USDC_BALANCE`,
  `COLLATERAL_CACHE_TTL_SECS`.
- `module-polymarket/src/store.rs` — the former inline `store` module
  (`PolyStore`, record re-exports, `MemoryPolyStore`) plus `journal_order`
  and the in-memory journal unit test. The path `module_polymarket::store::*`
  is unchanged.
- `module-polymarket/src/metrics.rs` — one helper per `poly_*` series (and
  the two shared `bot_*` families the engine feeds), the series table,
  `publish_gauges`, `QUOTE_AGE_BUCKETS_MS`.
- `module-polymarket/src/audit.rs` — `AUDIT_ACTOR`, `PolyBot::audit`,
  `sanitize`, the `poly.*` action vocabulary.
- `module-polymarket/src/venue.rs` — `order_status`, `ensure_api_key`,
  `authed_client`, `spawn_heartbeat`, `cancel_all`, `flatten`.

#### Changed
- `module-polymarket/src/lib.rs` — now holds the crate docs (with a module
  map), module declarations, root re-exports (`ReconKind`, `ReconFinding`,
  `RecoveryAction`, `RecoveryReport`, `CollateralSnapshot`, `AUDIT_ACTOR` —
  every previously public path still resolves), `PolyBot` + constructor /
  builders / accessors and the run loop (586 lines).
- `docs/POLYMARKET-ENGINE.md` §2, `docs/REPOSITORY-MAP.md`,
  `docs/FEATURE-TRACEABILITY.md`, `release-manifest.json` — component map,
  tree and counts (272 tracked files under `sniper-suite/`) re-synchronised.

#### Verification
`cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets
-- -D warnings` clean; `cargo test --workspace -j 2 -- --test-threads=1`
901 passed / 0 failed / 1 ignored (unchanged: the same 94 unit tests now
run from `funding::tests`, `store::tests` and the root `tests` module; 53
integration tests unchanged); `scripts/verify-delivery.sh` 7 PASS / 0 FAIL.

### Polymarket engine — TASK 4 verification pass (2026-09-21)

Buyer-grade line-by-line verification of the TASK 4 engine. No new
features; four accounting/confirmation gaps found in the order lifecycle
were closed, each with a regression test.

#### Fixed
- `module-polymarket/src/orders.rs` — `TrackedOrder::apply_venue`: a venue
  `matched` for a **fill-and-kill (`FAK`)** order no longer books the whole
  order size. FAK reports `matched` for any non-zero fill and kills the rest,
  so the killed remainder was being fabricated into a fill (position and
  ledger over-booked). Now: an explicit `size_matched` closes the order at
  exactly that quantity (`filled`; `cancelled` when zero), a status-only
  `matched` (the `POST /order` answer) books nothing and leaves the order
  open, venue-acknowledged, until a poll / user-channel trade / reconciliation
  reports the quantity. `GTC`/`GTD`/`FOK` semantics are unchanged (those types
  report `matched` only once everything matched). New helpers
  `is_fill_and_kill`, `venue_acknowledged`, `remember_trade`; unit test
  `fak_matched_never_fabricates_the_killed_remainder`.
- `module-polymarket/src/lib.rs` — after a FAK `matched` POST answer the
  pipeline reads `GET /data/order` once for the quantity
  (`confirm_fill_and_kill_quantity`); the poll and reconciliation
  "absent from venue" paths distinguish orders the venue never acknowledged
  (`marked_failed`) from acknowledged ones (`marked_unknown`) using the last
  venue status instead of the local state alone; poll / reconciliation /
  cancel observations pass the venue's `size_matched` as reported
  (`ClobOrder::size_matched_opt`, new) so a missing field is "not reported",
  never a fabricated zero, and an open-list row without a size is not a
  `matched_size_mismatch`.
- `module-polymarket/src/lib.rs` — **cancel confirmation.** A `DELETE /order`
  answer that names neither `canceled` nor `not_canceled` (empty body /
  unrecognised shape) was treated as a confirmed cancel, closing the order
  locally while it could still be live on the venue — invisible to polling
  (terminal) and to orphan detection (still tracked). Now only the `canceled`
  list confirms; an unrecognised answer triggers a `GET /data/order` re-read
  applied through the lifecycle machine (`cancelled`/`expired` → closed with
  the partial fill kept; still `live` → stays open and is retried; absent →
  left to the poll's "vanished" path). `cancel_all` (kill switch) closes only
  the ids the venue lists as cancelled; orphan cancels in reconciliation
  report `cancelled` / `cancel_refused` / `cancel_unconfirmed` /
  `cancel_failed` (metric `poly_cancel_total{reason="recon"|"cancel_all"}`).
  Integration tests `unrecognised_cancel_answer_is_never_a_confirmation`,
  `fak_matched_books_only_the_venue_reported_quantity`;
  `cancel_all_reflects_the_venue_wipe_locally` now also proves an
  unconfirmed order stays open until venue truth closes it.
- `module-polymarket/src/lib.rs` — **fill replays after a restart.** The
  in-memory `booked_trade_ids` list is lost on restart, so a user-channel
  `trade` re-emitted after the restart (`MINED`/`CONFIRMED` for a trade booked
  before it) advanced the local cumulative even though the durable `poly_fills`
  row stopped the ledger from booking it again — leaving the tracker ahead of
  the venue. `apply_observation` now applies observations on a copy and
  commits only when the fill journal accepted the fill: a per-trade replay is
  discarded (cumulative, state, position and OMS untouched; trade id
  remembered), a cumulative catch-up whose fill row already exists still
  advances the snapshot to venue truth without re-booking (`book_fill` returns
  whether it booked). Integration test
  `fills_replayed_after_restart_are_booked_once`.
- `module-polymarket/src/orders.rs`, `src/ws.rs`, `src/lib.rs` — **per-trade
  deltas vs polled cumulatives.** A user-channel `trade` whose fill a poll had
  already captured (the channel was reconnecting; first sighting = the
  `MINED` re-emission) was booked again as `size_matched + delta`.
  `TrackedOrder` now keeps `trade_matched` (sum of distinct per-trade deltas
  seen in this process) and books only its excess over the reported
  cumulative; cumulative observations carry `associate_trades`
  (`VenueObservation::associate_trades`, parsed from `GET /data/order`, the
  open list and — new field — `UserEvent::Order`) which are remembered as
  booked ids and re-base `trade_matched`, so new trades still book
  immediately while poll-captured ones are no-ops. Unit test
  `late_trade_events_after_a_poll_are_never_booked_twice`; integration test
  `trade_events_a_poll_already_captured_are_not_booked_twice`. The existing
  `trade_deltas_accumulate_and_replays_are_ignored` now asserts the
  corrected semantics (a late trade books the excess only; a distinct-trade
  sum beyond the order size is still a lifecycle error).

#### Changed
- `module-polymarket/src/lib.rs` — the restart-recovery log's `cleaned`
  count includes `failed_unsent`; `post_live` doc comment de-duplicated; the
  run loop's `Tick::User` arm boxes the event (`UserEvent::Order` grew by
  `associate_trades`; clippy `large_enum_variant`).
- `module-polymarket/tests/common/mod.rs` — mock venue gained
  `CancelBehaviour::Unrecognised` (`{}`), `sign_for` (derives the venue
  order id the engine will use so a test can script the venue's answer before
  the POST) and `set_order_with_trades` / `venue_order_with_trades`
  (`associate_trades` payloads); `tests/crash_recovery.rs::journal_row`
  journals the venue status the engine actually writes for each state.
- `docs/POLYMARKET-ENGINE.md` (§8.1, §8.2 incl. replay semantics, §8.4,
  §9, §12 metrics, §13 test map, §14 FAK limitation),
  `docs/POLYMARKET-OPERATIONS.md` (FAK first-run check, cancel semantics),
  `docs/POLYMARKET-RECOVERY.md` (replayed fills, `cleaned` count,
  reconciliation actions), `docs/TESTING.md`, `release-manifest.json`.

#### Verification
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --
  -D warnings`: clean.
- Workspace: 901 passed / 0 failed / 1 ignored (`cargo test --workspace --
  --test-threads=1`, 48 binaries); module-polymarket 94 unit + 53
  integration; server 34.

### Polymarket engine — TASK 4 completeness pass (2026-09-21)

Follow-up that closes the gaps a repository-wide audit found after TASK 4:
positions were the one Polymarket artefact never checked against the chain,
one signing misconfiguration was only caught by the venue, and several
repository documents still described the tree as it was before TASK 1–4.

#### Added
- `server/src/recon.rs` — `PolymarketPositionTruth` (claim kind
  `polymarket_position`): every open LIVE Polymarket position is re-verified
  against the funder's settled outcome-token balance (CTF ERC-1155
  `balanceOf` via the existing `module_polymarket::ctf` reader, six
  decimals) through the shared reconciliation engine. The Solana position
  source's outcome handling was hoisted unchanged into
  `settle_position_outcome` / `flag_position` / `fills_for_position` so both
  venues share ONE correction policy (flags; fill-justified corrections
  only). A non-terminal Polymarket OMS order on the token counts as
  "execution in flight"; a failed read retries and is never a zero
  (`bot_external_state_read_errors_total{source="polygon_ctf"}`).
  `PolymarketOrderTruth::position_truth()` shares the read-only `PolyBot`
  handle. Unit test: `ctf_observation_uses_six_decimals_and_never_wraps`.
- `server/src/main.rs` — the periodic position recheck
  (`recovery.position_recheck_interval_secs`) now enqueues
  `polymarket_position:<id>` for live Polymarket positions (only when
  `[polymarket].ctf_rpc_url` is configured; `Venue::Paper` still skipped)
  instead of skipping them; startup-gate attribution treats the kind like
  `position` (symbol entry-gate) and `modules_for_recon_kind` maps it to
  Module 3 only (tests extended).
- `module-polymarket/src/orders.rs` — `sign_order_bundle` refuses
  `signature_type = 0` with a `funder_address` that is not the signing key's
  address (`SIGNING_FAILED` before any live POST; types 1–3 unchanged). Unit
  test `eoa_signing_refuses_a_funder_that_is_not_the_signer`.

#### Changed
- `docs/REPOSITORY-MAP.md` — tree and counts now describe the current
  repository (14 migrations, 95 src + 38 test files, 19 replay fixtures,
  57 docs, 262 tracked files; the historical frozen-package table is kept).
- `.env.template` — Polymarket secret env names
  (`POLYMARKET_PRIVATE_KEY` / `POLYGON_PRIVATE_KEY`, `POLY_API_*`).
- `docs/ARCHITECTURE.md`, `docs/SECURITY.md`, `docs/OPERATIONS.md`,
  `docs/BACKUP-RESTORE.md`, `docs/RECONCILIATION.md`, `docs/MODULES.md`,
  `docs/TESTING.md`, `docs/POLYMARKET-ENGINE.md`,
  `docs/POLYMARKET-OPERATIONS.md`, `docs/POLYMARKET-RECOVERY.md` — module
  rows, secret handling, failure modes, durable tables (0012–0014), the new
  claim kind and the position re-verification path.

#### Verification
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --
  -D warnings`: clean.
- Workspace: 895 passed / 0 failed / 1 ignored (`cargo test --workspace --
  --test-threads=1`, 48 binaries); module-polymarket 92 unit + 49
  integration; server 34.

### Polymarket trading engine — TASK 4 (2026-09-21)

Module 3 extended into a staged, deterministic Polymarket engine on top of
the existing CLOB/Gamma clients, the CLOB V2 EIP-712 signer, the collateral
and CTF readers and the two shipped strategies. Full reference:
`docs/POLYMARKET-ENGINE.md`; runbook: `docs/POLYMARKET-OPERATIONS.md`;
crash/restart procedure: `docs/POLYMARKET-RECOVERY.md`. Paper remains the
default; nothing here is a claim of safety or profitability.

#### Added
- `module-polymarket/src/orders.rs` — `OrderSignal` (frozen intent) with a
  semantic `intent_key` (market, token, side, price on the venue tick, size
  on the 0.01 grid, order type, expiry, mode; `created_at` excluded),
  `PolyStage` (17 stages), 36 machine-readable `RejectReason` codes,
  `LocalOrderState` machine with checked transitions, `VenueOrderState`
  parsing, `TrackedOrder::apply_venue` (cumulative-fill accounting: deltas
  only, over-fill refused, `trade_id` booked once, stale lower cumulatives
  ignored), deterministic `fill_id`s.
- `module-polymarket/src/lib.rs` — `PolyBot::process_signal` pipeline
  (validate → market/quote gates → exposure → size → **the one risk
  decision** → collateral verification → OMS idempotency → fenced ownership
  permit `poly:entry:<token>` → sign → POST), `process_market`,
  `build_signal`, `ingest_quote`; live lifecycle: `poll_orders_once`
  (status poll + TTL / GTD expiry / reprice cancels), `apply_user_event`
  (authenticated user channel), `cancel_all_tracked` (shutdown),
  `reconcile_once` (six finding kinds; orphan cancel opt-in),
  `recover_after_restart` (journal re-adoption with booked quantity,
  ambiguous submits held, OMS-only adoption, stale paper / never-sent
  orders failed, post-recovery reconciliation); write-ahead journaling of
  the venue claim before the POST; `PolyStore` journal trait +
  `MemoryPolyStore`; `poly_*` metrics and `poly.signal.* / poly.order.* /
  poly.recon.* / poly.recovery.*` audit actions.
- `module-polymarket/src/ws.rs` — `run_user_feed` (auth frame, market
  subscription, 10 s PING, 1 → 30 s backoff, clean stop on receiver drop),
  `parse_user_message` → `UserEvent::{Order, Trade}`.
- `module-polymarket/src/clob.rs` — typed `ClobOrder`, `order` (404/null →
  `Ok(None)`), `open_orders`, `trades`, cancel helpers, heartbeat; errors
  classified into definite rejections vs transport ambiguity
  (`PolyError::SubmitUnknown`, `Lifecycle`, `Journal`, `InsufficientFunding`,
  `BalanceUnavailable`, `NotConfigured` in `error.rs`).
- `module-polymarket/src/strategy.rs` — explicit `market_gate` /
  `quote_gate`, `Verdict::{Enter, Skip}` with 18 stable `SkipReason` labels,
  `evaluate_market`, NaN-safe price checks, 0.01 size rounding; decision
  rules of `value` / `search` unchanged.
- `core/src/risk.rs` — `check_polymarket_coded` (resting-order cap, total
  and per-market exposure including resting buys) and the Polymarket branch
  of `check_entry` (`poly_max_position_quote`, `poly_max_concurrent_positions`,
  `poly_daily_loss_limit_quote`, `poly_emergency_disable`, price band,
  liquidity floor); `RiskCode::{PolyOpenOrderCap, PolyMarketExposure,
  PolyDailyLoss, PolyEmergencyDisabled}`.
- `core/src/config.rs` — `[polymarket]` `max_spread`, `min_liquidity_usd`,
  `quote_max_age_secs`, `min_time_to_resolution_secs`, `min_order_size`,
  `order_poll_interval_secs`, `order_ttl_secs`, `reprice_threshold`,
  `reconcile_interval_secs`, `reconcile_cancel_orphans`,
  `use_user_websocket`, `cancel_on_shutdown`; `[risk]`
  `poly_max_position_quote`, `poly_max_total_exposure_quote`,
  `poly_max_market_exposure_quote`, `poly_max_concurrent_positions`,
  `poly_max_open_orders`, `poly_daily_loss_limit_quote`,
  `poly_emergency_disable`; `POLYMARKET_*` / `POLY_*` env overrides;
  validation (ranges, order type, GTD expiry, warnings for reconciliation
  off / orphan cancel on / no heartbeat and no cancel-on-shutdown);
  `config.toml.example` documents every key and
  `bundled_example_config_parses` asserts it.
- `core/migrations/0014_polymarket_trading.sql` (additive) — `poly_signals`,
  `poly_orders`, `poly_fills`, `poly_recon_findings`; `core/src/db/polymarket.rs`
  `PolyRepo`; `server/src/recon.rs` `DbPolyStore` (journal-error metering);
  `server/src/main.rs` wires the store and the ownership registry into the
  bot.
- Tests: `module-polymarket/tests/common/mod.rs` (in-process axum mock of
  the CLOB, Gamma, Polygon JSON-RPC and the user websocket),
  `order_pipeline` (10), `order_lifecycle` (9), `user_ws` (4),
  `idempotency_concurrency` (4), `reconciliation` (6), `crash_recovery` (6),
  `strategy_sizing` (5); unit tests in every touched module (91 in the
  crate); `core/tests/db_integration.rs` migration 0014 + `PolyRepo`
  round-trips; risk-engine unit tests for every `poly_*` cap.
- Docs: `docs/POLYMARKET-ENGINE.md`, `docs/POLYMARKET-OPERATIONS.md`,
  `docs/POLYMARKET-RECOVERY.md`; `README.md`, `docs/MODULES.md`,
  `docs/TESTING.md` updated.

#### Changed
- `module-polymarket/src/lib.rs` — the legacy scan loop now feeds
  `process_market`; fills are booked exclusively through
  `AppState::record_trade` (the duplicate `Fill` publish was removed);
  resting orders are tracked and cancelled on shutdown.
- `server/src/persist.rs` — `OrderSent` / trade events for venue
  `polymarket` attach the CLOB order id as the OMS external id and enqueue
  `polymarket_order` reconciliation (no Solana-signature assumptions).
- `module-polymarket/src/collateral.rs` — `verify_funding` accounts for
  collateral already reserved by resting buy orders.

#### Fixed
- `post_live` sent the configured `polymarket.order_type` verbatim (a
  lower-case value reached the venue; a config edit between decision and
  POST could change the type). The POST now uses the frozen signal's
  normalised type.
- `strategy.rs` quote gate: `!(x > 0.0)` style checks replaced by explicit
  finiteness checks (`clippy::neg_cmp_op_on_partial_ord`), same NaN
  semantics.
- Restart recovery no longer leaves never-signed or paper/simulate OMS
  orders as `Unknown` forever (`RecoveryAction::FailedUnsent`).
- `risk.rs` unit test `poly_daily_loss_limit_is_module_scoped` disables the
  generic (SOL-denominated) daily cap so it exercises only the USDC-scoped
  one; the currency mix of the shared counter is documented
  (`docs/POLYMARKET-ENGINE.md` §7).

#### Verification
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --
  -D warnings`: clean.
- Workspace: 893 passed / 0 failed / 1 ignored (`cargo test --workspace --
  --test-threads=1`, 48 binaries); module-polymarket 91 unit + 49
  integration.

### Copy-trading engine — TASK 3 file-layout reconciliation (2026-09-21)

Follow-up pass that reconciles the implementation with the TASK 3 file
tree, file by file. No behaviour change for the pipeline, the feeds, the
risk engine, the ledger or the journal; intent ids are byte-identical.

#### Changed
- `module-copy/src/event.rs` — now also hosts the staged pipeline:
  `CopyBot::process_event`, its exit stage (`mirror_exit`) and the terminal
  bookkeeping (`finish_rejected` / `finish`) moved here from `mirror.rs`
  unchanged, next to the `CopyStage` / `RejectReason` vocabulary they
  drive.
- `module-copy/src/mirror.rs` — reduced to what the tree assigns it: the
  legacy `CopyBot::mirror_trade` door (kept, routes through
  `process_event`), the entry execution paths (`buy`, `buy_on_curve`,
  `buy_via_jupiter`, `record_buy`, `BuyReport`), `journal_record`,
  `size_for`, `short`.
- `module-copy/src/intent.rs` — owns the hardened exit identity:
  `ExitRoute`, `exit_intent_id` (position id + mint + open time + route +
  raw quantity + quantity held; same parts as the `exit.rs` helper it
  replaces), `exit_label`, `is_exit_label`; unit test for determinism per
  decision and uniqueness per position lifetime.
- `module-copy/src/exit.rs` — consumes `intent::exit_intent_id` /
  `intent::exit_label` (local `exit_intent_id` removed); executor / ledger
  / write-ahead journal / ownership flow untouched.
- `module-copy/src/feeds.rs` — documentation only: the two marks are now
  spelled out (feed `mark_signature_seen` = fetch suppression in the `sig`
  namespace; the pipeline's `AppState::mark_copy_event_seen` = the one
  authoritative, exactly-once decision mark) and why the run loop must
  never re-mark `sig`. Feed behaviour is byte-for-byte unchanged.
- `module-copy/src/lib.rs` — module map updated.
- `docs/COPY-TRADING-ENGINE.md`, `docs/TESTING.md` — component map, exit
  id parts and test counts updated.

#### Tests
- `module-copy/tests/event_pipeline.rs` —
  `live_terminal_states_filled_ambiguous_and_exit_mirrored`: live mode
  against the mock node reaches `FILLED`, `AMBIGUOUS` (dropped broadcast,
  parked intent, position booked, no cooldown), `EXIT_MIRRORED` (ledger
  record under the hardened exit id, `copy-exit-*` label, link closed),
  `REJECTED` (duplicate) and `FAILED` (node rejection) in one flow and
  asserts every one of the 15 `copy_stage_total` stages moved.
- `module-copy/tests/geyser_feed.rs` — a Geyser-delivered trade is fresh
  for the authoritative dedup after the feed's `sig` mark (the pre-TASK-3
  starvation would fail this), decided exactly once.
- `module-copy/tests/copy_feed.rs` — PumpPortal deliveries pre-mark
  nothing; buy and sell of one mint are distinct events, each decided once.
- `module-copy/src/intent.rs` — `exit_ids_are_deterministic_per_decision_and_unique_per_position_lifetime`.
- Workspace: 816 passed / 0 failed / 1 ignored (`cargo test --workspace
  -- --test-threads=1`, 41 binaries).

### Copy-trading engine — TASK 3 (2026-09-21)

Module 2 extended into a staged, deterministic copy-trading engine on top of
the existing feeds, execution paths and exit sweeper. Full reference:
`docs/COPY-TRADING-ENGINE.md`; runbook: `docs/COPY-TRADING-OPERATIONS.md`;
crash/restart procedure: `docs/COPY-TRADING-RECOVERY.md`.

#### Added
- `module-copy/src/event.rs` — canonical `LeaderTradeEvent` (deterministic
  `cev_…` id from leader + signature + mint + side, source + delivery
  sequence, chain vs observed time, shape validation `EventDefect`), the
  stage vocabulary `CopyStage`, 29 machine-readable `RejectReason` codes,
  `Rejection`, `CopyOutcome`.
- `module-copy/src/leader.rs` — `LeaderRegistry`: `ACTIVE ⇄ PAUSED → REMOVED`
  lifecycle with re-follow, config hot-reload sync (follow / rule change /
  pause / resume / unfollow), per-leader counters, restore from the journal.
- `module-copy/src/event_dedup.rs` — the one authoritative dedup
  (`AppState::mark_copy_event_seen`, facade namespace `copy_event`), seeding
  from the journal.
- `module-copy/src/event_ordering.rs` — per-leader slot cursors,
  advisory/strict out-of-order handling, per-source sequence-gap detection.
- `module-copy/src/policy.rs` — pure mirror/skip decision (leader state,
  replay guard, venue decoders, leader minimum, two staleness knobs, symbol
  gate, sniper overlap, already-holding; exit fraction for leader sells).
- `module-copy/src/sizing.rs` — pure sizing (`fixed` / `proportional`,
  wallet cap, `max_sol_per_trade`, `max_balance_fraction`, dust floor,
  NaN/∞/≤0 handling) with the clamps that bound.
- `module-copy/src/intent.rs` — deterministic entry intent ids (same parts
  as before), labels, write-ahead journal records, `CopyIntent`.
- `module-copy/src/reconcile.rs` — leader ↔ follower reconciliation over
  links, the position book, journaled leader activity and the execution
  ledger: `leader_exited_we_hold`, `leader_removed_we_hold`,
  `link_without_position`, `quantity_mismatch`, `orphan_position`,
  `ambiguous_entry` with `Flag` / `MirrorExit` / `CloseLink` / `UpdateLink`.
- `module-copy/src/recovery.rs` — `CopyStore` trait + `MemoryCopyStore`,
  pure `plan_recovery` (`SeedDedup`, `SeedCursor`, `HoldAmbiguous`,
  `CleanupFailedEntry`, `RestoreLink`, `CloseLink`).
- `module-copy/src/metrics.rs` — `copy_*` counters / gauges / histograms
  and `LatencyTimeline`; `module-copy/src/audit.rs` — `copy.entry.*`,
  `copy.exit.*`, `copy.leader.*`, `copy.recon.*`, `copy.recovery.*`.
- `CopyBot::process_event` (staged pipeline), `with_copy_store`,
  `sync_leaders`, `recover_after_restart`, `reconcile_once`, `leaders()`,
  `store()`, `ordering()`; the run loop now recovers at startup, syncs
  leaders on hot reload and reconciles on an interval.
- `crates/core/migrations/0013_copy_trading.sql` (`copy_leaders`,
  `copy_leader_events`, `copy_events`, `copy_links`) and
  `crates/core/src/db/copy.rs` (`CopyRepo`); server `DbCopyStore` wired in
  `spawn_modules` when Postgres is configured.
- Risk: `RiskEngine::check_copy_coded`, `leader_exposure`,
  `pending_copy_entries`, copy throttles inside `check_entry`, `RiskCode`
  variants `CopyEmergencyDisabled`, `CopyDailyLoss`, `CopyPendingCap`,
  `CopyFailedEntryCooldown`, `CopyLeaderExposure`, `CopyCooldown`,
  `StaleSignal`; `RiskConfig::copy_position_cap` / `copy_position_limit`.
- Config: `[copy]` `max_event_age_secs`, `strict_ordering`,
  `max_sol_per_trade`, `max_balance_fraction`, `min_mirror_sol`,
  `reconcile_interval_secs`, `reconcile_auto_exit`,
  `recovery_lookback_hours`; `[[copy.wallets]]` `paused`,
  `max_exposure_sol`, `max_open_positions`; `[risk]`
  `copy_max_position_quote`, `copy_max_total_exposure_quote`,
  `copy_max_concurrent_positions`, `copy_max_pending_executions`,
  `copy_failed_entry_cooldown_secs`, `copy_daily_loss_limit_quote`,
  `copy_max_leader_exposure_quote`, `copy_emergency_disable`; matching
  `COPY_*` env overrides; `validate_copy_engine`.
- State: `mark_copy_event_seen`, `copy_event_seen`,
  `seen_copy_event_count`.
- Tests: 8 new module-copy integration suites (39 tests) reusing the sniper
  mock-node harness, 50 unit tests across the new modules, bot-core risk /
  config tests, gated `pg_copy_journal_roundtrip`.

#### Changed
- `module-copy/src/mirror.rs` — `mirror_trade` now wraps the staged
  pipeline; the execution paths (`buy_on_curve`, `buy_via_jupiter`,
  `record_buy`) are unchanged in behaviour and report a `BuyReport`;
  `size_for` delegates to `sizing::rule_size` (same arithmetic).
- `module-copy/src/exit.rs` — copy exit intent ids now include the
  position's mint and open time (the sniper's scheme) so two positions can
  never share an exit identity across process lives.
- `AppState::note_failed_entry` retention now also honours
  `risk.copy_failed_entry_cooldown_secs`; `CopyWallet` derives `PartialEq`.
- `scripts/verify-delivery.sh` requires migrations 0001–0013;
  `release-manifest.json` high-water mark `0013`.

#### Fixed
- Events from the `logs_poll` and `transaction_subscribe` feeds were dropped
  as duplicates before ever reaching the mirror: the feeds mark each decoded
  signature as seen and `CopyBot::run` re-marked the same key. The pipeline
  now owns dedup in its own namespace keyed by the event; the feed mark is
  fetch suppression only (regression test
  `dedup_ordering::feed_signature_marks_never_starve_the_pipeline`).
- `[copy].decode_*` flags were accepted but never enforced; the policy stage
  now refuses trades on a venue whose decoder is off (`VENUE_DISABLED`).

### Sniper engine — TASK 2 "production-grade sniper engine" (2026-09-21)

Module 1 rebuilt as one deterministic, staged pipeline over a unified launch
event, for pump.fun, PumpSwap and Raydium AMM v4 launches, on top of the
execution reliability layer below. Full reference: `docs/SNIPER-ENGINE.md`.

#### Added
- `module-sniper/src/event.rs` — unified `LaunchEvent` (deterministic
  `evt_…` id from protocol + mint + pool + signature/slot/sequence,
  protocol, source feed, slot, signature, mint, creator, pool, base/quote,
  liquidity and initial price when known, event/source/observed timestamps,
  per-source sequence, raw payload hash, legacy `TokenLaunch`), shape
  validation (`EventDefect`), staleness, cross-feed consistency, the one
  dedup key, `SequenceTracker` for gap/reorder detection.
- `module-sniper/src/pipeline.rs` — lifecycle `DETECTED → VALIDATED →
  RISK_APPROVED → EXECUTION_READY → SUBMITTED → CONFIRMED` (+ `REJECTED` /
  `FAILED`) with an enforced transition table, 19 machine-readable
  `RejectReason` codes (`INVALID_EVENT`, `STALE_EVENT`, `DUPLICATE_EVENT`,
  `INSUFFICIENT_LIQUIDITY`, `SLIPPAGE_LIMIT`, `PRICE_IMPACT_LIMIT`,
  `FEE_LIMIT`, `EXPOSURE_LIMIT`, `RISK_REJECTED`, `EXECUTION_UNAVAILABLE`,
  `KILL_SWITCH`, `STRATEGY_DISABLED`, `INVALID_ROUTE`, `INVALID_STATE`,
  `TOKEN_STATE_INVALID`, `POOL_NOT_READY`, `CONCENTRATION_LIMIT`,
  `SYMBOL_GATED`, `OWNERSHIP_LOST`), `LatencyTimeline`, route selection,
  the pure `precheck` shared by the live path and replay, and the pure fee
  budget `check_fee_budget` / `estimate_entry_fee` (check 15: the executor's
  `FeePolicy` must accept the configured priority fee, and the worst-case
  transaction fee — 5 000 lamports base + priority fee at the policy
  ceiling × compute units + Jito tip — must fit
  `sniper.max_entry_fee_lamports`; a certain fee-policy veto is therefore
  reported as `FEE_LIMIT` before any attempt or cooldown instead of as a
  failed submission).
- `module-sniper/src/gates.rs` — configurable, individually testable safety
  gates over a protocol-neutral `MarketSnapshot` (pool state, Raydium open
  time, mint/freeze authority, minimum liquidity, sane price/decimals,
  creator concentration, pool supply fraction, snapshot freshness) with
  pass/fail/skip outcomes and `strict_gates`.
- `module-sniper/src/slippage.rs` — slippage engine (`fixed`,
  `liquidity_aware`, `price_impact`; per-token → per-protocol → strategy
  precedence; hard maximum `risk.max_slippage_bps`; `u128` price-impact
  model; property-tested arithmetic).
- `module-sniper/src/market.rs` — fresh per-protocol venue reads (pump
  curve, PumpSwap pool, Raydium AMM v4 pool, Jupiter quote) → snapshot +
  venue context.
- `module-sniper/src/replay.rs` + `fixtures/replay/*.json` (19 fixtures) —
  deterministic replay through the live validation code; never submits.
  A fixture may pin an `execution` section so the fee budget is priced from
  fixture data rather than the engine's defaults.
- `module-sniper/tests/{pipeline,failure_injection,exit_sweeper,concurrency,
  replay,property}.rs` + `tests/common/mod.rs` (scripted mock JSON-RPC node
  and mock websocket feed, test-only).
- `solana-kit`: `raydium::{PoolInitEvent, parse_initialize2_log,
  find_initialize2_log}`, `decode::{DecodedInstruction, decode_instructions}`,
  `events::find_pool_creation`, `tokens::{MintInfo, SPL_MINT_LEN}`,
  `WsMessage::Logs { slot }`, `fees::FeePolicy::{would_refuse, max_payable}`
  (side-effect-free predicates; `decide` now uses `would_refuse` for its
  refusal verdict, unchanged behaviour).
- `bot-core`: `risk::RiskCode` on every `RiskDecision`, sniper exposure
  controls inside `RiskEngine::check_entry` (per-token cap, total sniper
  exposure, concurrent positions, pending executions via the execution
  ledger, token cooldown, failed-entry cooldown, sniper daily loss,
  emergency disable), `ExitRule::StalePosition`, `AppState` entry-attempt /
  failed-entry timestamps and module-scoped daily realized PnL,
  `maths::{PUMP_TOKEN_DECIMALS, PUMP_TOTAL_SUPPLY_TOKENS,
  LAMPORTS_PER_SIGNATURE, MAX_TRANSACTION_COMPUTE_UNITS}`.
- Metrics: `sniper_events_total`, `sniper_stage_total`,
  `sniper_rejections_total`, `sniper_gate_results_total`,
  `sniper_slippage_bps`, `sniper_{detection,validation,risk,build,
  submission,confirmation,total}_latency_ms`, `sniper_feed_{events,
  reconnects,gaps,out_of_order}_total`, `sniper_exit_actions_total`.
  Audit events `sniper.entry.<stage>` and `sniper.exit.failed_entry_cleanup`.
- Config (all optional; defaults preserve previous behaviour): `[sniper]`
  `slippage_mode`, `pumpswap_slippage_pct`, `raydium_slippage_pct`,
  `slippage_overrides_bps`, `max_price_impact_bps`, `max_entry_fee_lamports`
  (`0` = off; validation rejects `1..4999` and warns when the configured
  first attempt already exceeds the budget), `min_liquidity_sol`,
  `require_mint_authority_revoked`, `require_freeze_authority_revoked`,
  `max_creator_initial_buy_sol`, `min_pool_supply_fraction`,
  `max_snapshot_age_ms`, `strict_gates`, `stale_position_exit_secs`,
  `exit_retry_backoff_secs`, `failed_entry_cleanup`; `[risk]`
  `sniper_max_position_quote`, `sniper_max_total_exposure_quote`,
  `sniper_max_concurrent_positions`, `sniper_max_pending_executions`,
  `sniper_token_cooldown_secs`, `sniper_failed_entry_cooldown_secs`,
  `sniper_daily_loss_limit_quote`, `sniper_emergency_disable`; matching
  `SNIPER_*` environment overrides (see README).

#### Changed
- `module-sniper/src/detect.rs` — every feed emits `LaunchEvent`s;
  `logsSubscribe` now covers the PumpSwap and Raydium AMM v4 programs when
  those protocols are traded (Raydium `initialize2` → creating transaction
  fetched and decoded); Geyser subscription includes all three programs;
  reconnects, gaps and slot regressions are counted.
- `module-sniper/src/entry.rs` — `Sniper::consider_event` runs the staged
  pipeline (checks 1–19 in the file header); `consider_launch` remains as
  the legacy door; kill switch re-checked and latency budget / snapshot
  age enforced immediately before the hand-off to the executor;
  `EntryOutcome.fee_estimate_lamports` and `fee_est_lamports=` in the
  accepted audit line.
- `docs/SNIPER-ENGINE.md` §8 now states how partial exits and
  reconciliation mismatches of sniper positions are handled (the existing
  reconciliation engine's verdicts; no code change in `exit.rs`).
- `module-sniper/src/exit.rs` — failed-entry cleanup from the execution
  ledger, ambiguous-entry hold, venue-aware mark and sell (curve / PumpSwap /
  Raydium / Jupiter), stale-position exit, per-position retry backoff,
  exit intent id now includes symbol + opening time.
- `bot-core/src/maths.rs` — `pump_spot_price_sol` corrected to the curve's
  6-decimal raw units (the previous 1e18-scale constants produced marks
  ~10⁶× too high on real curves, firing take-profit immediately).
- `release-manifest.json` / `scripts/verify-delivery.sh` — migration count
  and docs count brought in line with the tree (0012, 51 docs).
- `docs/TESTING.md` — sniper suites added to the layer table and the
  coverage map; per-crate counts refreshed from the run below.

#### Verification (2026-09-21, Rust 1.98.1, hermetic — no Postgres / Redis /
network, so the gated suites ran in their self-skipping mode)
- `cargo fmt --all -- --check` — clean (app workspace and staking program).
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test --workspace -- --test-threads=1` — 723 passed, 0 failed,
  1 ignored (the fixture generator), 33 test binaries. Module 1 alone:
  `cargo test -p module-sniper` — 126 passed (60 lib + 15 pipeline +
  22 failure injection + 5 exit sweeper + 4 concurrency + 5 replay +
  12 property + 3 feed) + 1 ignored. (The fee-budget follow-up added 2
  `solana-kit` fee-policy tests, 2 pipeline unit tests and 1 pipeline
  integration test; `bot-core` config tests grew assertions, not cases.)
- `scripts/verify-delivery.sh` — 7 PASS / 0 FAIL.
- `cargo audit` / `cargo deny` were not available in the build sandbox and
  were not run. `Cargo.lock` gained no new crates: `module-sniper` now
  lists the workspace-pinned `bs58` (dependency) and `async-trait`
  (dev-dependency), both already in the lockfile via other crates.

### Execution reliability layer — TASK 1 "harden the execution engine" (2026-09-20)

Production-grade reliability for the build → simulate → submit → confirm
path. Integrated into the existing `Executor`, `Rpc`, `SolanaWs`, OMS
status vocabulary, audit trail, reconciliation queue and Postgres schema —
no parallel stack, no behaviour change for callers that do not opt in.
Full design notes: `docs/EXECUTION-RELIABILITY.md`.

#### Added
- `solana-kit/src/provider.rs` — RPC provider pool (primary + fallbacks)
  with per-provider health (consecutive-failure breaker, cooldown/re-probe),
  automatic failover, a shared `RetryPolicy` (exponential backoff with full
  jitter, `from_network(&NetworkConfig)`), `RpcErrorClass` classification
  (`Timeout | RateLimited{retry_after} | Transport | Unavailable | Blockhash |
  Permanent`, with `retryable()` / `needs_rebuild()` / ambiguity flags) and a
  `MeteredSender` that honours `Retry-After` on HTTP 429 and applies the
  request timeout to every call. Metrics `bot_rpc_requests_total`,
  `bot_rpc_errors_total{class}`, `bot_rpc_retries_total`,
  `bot_rpc_failover_total`, `bot_rpc_rate_limited_total`,
  `bot_rpc_provider_healthy`, `bot_rpc_provider_tripped_total`,
  `bot_rpc_consecutive_failures`, `bot_rpc_attempt_duration_ms`.
- `solana-kit/src/fees.rs` — priority-fee infrastructure: `FeePolicy`
  (`fixed` | `adaptive`, min/max clamp, **emergency ceiling that refuses
  instead of clamping**, per-attempt escalation), `FeeDecision` /
  `FeeSource`, and a TTL-cached `FeeOracle` over
  `getRecentPrioritizationFees` (percentile quote). Metrics
  `bot_priority_fee_decisions_total{source}`, `bot_priority_fee_clamped_total`,
  `bot_priority_fee_refused_total`, `bot_priority_fee_last_micro_lamports`,
  `bot_priority_fee_oracle_quote_micro_lamports`,
  `bot_priority_fee_oracle_samples_total`.
- `core/src/execution.rs` — the execution state machine
  `created → validated → submitted → pending → confirmed | failed | expired
  → reconciled` (`ExecutionState::can_transition_to`, projection onto
  `OrderStatus`), `FailureClass` (`simulation_rejected`, `blockhash_expired`,
  `rejected`, `insufficient_funds`, `rate_limited`, `transport_ambiguous`,
  `confirmation_timeout`, `landed_failed`, `policy_veto`, `duplicate`,
  `internal`), deterministic intent ids (`intent_id(&[parts])` →
  `int_<sha256 prefix>`), and the process-wide `ExecutionLedger`
  (`ledger()`): duplicate protection (`begin` refuses a second attempt while
  an intent is live or already landed), attempt counters, per-state timing,
  `ExecutionSink` fan-out, `hydrate` + `resolve_after_restart` for crash
  recovery. Metrics `bot_execution_transitions_total{from,to}`,
  `bot_execution_failures_total{class}`, `bot_execution_attempts_total`,
  `bot_execution_rebuilds_total`, `bot_execution_state_duration_ms{state}`,
  `bot_execution_stage_ms{stage}`, `bot_execution_active`.
- `core/migrations/0012_execution_lifecycle.sql` + `core/src/db/execution.rs`
  (`ExecutionRepo`): durable `execution_lifecycle` rows (one per intent,
  upserted on every transition, **written before broadcast**) and the
  append-only `execution_lifecycle_events` history.
- `server/src/persist.rs` — `ExecutionLedgerSink` (DB upsert + event +
  audit records `execution.<state>` for submitted / confirmed / failed /
  expired / reconciled; `bot_execution_persist_failures_total{op}`) and
  `restore_execution_ledger` (startup hydration; unsent intents → `failed`,
  submitted/pending intents stay blocked and their signatures are enqueued
  for reconciliation; `bot_execution_restart_recovered_total{disposition}`).
- API: `GET /api/executions` (`?limit=`, `?state=`, `?open=true`) and
  `GET /api/executions/:id` (intent id **or** signature, DB fallback with
  event history). Documented in `docs/API.md`.
- Config (all optional, defaults preserve previous behaviour):
  `[network] retry_base_backoff_ms`, `retry_max_backoff_ms`, `retry_jitter`,
  `rate_limit_cooldown_ms`, `provider_failure_threshold`,
  `provider_cooldown_ms`, `ws_stale_after_ms`; `[execution] fee_mode`,
  `fee_min_micro_lamports`, `fee_max_micro_lamports`,
  `fee_emergency_max_micro_lamports`, `fee_percentile`, `fee_escalation_pct`,
  `fee_oracle_ttl_ms`, `max_blockhash_age_ms`. Environment overrides follow
  the existing un-prefixed convention (`RPC_RETRY_BASE_BACKOFF_MS`,
  `RPC_RETRY_MAX_BACKOFF_MS`, `RPC_RETRY_JITTER`, `RPC_RATE_LIMIT_COOLDOWN_MS`,
  `RPC_PROVIDER_FAILURE_THRESHOLD`, `RPC_PROVIDER_COOLDOWN_MS`,
  `WS_STALE_AFTER_MS`, `FEE_MODE`, `FEE_MIN_MICRO_LAMPORTS`,
  `FEE_MAX_MICRO_LAMPORTS`, `FEE_EMERGENCY_MAX_MICRO_LAMPORTS`,
  `FEE_PERCENTILE`, `FEE_ESCALATION_PCT`, `MAX_BLOCKHASH_AGE_MS`).
  `config.toml.example` documents each key.
- Failure-injection tests (all offline, mock HTTP/WS nodes): RPC timeout,
  RPC failure + failover, permanent error not retried, 429 cooldown, WS
  disconnect / stale connection / subscription restore + gap signal, stale
  blockhash detected and rebuilt, failed simulation aborts before broadcast,
  submission rejection vs. ambiguous transport failure, confirmation timeout
  parks the intent in `pending`, process-restart resolution, duplicate retry
  refused, fee above the emergency limit vetoed before any network I/O.
  Workspace total: 594 tests (was 537), `cargo clippy -D warnings` and
  `cargo fmt --check` clean.

#### Changed
- `solana-kit/src/rpc.rs` — `Rpc` now routes every call through the
  provider pool (`failover()`, `provider_label()`), tracks blockhash
  freshness (`Blockhash{blockhash,last_valid_block_height,fetched_at}`,
  `fresh_blockhash`, `max_blockhash_age_ms`), classifies send failures
  (`send_transaction_classified` → `RpcFailure{class,…}`), and `confirm` /
  `confirm_tracked` return `ConfirmOutcome::Expired{last_valid_block_height,
  block_height}` when the blockhash lapses without a landing (distinct from
  `Timeout`). `get_transaction` reads the raw JSON so a `null` result maps to
  `Ok(None)` instead of a deserialization error (previously masked expiry
  detection on real nodes).
- `solana-kit/src/execute.rs` — `Executor::run` drives the full lifecycle:
  deterministic intent id (caller-pinned or derived from wallet + label +
  instruction digest), ledger `begin` duplicate guard, fee decision (veto
  before any I/O), fresh blockhash, simulation gate, write-ahead `submitted`,
  classified send, tracked confirmation, expiry → rebuild with escalated fee
  (bounded by `max_retries`), and a definite `FailureClass` on every
  non-success. `ExecutionResult` gains `intent_id`, `state`, `failure`,
  `priority_fee_micro_lamports`, `broadcast_signature()`, `is_duplicate()`.
  `send_prebuilt` accepts externally built (Jupiter) transactions with a
  pinned intent id and broadcasts RPC-only when there are no local
  instructions. `fee_policy_from_config` builds the policy from `Config`.
- `solana-kit/src/tx.rs` — `BuiltTx::from_signed / with_intent_id /
  attributed`, `TxRequest::with_intent_id / attributed / intent_digest`,
  last-valid-block-height carried with every built transaction.
- `solana-kit/src/ws.rs` — `WsPolicy` (jittered exponential reconnect
  backoff that resets after 60 s of healthy connection, ping interval,
  stale-after, subscribe timeout; `from_network(&NetworkConfig)`),
  `WsStatus::Stale`, stale-frame detector, slot tracking, subscription
  restoration after reconnect and a `WsMessage::Gap{subscription,last_slot,
  outage_ms}` emitted before `Connected` so consumers can backfill. Metrics
  `bot_ws_reconnect_delay_ms`, `bot_ws_outage_ms`,
  `bot_ws_stale_connections_total`, `bot_ws_subscriptions_restored_total`.
- `module-sniper` (`detect.rs`, `entry.rs`, `exit.rs`, `lib.rs`) and
  `module-copy` (`feeds.rs`, `mirror.rs`, `exit.rs`, `lib.rs`) — pin
  deterministic intent ids on every buy/sell (`snipe_intent_id`,
  `copy_intent_id`, `exit_intent_id`), route Jupiter-built transactions
  through `Executor::send_prebuilt`, apply `WsPolicy::from_network`, handle
  `Gap` (sniper: warn + error metric; copy: bounded `backfill_after_gap`
  using `getSignaturesForAddress`, `bot_ws_backfilled_events_total`), and
  attach the configured fee policy to every `Executor`.
- `server/src/recon.rs`, `solana-kit/tests/recon_crash_e2e.rs` — handle
  `ConfirmOutcome::Expired` explicitly (→ failed-on-external with reason).
- `server/src/main.rs` — installs the `ExecutionLedgerSink` right after the
  audit trail so no transition can be lost between startup and persistence.

### Repository hygiene — git publication pass (2026-09-20)

- Fixed `.gitignore`: added `*-keypair.json` (the `cargo build-sbf` /
  `solana-keygen` output name — the previous `*.keypair.json` pattern did not
  match it), an anchored `/config.toml` (+ `!config.toml.example`) so a live
  config with an inline `[secrets]` table can never be committed, `*.pem`,
  `**/data/`, `*.pdb`, `docker-compose.override.yml` and editor noise. Cargo's
  own `programs/staking-suite/.cargo/config.toml` stays tracked (anchored
  pattern).
- Added a root `.gitignore` for the publication repository (the canonical
  tree lives under `sniper-suite/`): toolchain / home-directory remnants
  (`.cargo/`, `.config/`, `.profile`, `.wget-hsts`, `rustup-init.sh`),
  `work/solana-release/` (~70 MB toolchain remnant), `work/artifacts/`
  (local `build-sbf` output incl. its program keypair), `work/cratesrc/`,
  `work/app-run/`, root-level stray `*.log`, and the same secret / runtime
  patterns as above. Frozen packages and `evidence/` remain tracked.
- Untracked (kept on disk, removed from the index) the 81 files those rules
  cover — including a committed program keypair
  (`work/artifacts/staking_suite-keypair.json`, pubkey
  `8tpPo8PMU4e8VdsScd3Wnb9w3CEVV8uRvYiSitoWNZbp`). That key must be treated
  as compromised: never deploy it; generate a fresh program keypair via
  `scripts/staking-identity.sh` before any public-cluster deployment.
- Verified on Rust 1.98.1: `cargo build -p sniper-suite` (0 warnings),
  paper-mode startup, `/health` `/ready` `/api/status` `/metrics` and the
  API-key gate (401 without `x-api-key`), and the offline workspace test
  suite. No production source changed.

### Forensic engineering cycle — Phase 0/1 (2026-09-19)

- Added `docs/FORENSIC-FILE-INVENTORY.md` (full-workspace 992-file forensic
  scan: per-file classification A–K, duplicate-group analysis, canonical
  repo per-file table, static gap confirmations) and
  `docs/SOURCE-OF-TRUTH.md` (canonical tree declaration, never-source
  directories, duplicate precedence, cycle/re-packaging discipline).
- No production source changed; v0.1 handover baseline (tree `033b582f…`,
  `buyer-release-final/`) remains the frozen, verifiable delivery snapshot.

### Final buyer-handover pass (2026-09-19)

- Fixed (release defect, found by the handover-pass identity audit):
  `scripts/staking-identity.sh` TRACKED_FILES missed
  `docs/BUYER-ACCEPTANCE-TEST.md` (it quotes the declared program id), so a
  post-`set-id` tree would have kept a stale placeholder in a buyer-facing
  doc; the verify stale-sweep also now excludes `release-manifest.json`
  (delivery-time record, like docs/archive/AUDIT.md) so post-set-id verification cannot
  false-FAIL. Re-verified: `verify` passes with 4 tracked docs
  (`evidence/phase7-identity-verify.log`).
- Added docs (8): FEATURE-TRACEABILITY (symbol-verified feature→code→test
  matrix), SECURITY-BOUNDARY-MAP (13-boundary trace),
  FINAL-IP-AND-THIRD-PARTY-INVENTORY (factual IP/dependency inventory),
  BUYER-REPRODUCTION-GUIDE (clean-machine procedure),
  FINAL-KNOWN-LIMITATIONS (6-category register), FINAL-OPERATIONS-HANDOVER
  (day-2 ops incl. rotation procedures), FINAL-INCIDENT-RUNBOOK (17
  scenarios), FINAL-RELEASE-AUDIT (pass summary + counts).
- Upgraded: BUYER-ACCEPTANCE-TEST.md to the formal A–R record format
  (PRECONDITIONS/COMMAND/EXPECTED/ACTUAL/EVIDENCE/PASS-FAIL/INITIALS/DATE;
  nothing pre-marked PASS).
- Corrected (commercial-claims boundary): README multisig sentence no
  longer asserts third-party audit status it cannot evidence.
- Money-path audit (inspection + executed-test review): Polymarket
  reject-over-fallback, Solana paper/live balance separation, staking
  checked arithmetic (`overflow-checks = true`) all confirmed fail-closed;
  no new defects; no application logic changed.

### Fixed (buyer-hardening pass — 2026-09-18, found by EXECUTING the gated e2e)

- **Staking program, metadata CPI discriminant (real on-chain bug):** the
  hand-rolled `CreateMetadataAccountV3` instruction used discriminant `19`,
  but in the mpl-token-metadata source deployed to mainnet-beta (tag
  `token-metadata@v1.14.0`) variant 19 is `Utilize` and
  `CreateMetadataAccountV3` is variant **33**. The real mainnet-cloned mpl
  program rejected the CPI with `InvalidInstructionData` under
  `solana-test-validator`. Fixed the constant + the pinned byte-layout test;
  verified by the executed e2e (metadata created, replay rejected).
- **validator e2e harness, mpl clone flag:** `--clone <program>` copies only
  the 36-byte program account WITHOUT its programdata account, so the
  upgradeable loader reported "Program is not deployed" at execution time
  (Agave 2.1.21). The harness now passes `--clone-upgradeable-program`.

### Added (buyer-hardening pass)

- `scripts/staking-identity.sh` — program-identity guard: `verify` (declare_id
  vs every tracked reference, placeholder detection), `set-id <keypair>`
  (updates source of truth + buyer-facing docs atomically, re-verifies),
  `deploy --keypair --url` (refuses keypair/declare_id mismatch, refuses the
  placeholder id on public clusters, freshness-checks/rebuilds the .so,
  verifies the on-chain account after deploy). Round-trip tested.
- `docs/LIVE-VALIDATION.md` — operator-controlled live-validation runbook
  (Polymarket live-read checks with raw `eth_call` selectors, in-app
  simulate→live ladder, Solana canary rules, evidence-labeling taxonomy).
- `docs/BUYER-ACCEPTANCE-TEST.md` — 22-step independent buyer acceptance
  procedure.

### Verified by execution (buyer-hardening pass — previously environment-blocked)

- `cargo build-sbf` on the audit-pass source: Agave 2.1.21 / platform-tools
  v1.43 → 187,504-byte `staking_suite.so` (SHA-256 `57a890fa…` after the
  discriminant fix; the pre-fix build `9e113678…` is superseded).
- ALL THREE validator e2e tests EXECUTED and PASSED on a real
  `solana-test-validator` (3/3, 160.72 s batch, `--test-threads=1`).
- pg_dump→restore round-trip re-executed on PostgreSQL 17.11 (dump SHA-256
  `5989ecf1…`; tables/migrations/rowcounts identical; db_integration 23/23
  against the restored DB; application startup + health/ready + audit-verify
  + graceful SIGTERM shutdown against the restored DB).
- Latency benches executed against public devnet (read-only + simulate;
  getSlot p50 65 ms, getLatestBlockhash p50 65 ms, simulateTransaction p50
  66 ms from the sandbox — see `evidence/benchmarks-2026-09-18.json` in the
  release package; NOT product performance claims).

### Fixed (audit pass — live/paper money separation)

- **Module 3 (Polymarket) live sizing balance** — `available_usdc` silently
  returned the cached dashboard balance (which a paper start seeds with a
  1,000 USDC demo figure that survives a runtime mode switch) and otherwise
  fell back to the paper figure **in live mode**. Replaced by
  `available_collateral`: LIVE entries now require a verified on-chain read
  of the funder's collateral (new `collateral.rs` ERC-20 client:
  `balanceOf`/`decimals`/`allowance` via `[polymarket].ctf_rpc_url` against
  `collateral_address`, 15 s freshness bound, decimals plausibility check).
  Unverifiable balances REJECT the entry with typed errors
  (`BalanceUnavailable` / `InsufficientFunding`) — no fallback exists. Live
  orders additionally verify funding and (for EOA signing) the settling
  exchange's ERC-20 allowance before broadcast. Paper/simulate keep the
  demo figure, and only there. Regression tests pin the separation matrix
  (poisoned cache seed, failed/missing/implausible reads).
- **Module 1 (Sniper) `available_sol`** — on RPC failure the cached balance
  was used as a fallback **regardless of execution mode** (contradicting its
  own comment); after a paper→live mode switch a stale/demo seed could size
  live orders. The fallback is now paper-mode-only; simulate/live propagate
  the RPC error into a risk rejection. Unit-tested via a pure fallback rule.
- Module 2 (Copy) audited: already correct (paper cache in paper mode only;
  real RPC read otherwise) — unchanged.

### Added (audit pass — staking program: max supply + token metadata)

- **Immutable max-supply cap** — `Initialize` gained a required `max_supply`
  parameter (> 0, stored in `Config`, deliberately NOT changeable via
  `UpdateParams`). `GenesisMint` now fails with `MaxSupplyExceeded` (6028)
  unless the LIVE mint supply plus the amount stays at or below the cap
  (checked arithmetic; overflow fails closed). Reward minting
  (`Claim`/`Unstake`) is clamped to the remaining headroom so withdrawals
  can never fail because of the cap; the shortfall is forfeited and logged
  on-chain. New error `InvalidMaxSupply` (6029) for a zero cap.
- **Token metadata** — new one-shot admin instruction
  `CreateTokenMetadata{name,symbol,uri}` performing a hand-rolled borsh CPI
  to mpl-token-metadata `CreateMetadataAccountV3` (discriminant 33 — the
  enum index in the mpl source deployed to mainnet-beta, verified by
  executing the CPI against the real mainnet-cloned mpl program in the
  validator e2e — pinned by a byte-layout test): immutable metadata
  (`is_mutable = false`), config
  PDA as mint/update authority, canonical mpl PDA + program-id validation,
  byte-length limits (32/10/200) enforced before the CPI. New errors:
  `MetadataAlreadyExists` (6030), `InvalidMetadataProgram` (6031),
  `MetadataFieldTooLong` (6032). Client builder `create_token_metadata_ix`.
- Staking host unit tests 48 → 71 (cap boundaries incl. exact-cap and
  one-over, live-supply authority, overflow fail-closed, reward clamping at
  zero/partial headroom, claim-succeeds-at-cap, metadata guards + layout).
  New gated validator e2e `validator_e2e_max_supply_cap_and_metadata`
  (cap + metadata against a mainnet-cloned mpl program; NOT executed in the
  audit sandbox — no build-sbf/validator/internet there).
- New module file `crates/module-polymarket/src/collateral.rs` (ERC-20
  collateral reader + unit conversions with mock-RPC wire tests);
  `ctf.rs` address/word helpers shared crate-internally.
- Docs/config updated to match: `config.toml.example` (collateral/ctf_rpc
  semantics, `token_supply` ↔ on-chain `max_supply` mapping),
  `docs/STAKING.md`, `docs/MODULES.md`, `README.md` launch sequence +
  security model.

### Added (buyer / due-diligence documentation pass — no source code changed)

- 14 buyer-package documents under `docs/`: BUYER-OVERVIEW,
  CAPABILITY-MATRIX, BUYER-DUE-DILIGENCE, IP-COMPONENTS, THIRD-PARTY,
  BUYER-DEPLOYMENT, ACCEPTANCE-CHECKLIST, RELEASE-NOTES-0.1.0, BUYER-FAQ,
  SCOPE-BOUNDARY, SUPPORT-HANDOVER, BUYER-RISK-REGISTER,
  TECHNICAL-DIFFERENTIATORS, DELIVERY-MANIFEST (index).
- README "Buyer / engineering handover" section; `docs/HANDOVER.md` §1 and
  `release-manifest.json` `docs_count` updated for the new document set
  (13 → 27 files under `docs/`). The frozen engineering tree (commit
  `0e139c3`) is untouched: no Rust, SQL, config or CI file changed.

### Added (final delivery package — documentation + bundle tooling only)

- 9 final-delivery documents under `docs/`: FINAL-DELIVERY (single starting
  point), BUYER-QUICKSTART (18-step walkthrough), TECHNICAL-FACT-SHEET,
  SELLER-FACT-SHEET, SELLING-LISTING-SOURCE (factual listing source
  material — not advertising), DEMO-RUNBOOK (10 deterministic demos),
  EVIDENCE-INDEX (claim → evidence map), REPOSITORY-MAP (annotated tree),
  ARCHIVE-CHECKLIST (seller archive INCLUDE/EXCLUDE spec).
- `scripts/verify-delivery.sh` — fast, fail-closed bundle-integrity check
  (required files, version identity, docs count, hygiene, markdown links,
  invisible characters). Complements `release-check.sh`; builds/tests
  nothing.
- CAPABILITY-MATRIX and BUYER-RISK-REGISTER finalized to the delivery column
  schema; IP-COMPONENTS gained the ownership-transfer checklist;
  DELIVERY-MANIFEST indexes all 23 buyer/delivery docs; README/HANDOVER
  pointers and `release-manifest.json` `docs_count` (27 → 36) updated.
  Still zero changes to Rust, SQL, migrations, configs, Docker or CI files.

## [0.1.0] — initial handover release

First complete, internally verified release of the suite. Delivered state
(full evidence trail in `docs/archive/AUDIT.md`, test inventory in `docs/TESTING.md`):

### Added

- **Module 1 — Sniper** (`module-sniper`): pump.fun launch detection
  (PumpPortal WS, Yellowstone-style Geyser `transactionSubscribe`, poll
  fallback) and entry execution with PumpSwap/Raydium/Jupiter exit routing.
- **Module 2 — Copy trading** (`module-copy`): tracked-wallet mirroring with
  per-wallet rules, sizing, staleness guards and mirrored exits.
- **Module 3 — Polymarket** (`module-polymarket`): Gamma + CLOB REST/WS
  integration with EIP-712 v2 order signing and CTF ERC-1155 balance reads.
- **Module 4 — Staking program** (`programs/staking-suite`): native Solana
  program — reward mint, vault + fee treasury, per-second APY accrual,
  parameter timelock (queue/apply/cancel), two-step admin transfer,
  pause-deposits-only, hard parameter caps, one-time latched `GenesisMint`.
- **Module 5 — Telegram control** (`module-telegram`): deny-by-default RBAC,
  kill switch, module on/off, rate-limited alerts.
- **Control plane** (`server`): Axum REST (23 REST endpoints over 21
  `/api` routes) + WebSocket event feed (`/api/events`) + 4 infra routes —
  28 endpoints documented route-by-route in `docs/API.md` +
  embedded dashboard; liveness/readiness probes; Prometheus metrics with
  bounded labels; request-ID correlation; per-IP and per-principal rate
  limits; refusal to bind non-loopback without API auth.
- **Core** (`bot-core`): typed config with validation and env overrides,
  global risk engine (capacity, exposure, daily-loss auto-disable), OMS state
  machine with idempotency keys, restart-safe dedup (memory/Redis/Postgres),
  hash-chained append-only audit trail, JSONL journal with rotation and
  corrupt-line tolerance, intent journal + startup reconciliation,
  Postgres repositories with 11 forward-only migrations.
- **Distributed execution ownership** (`docs/DISTRIBUTED.md`): one logical
  execution ⇒ at most one active owner ⇒ at most one money-moving submission.
  Claim stores (Postgres authoritative, Redis, memory), leases + epochs +
  fencing, handoff grace for ambiguous outcomes, cross-replica kill-switch /
  module-flag sync, position-book sync, cluster-wide `GlobalRiskOracle`
  (tighten-only), and the append-only `execution_claim_events` lineage table.
- **Solana kit** (`solana-kit`): RPC retry/failover/fan-out, WS supervision
  with resubscribe, account cache (TTL + FIFO bounds), pump/raydium/pumpswap
  instruction builders, transaction executor with simulate-first policy and
  signer registry (multi-signer safe).
- **Operations**: Dockerfile (multi-stage, non-root, healthchecked),
  docker-compose stack (Postgres 16 + Redis 7, healthcheck-gated),
  `.env.template`, single-workflow CI (fmt/clippy `-D warnings`/build/test
  with real service containers, staking `build-sbf` + validator e2e,
  cargo-audit + cargo-deny hard gates, docker image build + smoke test),
  `scripts/release-check.sh` local release gate, machine-readable
  `release-manifest.json`, and thirteen docs under `docs/`.

### Fixed (during the release-engineering pass, pre-tag)

- **Audit chain append serialization** — `AuditRepo::append` previously read
  the chain head with `SELECT … ORDER BY id DESC LIMIT 1 FOR UPDATE`, which
  does not serialize concurrent writers under READ COMMITTED (a blocked
  writer's snapshot never sees the winner's new head row → the chain forks
  and `/api/audit/verify` reports a false break). Appends are now serialized
  by a transaction-scoped advisory lock
  (`pg_advisory_xact_lock(hashtext('audit_events_chain'))`). Regression
  tests: concurrent-append linearization + reordered/missing/duplicate row
  detection (`db_integration`).
- Toolchain-pin drift: the Dockerfile built on `rust:1.82` and the CI
  `program` job on unpinned `stable`, contradicting the `rust-toolchain.toml`
  pin (1.98.1). Both now use 1.98.1; `scripts/release-check.sh` gates the
  three-way consistency.
- Removed the placeholder `repository` URL (`example.com/...`) from the
  workspace manifest; stale test counts and an undocumented route-subset
  table in README corrected.

### Fixed (engineering-freeze pass, pre-tag)

- **Telegram bot-token leak into error strings** — the Bot API embeds the
  token in every request URL and `reqwest::Error`'s `Display` appends
  ` for url (…)` on send errors, so failed Telegram calls put the token into
  tracing logs / audit detail / alert text. Every reqwest error mapping in
  `module-telegram` now strips the URL (`Error::without_url()`); regression
  test `error_strings_never_contain_the_bot_token` exercises all four API
  methods against a closed loopback port and fails if the token ever appears
  in an error string.
- **Unused dependencies removed** (verified zero code references before
  removal, `cargo check` + full gate re-run after): `tokio-util` (core,
  solana-kit, server), `sha3` (module-polymarket — EIP-712 uses
  `tiny-keccak`), `serde_with` (workspace entry no crate referenced). They
  remain in `Cargo.lock` only where still required transitively.
- **Release metadata drift corrected:** control-plane route count and docs
  count in this file now match the source (26 `.route()` registrations /
  28 documented endpoints; 13 docs); `release-manifest.json` added as the
  machine-readable delivery manifest and wired into `release-check.sh`
  (required file + version consistency).

### Verification status at cut

- 521 application workspace tests (incl. 38 gated Postgres/Redis/
  distributed/two-replica integration tests), 48+2 staking host/e2e-gated
  tests — 0 failures; `scripts/release-check.sh` 20/20 gates PASS; fmt, clippy `-D warnings`, cargo-audit, cargo-deny
  clean. Per-pass evidence and the honest NOT-EXECUTED /
  ENVIRONMENT-BLOCKED list: `docs/HANDOVER.md` and `docs/TESTING.md`.
- The staking program has **not** had an external security audit; the
  declared program id is a pre-deploy placeholder. Do not deploy to mainnet
  until an independent audit passes (see `docs/SECURITY.md`).

[0.1.0]: initial release — no previous tags exist.

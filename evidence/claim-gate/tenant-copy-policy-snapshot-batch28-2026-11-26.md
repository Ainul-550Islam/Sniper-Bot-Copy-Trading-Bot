# Batch 28 — a tenant copy mirror freezes its effective policy before it may trade

Date: 2026-11-26. Base HEAD `d9891d6`, no commit made.
Environment: PostgreSQL 17 on 5432, Redis on 6379, scripted mock JSON-RPC node.
**No live chain, no live venue, no funded wallet, paper mode throughout.**

This batch closes the second of the two residuals Batch 26 recorded for
`crates/module-copy/src/tenant_executor.rs` (A033, *"freeze policy"*): the
pipeline received config as a per-call snapshot — equivalent in effect for the
duration of one call — but **nothing persisted which policy produced a
decision**. After a hot reload the mirror was unexplainable, and a replay of
the same leader event under a changed policy was indistinguishable from the
original. Polymarket already freezes its intent-time order type
(`OrderSignal` → `post_live`) and its fee policy (0077); copy had no durable
artifact at all.

---

## 1. The defect

`TenantCopyExecutor::process_trade(trade, feed, cfg)` takes `cfg` per call.
Inside one call the decision cannot drift — but the decision inputs (the
leader's `CopyWallet` rule, the module `CopyConfig`, the whole `RiskConfig`,
the execution mode and broadcast flags) were never written down. Concretely:

* a tenant mirrors a leader buy at 09:00 under `fixed_sol = 0.05`;
* the operator hot-reloads `fixed_sol = 0.5` at 09:05;
* the 09:00 `copy_events` row says `FILLED`, but no record anywhere says
  *under which sizing rule, slippage, risk envelope and execution mode* —
  the artifact an auditor (or the tenant) would need to explain the fill;
* re-processing the same leader event after the reload silently decides
  under the NEW policy: there is no frozen binding to conflict with.

The fee-policy precedent (`TenantIntentFeePolicyStore`, migration 0077)
already defines the correct shape for this repository: content-addressed,
append-only, identical replay vs conflict, RLS-forced. Copy now has the same
shape for its decision policy.

## 2. What changed (product code)

| File | Change |
|---|---|
| `crates/core/migrations/0091_copy_policy_snapshots.sql` | two append-only tables: `copy_policy_artifacts` (PK org+policy_id, `^cpol_[0-9a-f]{64}$` CHECK, jsonb object) and `copy_event_policy` (PK org+event_id, composite FK → artifacts RESTRICT, mode CHECK, policy index). Both RLS ENABLE+FORCE, `REVOKE UPDATE/DELETE` from `bot_app`, `GRANT SELECT/INSERT` to `bot_app`+`bot_system` |
| `crates/core/src/trading_repository/copy/policy.rs` | `TenantCopyPolicy`, `PolicyFreeze::{Inserted, IdenticalReplay}`, `canonical_policy_json` / `policy_id_for` (sorted-key canonical JSON; array order meaningful), `TenantCopyPolicyStore::{freeze, get, events_for_policy}` + 3 unit tests |
| `crates/module-copy/src/policy_snapshot.rs` | `CopyPolicySnapshot::{capture, from_rule, slippage_pct, default_slippage_pct, leader_paused}` — the document is `leader_rule` + `copy` (**wallets emptied**) + `risk` + `execution{mode, allow_live_trading, priority_fee_micro_lamports, use_jito, jito_tip_lamports, compute_unit_limit}` + 5 unit tests |
| `crates/module-copy/src/tenant_executor.rs` | `TenantCopySink` gains a **required** `record_policy(context, event_id, snapshot)`; `freeze_policy` runs **after tenant-local dedup, before `process_event`**; a refusal releases the LOCAL sighting (never the shared dedup mark), records the error and rejects with the new reason |
| `crates/module-copy/src/event.rs` | `RejectReason::PolicyUnavailable` / `"POLICY_UNAVAILABLE"`, `ALL` 30 → **31**, mapped to the `Failed` stage |
| `crates/server/src/module_runtime/tenant_module_factory.rs` | `RepoCopySink::new` now takes the policy store (5 args); `record_policy` = scope check → `TenantCopyPolicyStore::freeze`; `build_copy` wires it |

### Addressing and freeze semantics

The address is `cpol_` + sha256 of the canonical (sorted-key) JSON of the
document, so the same policy always derives the same id and any value change
derives a different one. `copy.wallets` is emptied inside the document:
following ANOTHER leader must not change THIS leader's policy address, and
other leaders' rules must not leak into this artifact.

`freeze(write_scope, snapshot)` verifies, in order:

1. the write scope's organization == the snapshot's organization
   (`TenantMismatch` — a security event, never retried);
2. non-blank `event_id`/`leader`, object document, and **`policy_id` IS the
   digest of the document** (`Validation` — a caller cannot label a policy
   with a borrowed address; checked before any SQL);
3. the artifact row is inserted `ON CONFLICT DO NOTHING`; if it already
   exists, the STORED document must itself hash to the address — a mismatch
   is `Conflict` (the address space is corrupted; refuse rather than bind an
   event to a document nobody can reproduce);
4. the event binding is inserted `ON CONFLICT DO NOTHING`; if the event was
   already decided, the stored `(policy_id, leader, mode)` triple is compared:
   identical ⇒ `IdenticalReplay`, different ⇒ **`Conflict`, never an
   overwrite** — overwriting would erase the only record of what the first
   decision was made under.

One artifact is shared by every event decided under the same policy
(`events_for_policy` counts the bindings); the binding is per event. Both
tables are append-only: `bot_app` has no UPDATE/DELETE privilege, and RLS is
forced, so even the table owner's app path is policy-checked.

### Fail-closed executor gate

`freeze_policy` runs after the tenant-local dedup check and **before**
`bot.process_event` — before the pipeline can size, build or broadcast
anything. On refusal:

* the event is rejected with `POLICY_UNAVAILABLE` (terminal stage `Failed`);
* the LOCAL sighting is released so a retry can ask again (the freeze is
  idempotent); a shared dedup mark is never released;
* the module's `last_error` records `tenant copy policy freeze failed: …`
  and the failure is traced with the event id and policy address;
* nothing is booked, nothing is broadcast.

An unfollowed leader has no policy to freeze (`capture` → `None`); the
pipeline refuses it as `LEADER_UNKNOWN` exactly as before — the gate does not
invent a policy for a leader the tenant does not follow.

## 3. Regression suites (new)

### Unit tests — 8

* `bot-core` `trading_repository::copy::policy::tests` (3): key order does
  not change the address; any value change does; the address is well-formed
  (`cpol_` + 64 lowercase hex).
* `module-copy` `policy_snapshot::tests` (5): an unfollowed leader has no
  policy; the same policy captures to the same address; a policy change
  changes it; following another leader does not change this leader's
  policy; the document carries the decision inputs (sizing rule, slippage
  override and default, paused flag, mode).

### `crates/module-copy/tests/tenant_policy_freeze.rs` — 5 tests, hermetic

Real issued tenant contexts, the real staged pipeline against the scripted
mock node, a tenant-capable risk oracle, and a `FreezeSink` that logs every
call in order:

1. `the_policy_is_frozen_before_the_pipeline_decides` — one mirror ⇒ one
   frozen policy for the bound organization, the address equals the capture
   of the config the pipeline received, and the policy call **precedes every
   position and fill call** in the sink's log;
2. `a_policy_change_between_events_freezes_a_different_artifact` — a config
   change between two leader events derives a different address; the first
   artifact is untouched;
3. `a_sink_that_refuses_the_freeze_prevents_the_mirror_entirely` — no
   position, no trade, no fill, `POLICY_UNAVAILABLE`, `last_error` names the
   freeze; a later retry after the sink recovers succeeds and freezes once;
4. `an_unfollowed_leader_freezes_nothing` — no policy call at all;
5. `each_tenant_freezes_its_own_policy_from_its_own_config` — two tenants
   on one shared state derive different artifacts from their own configs
   (the shared book still refuses the second mirror on the same mint — the
   B27 limit — but the freeze happens first, for each tenant).

### `crates/server/tests/copy_policy_snapshot_pg.rs` — 5 tests, real PostgreSQL

1. `a_tenant_mirror_freezes_its_policy_before_it_trades` — **end to end**:
   live runtime row + active signer binding + a `TenantModuleFactory`-built
   copy engine runs a real mirror against the mock node (`Filled`); the
   artifact and the event binding exist for the acting tenant, the address
   equals the capture of the config the pipeline received, the document
   carries the sizing rule and the risk envelope, and another organization
   sees neither the binding nor the document (the fill/position durability
   itself is proved by the B27 suite, which runs alongside);
2. `an_identical_refreeze_replays_and_a_changed_policy_conflicts` —
   `Inserted` → `IdenticalReplay` → `Conflict`; the original artifact and
   binding survive; a refused re-freeze adds no binding;
3. `a_policy_id_that_is_not_the_documents_digest_is_refused` — a borrowed
   address and a malformed address are both `Validation`, before SQL;
4. `one_artifact_is_shared_by_many_events` — three events under one policy
   ⇒ one artifact row, three bindings, `events_for_policy == 3`;
5. `a_foreign_sink_cannot_freeze_and_the_tables_are_append_only` — a sink
   built for another organization is refused before the database; as
   `bot_app`, UPDATE and DELETE on both tables are privilege-denied, and
   the RLS probe sees only the acting tenant's rows.

## 4. Inverted witnesses (RED → GREEN)

Each inversion was applied to the real source, run, and restored
byte-for-byte (sha256 verified). Logs: `/home/user/b28-inverted-witness.log`,
`/home/user/b28-inverted-witness-pg.log`. Runners:
`/home/user/run-b28-inverted-witness.py`,
`/home/user/run-b28-inverted-witness-pg.py`.

| Witness | Inversion | Result |
|---|---|---|
| **W1** — pre-B28 shape | the `freeze_policy` gate removed from the decision chain | **RED** exit 101 — 4 of 5 hermetic tests fail (ordering, config-change, refusal, per-tenant); only the unfollowed-leader test survives, as it must |
| **W2** — digest guard removed | `freeze` no longer verifies `policy_id` == sha256(document) | **RED** exit 101 — the tamper test fails: a borrowed address is `Inserted` |
| **W3** — conflict becomes overwrite | a changed policy UPDATEs the frozen binding instead of refusing | **RED** exit 101 — the replay/conflict test fails: the changed re-freeze returns `IdenticalReplay` |
| restored | batch 28 code in place | **GREEN** — hermetic 5/0, PG 5/0 |

W1 is the honest "before" witness: with the gate reverted, the pipeline
decides and books a mirror with no frozen policy anywhere — the pre-B28
behaviour the residual described.

## 5. Targeted regression (fresh runs, `--test-threads=1`, `-j 2`)

| Suite | Result |
|---|---|
| `module-copy --test tenant_policy_freeze` (new) | **5 / 0** |
| `module-copy --test tenant_fill_accounting` | **5 / 0** |
| `module-copy --test tenant_execution` | **13 / 0** |
| `module-copy --test tenant_position_isolation` | **4 / 0** |
| `module-copy --test copy_platform_fee` | **12 / 0** |
| `module-copy --test copy_buy_prebroadcast_fencing` | **8 / 0** |
| `sniper-suite --test copy_policy_snapshot_pg` (new) | **5 / 0** |
| `sniper-suite --test copy_tenant_fill_accounting_pg` | **4 / 0** |
| `sniper-suite --test tenant_module_factory_pg` | **6 / 0** |
| `bot-core --lib` | **902 / 0** (was 899; +3 addressing tests) |
| `module-copy --lib` | **152 / 0** (was 147; +5 capture tests) |
| `sniper-suite --lib` | **1100 / 0** |

Log: `/home/user/b28-targeted.log`. No `NOT_RUN` line in any of them.

## 6. Full coverage and gates

Product code changed in this batch, so the **whole integration surface was
re-run**, not just the touched suites: `run-b28-full-coverage.py` builds one
target, runs it, records the real result and deletes the binary before the
next (disk-bounded), with `POSTGRES_URL`, the RLS logins,
`POSTGRES_MIGRATION_URL` and `REDIS_URL` set and every live-venue variable
removed.

| Run | Result |
|---|---|
| **Full coverage** — every integration target in the workspace | **237 targets · 1,419 passed / 0 failed / 0 ignored · 10 NOT_RUN · 1,796 s** |
| Per crate (targets / passed) | bot-core 40/241 · module-copy 22/140 · module-polymarket 16/107 · module-sniper 21/148 · module-telegram 13/120 · sniper-suite 104/468 · solana-kit 21/195 |
| **Workspace lib tests** | **3,482 passed / 0 failed / 0 ignored** (core 902, copy 152, poly 185, sniper 256, telegram 297, sdk 34, suite 1,100, kit 556) |
| Combined | **4,901 assertions green**, zero failures |
| **Release gates** (`run-b28-final-gates.sh`) | **13 / 13, EXIT=0** — fmt, fmt --check, clippy `--workspace --all-targets -D warnings`, generate-stats, sync-doc-stats, regen-open-remaining, regen-snapshot, update-release-manifest, verify-package-clean, verify-migration-graph, audit-test-env-guards, export-openapi --check, check-protocol-drift |

**One coverage failure, honestly recorded and resolved.** The first coverage
pass recorded `batch6_transaction_readiness` exit 101 (11p/1f):
`release_manifest_counts_and_version_are_current` expected `rust_files = 940`
but the tree has **944** (this batch added `policy.rs`, `policy_snapshot.rs`,
`tenant_policy_freeze.rs`, `copy_policy_snapshot_pg.rs`). That is manifest
staleness, not a product defect. The gates regenerated the manifests
(`update-release-manifest` EXIT=0) and the target was **re-run unchanged**:
**12 / 0**, no NOT_RUN. The TSV row reflects that post-gates re-run and the
raw log carries the correction note.

The **10 NOT_RUN** are the five live-gated targets (`live_funded_preflight`,
`live_latency_probe`, `live_polymarket_roundtrip`, `live_pumpfun_roundtrip`,
`live_pumpswap_roundtrip`), each printing two `NOT_RUN` lines. They are
recorded as NOT_RUN, never as passes: no funded wallet and no live venue
exists here.

Logs: `/home/user/b28-full-coverage.tsv`, `/home/user/b28-coverage-raw.log`,
`/home/user/b28-lib.log`, `/home/user/b28-final-gates.log`.
Manifests after this batch: product files **2,284**, Rust files **944**,
docs **182**, migrations **91**; `verify-package-clean` **CLEAN** (2,286 files
audited).

### Post-evidence re-verification

After this document and the ledger/GAP updates were finalized, the snapshot
and release manifests were regenerated again and the packaging gate re-run:
`verify-package-clean` **CLEAN**, `cargo fmt --all --check` clean, and the
document/manifest contracts re-proved — `batch6_transaction_readiness`
**12/0**, `release_manifest_integration` **4/0**, `buyer_package_integration`
**3/0**. `cargo fmt` had reflowed the `freeze_policy` signature in
`tenant_executor.rs` (outside the patched region); the W1 anchor was verified
intact and the hermetic witness **re-run against the final formatted source**
with the same RED → GREEN verdict (4/5 RED inverted, 5/0 restored), not
assumed. `policy.rs` was byte-identical to the witnessed source, so W2/W3
stood. No `INVERTED WITNESS` marker remains anywhere in `crates/` (grep count
0). Part A A033 moved PARTIAL → **DONE** (ledger: DONE 166 · PARTIAL 1 ·
REFUSED 3 · RUN 1 = 171); the GAP copy `tenant_executor.rs` row is **DONE**
with the limits recorded; GAP inventory 139 rows (DONE 83 / OPEN 3 /
PARTIAL 37 / other 16).

## 7. Limits — what this does NOT prove

* **The artifact records the decision inputs; it does not authorize the
  trade.** The risk engine, the live fence and the pipeline still decide.
  The freeze is a durability and explainability guarantee, not a permission.
* **The global accounting ledger is still deployment-scoped** (the B27
  limit, unchanged): this batch adds no ledger posting and no second
  accounting event.
* **A shared deployment persistence pump can still claim the same global
  `trades.id` first** (the B27 limit, unchanged); the tenant append then
  conflicts and fails closed.
* **Ownership and the shared-book single-mirror-per-mint rule are
  in-process state** (the B27 limits, unchanged). The hermetic two-tenant
  test shows the freeze happens for each tenant even when the shared book
  refuses the second mirror; no crash/restart end-to-end PostgreSQL witness
  was run for the freeze path in this batch.
* **The factory is still not wired into `main.rs`** (the B27 limit,
  unchanged): the end-to-end PG test builds the engine through
  `TenantModuleFactory`, which is the object production builds, but the
  server binary does not yet construct tenant executors at startup.
* **`copy.wallets` is emptied inside the document by design.** The artifact
  proves which rule sized THIS mirror; it deliberately does not carry other
  leaders' configuration. A reader who needs the full wallet list at decision
  time must consult config history, which this batch does not snapshot.
* Paper mode against a mock node: no broadcast, no venue-proven fees. The
  `fee` field of a copy fill remains `0.0` — "not separately reported", not
  "proven free".

# Part A batch 16 — landing router → executor wiring + send-error classification fix (2026-11-26)

**Scope:** make the batch-8 landing surface reachable from the executor, and fix
the classification defect that connection would have inherited. Offline evidence
only; no live send, no provider account, no funded wallet.

---

## 1. Why this batch existed

`crates/solana-kit/src/landing/` shipped in batch 8 with `LandingService`,
breaker-wrapped routes, parallel first-acceptance and a tip policy. Its own
config doc said "use the landing router instead of the executor's built-in
broadcast modes" — but **no code consulted it**. `grep -n 'LandingService'
crates/solana-kit/src/execute.rs` returned nothing. The feature was configuration
with no consumer.

## 2. The defect found FIRST (red test before any fix)

Two adjacent tests in the same file asserted opposite safety verdicts for the
same real event:

| Path | Input | Asserted |
|---|---|---|
| `SendError::from_rpc` (typed) | `RpcErrorClass::RateLimited`, `"http 429"` | **Ambiguous** |
| `classify_send_error` (text) | `"HTTP 429 Too Many Requests"` | **Definite** |

The typed path's own comment gives the reason: *"a gateway can rate-limit after
forwarding the transaction"*. The text path kept a private word table where
`429` / `rate limit` / `too many requests` were DEFINITE **and** DEFINITE beat
every transport marker.

Consequences:

1. A gateway 429 arriving after a forward was recorded as a trade that can never
   land ⇒ `SendFailed`. It may still land. A retry on top of that can
   double-spend. This is a money-path defect, not a cosmetic one.
2. Because DEFINITE won outright, a transport failure whose text merely contained
   `invalid` (e.g. `invalid peer certificate`) was also definite.
3. **The landing routes report failures as text**
   (`BotError::http("landing nozomi http 429 …")`), so wiring them without this
   fix would have imported the unsafe verdict into every new route.

`broadcast_jito` had already learned this locally — it carries the comment "Do
not classify these errors by matching words such as 'invalid'" and forces
`Ambiguous` for its HTTP failures. The shared classifier had not.

**Red evidence (executed before the fix):**

```
running 1 test
test execute::tests::a_gateway_rate_limit_is_ambiguous_on_every_path ... FAILED
assertion `left == right` failed: text and typed verdicts disagree for TooManyRequests: rate limit exceeded
  left: Definite
 right: Ambiguous
test result: FAILED. 0 passed; 1 failed; 0 ignored; 546 filtered out
```

## 3. The fix

`classify_send_error` no longer owns a word table. It delegates to
`crate::provider::classify_message` — the typed path's source of truth — and maps
exactly as `from_rpc`:

* `Timeout` / `Transport` / `Unavailable` / `RateLimited` → **Ambiguous**
* `Blockhash` → **Definite**
* `Permanent` → Definite only with an explicit rejection marker (`blockhash`,
  `block height`, `invalid`, `sanitize`, `insufficient funds`, `rejected`,
  `simulation`); otherwise **Ambiguous**.

The last rule preserves the pre-existing conservative default:
`classify_message` returns `Permanent` both for a recognised rejection and as its
fallback for unknown text. On the typed path a response is known to exist; on the
text path it is not.

### An existing test expectation was corrected, not relaxed

`classify_send_error_matrix` asserted the two rate-limit messages were Definite.
They moved to the Ambiguous list with the reason inline, and two new ambiguous
cases were added (`tls handshake failed: invalid peer certificate`,
`landing nozomi http 503 Service Unavailable`). All genuine rejections
(blockhash ×2, unsanitized, insufficient funds, simulation failed) still assert
Definite, and the new parity test locks the two paths together. The direction of
the change is **more conservative**: outcomes previously assumed dead are now
confirmed from the chain.

## 4. The wiring

| Piece | Detail |
|---|---|
| `BroadcastMode::Landing` | chosen by `exec_policy_from_config` when `landing.enabled`; supersedes `use_jito` / `jito_race` |
| `Executor::with_landing` / `landing_route_count` | explicit injection + introspection |
| `attach_landing(executor, &cfg)` | no-op when disabled; logs route count when attached |
| Attach sites (4) | `module-copy/src/lib.rs` entries, `module-copy/src/exit.rs` sweeper, `module-sniper/src/lib.rs` entries **and** its independent exit sweeper |
| Dispatch sites (2) | `run` and `run_prebuilt` |

Fail-closed contract:

| Situation | Verdict |
|---|---|
| mode Landing, no service | `LANDING_NOT_CONFIGURED` — **Definite** (nothing sent) |
| no signature on the built tx | `LANDING_UNSIGNED` — **Definite** |
| route echoes a different signature | `LANDING_SIGNATURE_MISMATCH` — **Ambiguous** (does not prove ours was not forwarded) |
| route 429 / 5xx / transport | **Ambiguous** via the fixed classifier |
| route explicit rejection | **Definite** |
| enabled but unbuildable routes | no service + mode Landing ⇒ every send refused, logged at error level |

Unlike `Race`, Landing **never** degrades to plain RPC: an operator who chose
private routes must not have their transaction quietly handed to a public RPC.
`attach_landing` returns `Executor` (not `BotResult`) because the modules'
constructors are infallible — the refusal is enforced at the money path rather
than swallowed. `Config::validate` already rejects such a config at startup
(batch 8), so that branch means post-validation mutation.

Acceptance ≠ landing: the intent only reaches `Pending`, and confirmation still
comes from the chain. Bytes are sent **as built** (no re-sign/re-serialize/tip
mutation). The signature returned to the lifecycle is **ours**. The accepting
route and provider receipt are recorded in the durable ledger transition reason
(`accepted in N ms via landing route nozomi (receipt …)`) and an `info!` log — no
new `ExecutionResult` column, deliberately, to avoid churn in a serialized struct
with three literal constructors.

The prebuilt path matters: the Jito arms downgrade externally-signed wraps
(`instructions` empty) to RPC. Landing does not — the routes need neither an
instruction list nor a tip. The test uses exactly that shape.

## 5. Gate results (executed here)

| Gate | Result |
|---|---|
| `solana-kit` lib | **554 / 0** (was 546; +8 tests) |
| `bot-core` lib | **863 / 0** |
| `module-copy` lib | **141 / 0** |
| `module-sniper` lib | **255 / 0** |
| `module-telegram` lib | **169 / 0** |
| `sniper-suite` lib | **1061 / 0** |
| `solana-kit` integration tests | 16/15/20/13/15/2/11/11 — all 0 failed |
| clippy, **6 crates**, `--lib --tests -D warnings` | **exit 0** |
| `cargo fmt --check`, 6 crates | clean |
| `openapi_router_conformance` / `fresh_tenant_contract` / `openapi_artifact` | 3/0, 11/0, 7/0 |
| OpenAPI `--check` | **exit 0**, v2.4.0, **208 paths**, current (no API change) |
| `verify-migration-graph.sh` | **88** contiguous (no new migration) |
| `check-protocol-drift.sh` | **STATIC_OK** |
| `generate-stats.sh` → `sync-doc-stats.py` | 16 keys; 28 markers updated (solana-kit count), then **0**; `--check` 0 after manifests too |
| `audit-test-env-guards.py --check` | 103 mutators / 88 guarded / 15 reviewed / **0 new gaps** (batch-15 invariant holds) |
| GAP inventory | **139** rows (DONE 79 / OPEN 10 / PARTIAL 34 / other 16) — unchanged |
| snapshot manifest | 2188 tracked files |
| `verify-package-clean.sh` | **2218 files, CLEAN, exit 0** (2216 before this batch; +wiring doc +this evidence file) |
| git | HEAD **d9891d6**, **no commit**; **61 mode-only** diffs unchanged |

Docs written: `docs/LANDING-EXECUTOR-WIRING.md`, a `CHANGELOG.md` `[Unreleased]`
entry, and a PARTIAL entry in `docs/KNOWN-LIMITATIONS.md`.

## 6. NOT_RUN / environment refusals

* **PostgreSQL: 15 gated tests, all NOT_RUN** (`--nocapture`): legs 4, settings 3,
  discovery 2, pump 3, refresh 3.
* **`check-rls-coverage.sh` prints `FAIL: Docker or a local PostgreSQL
  installation with initdb/pg_ctl is required`** — an environment refusal,
  recorded as **NOT_RUN**, not a coverage pass.
* No live landing, no devnet/mainnet send, no provider HTTP round trip.

## 7. Mid-work failures (reported)

1. **Seventh sandbox restart.** `~/.cargo`, `~/.rustup`, `target/`, `/swapfile`
   and `/tmp/gitleaks` were gone. Restored: 6 GiB swap, rustup **1.98.1** minimal
   + rustfmt + clippy, gitleaks **8.28.0**. All gates above ran after the restore.
2. First compile: `E0004 non-exhaustive patterns: BroadcastMode::Landing not
   covered` at the **second** dispatch site (`run_prebuilt`) — the initial patch
   covered only `run`. Fixed by adding the landing arm there too (this is exactly
   why the enum variant was added: the compiler found the missed site).
3. First compile also failed on a hand-rolled test transaction
   (`VersionedMessage::new_legacy` does not exist in this SDK; `Keypair::pubkey`
   needs the `Signer` trait). Replaced with the repo's existing offline
   `dummy_tx()` helper instead of inventing a new construction.

## 8. What this batch does NOT establish

* **No live landing proof.** Eight offline tests with a scripted provider do not
  show a landing-rate or latency improvement. No provider account, no funded
  wallet, no mainnet send.
* **The six newer vendor layouts remain unverified** and still refuse at build
  time (`layout_verified = false`). Nothing here verifies a wire format or guesses
  a URL or a minimum tip.
* **No tip instruction is inserted** by the landing arm. `landing.tip` policy
  exists but routes that require a tip transfer are not satisfied by this batch.
* **ShredStream** stays behind its feature gate, refusing the unverified gRPC wire.
* Unknown provider error text is **ambiguous by design** — conservative, but not
  a proof that every vendor's wording is classified correctly.
* Unchanged: no chain observer, so `market_trade_legs` and `leader_stats` remain
  empty (`empty_observation`). No RLS proof, no live billing/custody.

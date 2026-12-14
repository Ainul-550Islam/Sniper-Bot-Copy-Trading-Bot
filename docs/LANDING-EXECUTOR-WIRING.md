# Landing router → executor wiring (Part A batch 16)

Batch 8 shipped the landing surface (`landing/`: tip policy, standard
`sendTransaction` route, six newer provider labels behind `layout_verified`,
parallel first-acceptance, circuit breakers, `LandingService`). It was **never
reachable from the executor** — `LandingConfig`'s own doc comment said "use the
landing router instead of the executor's built-in broadcast modes", but no code
consulted it. This batch connects it, and fixes a classification defect the
connection would otherwise have inherited.

---

## 1. The defect found first (red test, then fix)

Two adjacent tests in `crates/solana-kit/src/execute.rs` asserted **opposite
safety verdicts for the same real event**:

| Path | Input | Verdict |
|---|---|---|
| typed (`SendError::from_rpc`) | `RpcErrorClass::RateLimited`, `"http 429"` | **Ambiguous** — "a gateway can rate-limit after forwarding the transaction" |
| text (`classify_send_error`) | `"HTTP 429 Too Many Requests"` | **Definite** |

The text table listed `429` / `rate limit` / `too many requests` as DEFINITE and
let DEFINITE beat every transport marker. Consequences:

* A gateway 429 on `sendTransaction` can arrive **after** the transaction was
  forwarded. `Definite` tells the executor the trade can never land, so it is
  recorded as failed — while it may still land. That is a money-path error, and
  a retry on top of it can double-spend.
* Because DEFINITE won outright, a transport failure whose text merely contained
  `invalid` (e.g. `invalid peer certificate`) was also called definite.
* The landing routes report failures **as text** (`BotError::http("landing
  nozomi http 429 …")`), so wiring them without this fix would have imported the
  unsafe verdict into every new route.

`broadcast_jito` had already learned this lesson locally — it carries the
comment "Do not classify these errors by matching words such as 'invalid'" and
forces `Ambiguous` for its HTTP failures. The shared text classifier had not.

**Proof before the fix** (`a_gateway_rate_limit_is_ambiguous_on_every_path`):

```
assertion `left == right` failed: text and typed verdicts disagree for TooManyRequests: rate limit exceeded
  left: Definite
 right: Ambiguous
```

**Fix:** `classify_send_error` no longer owns a word table. It calls
`crate::provider::classify_message` — the typed path's source of truth — and maps
the result exactly as `from_rpc` does:

* `Timeout` / `Transport` / `Unavailable` / `RateLimited` → **Ambiguous**
* `Blockhash` → **Definite**
* `Permanent` → Definite **only** with an explicit rejection marker
  (`blockhash`, `block height`, `invalid`, `sanitize`, `insufficient funds`,
  `rejected`, `simulation`); otherwise **Ambiguous**.

That last rule preserves the existing conservative default. `classify_message`
returns `Permanent` both for a recognised rejection *and* as its fallback for
unknown text; on the typed path a response is known to exist, on the text path it
is not, so unknown text must stay ambiguous.

### An existing test's expectation was changed — deliberately

`classify_send_error_matrix` asserted `"TooManyRequests: rate limit exceeded"`
and `"HTTP 429 Too Many Requests"` were **Definite**. Those two entries moved to
the Ambiguous list, with the reason inline. This is a **correction of an unsafe
expectation**, not a relaxation to make new code pass: the sibling test in the
same file already required Ambiguous for the typed equivalent, and the new parity
test now locks both paths together. Genuine rejections (blockhash, unsanitized,
insufficient funds, simulation failure) still assert Definite, and two new cases
(`invalid peer certificate`, `http 503`) assert Ambiguous.

## 2. The wiring

* **`BroadcastMode::Landing`** — selected by `exec_policy_from_config` when
  `landing.enabled` is on. It supersedes `use_jito` / `jito_race`, because the
  router owns route choice, breakers and parallel first-acceptance.
* **`Executor::with_landing(Arc<LandingService>)`** and
  **`attach_landing(executor, &cfg)`**. The latter is a no-op when landing is
  disabled, so an unconfigured deployment is byte-for-byte unchanged.
* Attached at **all four** trading-module executor constructions:
  `module-copy/src/lib.rs` (entries), `module-copy/src/exit.rs` (exit sweeper),
  `module-sniper/src/lib.rs` (entries **and** the independent exit sweeper).
  Exits move money too, so they get the same routes.
* Both broadcast dispatch sites are covered: `run` and `run_prebuilt`.

### Fail-closed, never a silent downgrade

`BroadcastMode::Race` degrades to plain RPC when no `jito_url` is set.
`Landing` deliberately does **not**:

| Situation | Behaviour |
|---|---|
| mode `Landing`, no service attached | `LANDING_NOT_CONFIGURED`, **Definite** (nothing was sent) |
| built tx carries no signature | `LANDING_UNSIGNED`, **Definite** |
| route echoes a **different** signature | `LANDING_SIGNATURE_MISMATCH`, **Ambiguous** — the chain decides |
| route returns a gateway 429/5xx or transport error | **Ambiguous** (via the fixed classifier) |
| route returns an explicit rejection | **Definite** |
| `landing.enabled` but routes unbuildable | no service attached + mode `Landing` ⇒ every send refused; logged at error level |

An operator who chose private routes must not have their transaction quietly
handed to a public RPC. `attach_landing` returns `Executor` rather than
`BotResult<Executor>` because the modules' constructors are infallible; the
refusal is enforced at the money path instead of being swallowed.
`Config::validate` already rejects an enabled-but-unbuildable landing config at
startup (batch 8), so that branch means the config was mutated after validation.

### Acceptance is not landing

A route's acceptance only moves the intent to `Pending`; confirmation still comes
from the chain, exactly as for RPC/Jito. The bytes are handed over **as built** —
no re-signing, re-serialization or tip mutation (the `LandingProvider` contract
forbids it). The signature returned to the lifecycle is **ours**, never the
route's string.

The accepting route and its provider receipt are recorded in the durable ledger
transition reason (`accepted in 12 ms via landing route nozomi (receipt …)`) and
in an `info!` log. No new `ExecutionResult` column was added — deliberate, to
avoid churn in a serialized struct that three literals construct.

## 3. Tests (hermetic, no network, no provider account)

`ScriptedRoute` implements `LandingProvider` from a script; transactions are
signed offline via the existing `dummy_tx()` helper.

1. `landing_without_a_service_is_refused_and_never_uses_rpc`
2. `landing_acceptance_returns_our_signature_and_the_provider_receipt`
3. `a_route_echoing_a_different_signature_is_ambiguous_not_definite`
4. `a_gateway_rate_limit_from_a_route_stays_ambiguous`
5. `an_explicit_route_rejection_is_definite`
6. `landing_config_selects_the_landing_mode_and_supersedes_jito`
7. `attach_landing_is_a_noop_when_disabled_and_refuses_when_unbuildable`
8. `a_gateway_rate_limit_is_ambiguous_on_every_path` (the defect parity test)

The prebuilt test uses the externally-signed shape (`instructions` empty), which
the Jito arms downgrade to RPC — proving Landing does not.

## 4. Not claimed

* **No live landing proof.** No provider account, no funded wallet, no mainnet
  send. Every test is offline; a real landing-rate improvement is **not**
  established by this batch.
* **The six newer provider layouts are still unverified.** `layout_verified =
  false` still refuses the route at build time; nothing here verifies a vendor
  wire format or guesses a URL or a minimum tip.
* **No tip payment is wired.** `landing.tip` policy exists (batch 8) but the
  executor's landing arm does not insert tip instructions — it sends the bytes
  the builder produced. Tip insertion for routes that require one remains open.
* **ShredStream** stays behind its feature gate and refuses the unverified gRPC
  wire.
* The classification fix makes the executor **more conservative**, never less:
  outcomes previously assumed dead are now confirmed from the chain. It does not
  prove that every provider's error text is classified correctly — unknown text
  is ambiguous by design.

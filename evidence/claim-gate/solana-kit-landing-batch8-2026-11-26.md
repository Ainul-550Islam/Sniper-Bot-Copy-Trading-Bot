# Batch 8 — solana-kit landing: tip policy, routes, parallel router, nonce, ATA pre-warm, ShredStream gate

Date: 2026-11-26 (Asia/Dhaka). Scope: PART-A-SPEC.md execution order item 8 —
"solana-kit landing enhancements". Server crypto-billing/data-plane and live
harnesses remain batches 9–10.

## What was built

| File | Role |
|------|------|
| `crates/solana-kit/src/landing/tip_policy.rs` | Integer-lamport tip policy: `fixed`/`percentile` (nearest-rank), clamp `[floor, ceiling]`, bounded escalation toward ceiling, provider-minimum raise (honored even above ceiling). No I/O, no invented distribution. |
| `crates/solana-kit/src/landing/send_transaction.rs` | Standard Solana `sendTransaction` route (base64, skipPreflight, maxRetries:0) with a configurable label. NO vendor extra, NO proprietary format. |
| `crates/solana-kit/src/landing/parallel.rs` | `send_parallel`: same signed bytes to every route, first ACCEPTANCE wins; a fast failure does not win; no acceptance in the window ⇒ AMBIGUOUS. |
| `crates/solana-kit/src/landing/factory.rs` | Config → breaker-wrapped routes with explicit refusals (`empty_url`, `layout_unverified`, `unknown_name`, `client_build`); `LandingService` dispatches sequential/parallel. |
| `crates/solana-kit/src/nonce.rs` | Durable-nonce LOCAL one-use anti-reuse guard (`NonceGuard` + bounded `NonceTracker`). Not an on-chain authority check. |
| `crates/solana-kit/src/ata_prewarm.rs` | Idempotent create-ATA planner (derives ATA, builds `create_associated_token_account_idempotent`), deduped + capped batch. Pure/offline. |
| `crates/solana-kit/src/shredstream.rs` | Feature-gated ShredStream config gate. Enabled config without the `shredstream` feature ⇒ refused; even with the feature the unverified gRPC wire is refused (no fabricated handshake). |
| `crates/solana-kit/examples/landing_benchmark.rs` | OFFLINE micro-benchmark (local routes, no socket, no signing, no funds). |
| `crates/solana-kit/Cargo.toml` | Added `shredstream` cargo feature (default off). |

## Provider discipline (the hard rule)

- `jito` → the proven bundle adapter; `helius` → the proven `sendTransaction`
  adapter (both pre-existing, unchanged).
- The six newer labels (`nozomi`, `zeroslot`, `nextblock`, `bloxroute`,
  `astralane`, `blockrazor`) map ONLY to the standard Solana `sendTransaction`
  route, and ONLY when the operator sets `layout_verified = true`. **Their
  proprietary vendor layouts were NOT verified in this batch** — with the
  default `layout_verified = false` every one of them refuses. No vendor URL,
  minimum tip, or proprietary wire format is guessed. A vendor needing a
  proprietary format must get its own verified adapter before enablement.
- Tips come from config (`min_tip_lamports`, operator-supplied) and the tip
  oracle sample; the policy raises to a verified minimum, never guesses one.
- ShredStream: the feature compiles the gate; the real shred-proxy gRPC client
  is a follow-up requiring a verified proto/fixture. `ShredstreamIntake::spawn`
  refuses `layout_unverified` rather than fabricate a handshake.

## Executed gates (this batch)

| Gate | Result |
|------|--------|
| `cargo test -p solana-kit --lib` | **546 passed; 0 failed; 0 ignored** (+37 new) |
| `cargo test -p solana-kit --lib --features shredstream` | **546 passed; 0 failed** (feature-gated test path exercised) |
| `cargo test -p bot-core --lib` | **843 passed; 0 failed** |
| `cargo test -p module-copy --lib` | **127 passed; 0 failed** |
| `cargo test -p module-sniper --lib` | **255 passed; 0 failed** |
| `cargo test -p module-telegram --lib` | **167 passed; 0 failed** |
| `cargo test -p sniper-suite --lib` | **1022 passed; 0 failed** |
| clippy `-p solana-kit --lib --tests --examples -D warnings` (± feature) | exit 0 |
| clippy `-p bot-core -p module-copy -p module-sniper -p module-telegram -p sniper-suite --lib --tests -D warnings` | exit 0 |
| `cargo check -p sniper-suite --bins` / `-p module-sniper --bins` | exit 0 |
| `cargo check -p solana-kit --features shredstream --lib` | exit 0 |
| `cargo run -p solana-kit --example landing_benchmark` | ran OFFLINE (parallel ≈6.2ms vs sequential ≈21.3ms avg) |
| rustfmt (batch-8 files) | clean |
| stats regen + sync | 16 keys; 29 markers; `stats_current` **PASS 93** |
| migration graph | **87 contiguous** |
| protocol drift | **STATIC_OK** |

New test breakdown: tip_policy 9, send_transaction 3, parallel 5, factory 7,
nonce 4, ata_prewarm 5, shredstream 4 = 37.

No new config keys (the `[landing]` block already existed and is validated), no
new migrations, no new HTTP routes ⇒ no OpenAPI regen and no GAP-row change.

## Sandbox restart note

The sandbox restarted at the start of this batch: `~/.cargo`, `~/.rustup`, the
swapfile and `target/` were wiped. Recovery performed: 6 GiB swap recreated,
Rust toolchain reinstalled (**cargo/rustc 1.100.0**, repo requires ≥1.82),
dependencies rebuilt from scratch. All gates above were executed AFTER recovery
on the new toolchain; the workspace is clippy-clean on 1.100.0.

## NOT_RUN (honest)

- **Live landing / funded roundtrips** — NOT_RUN (owner-only). The benchmark is
  offline; no socket opened, nothing signed, no funds moved.
- **Provider live HTTP** — no live vendor endpoint called; the six newer routes
  refuse by default and their proprietary layouts are unverified.
- **ShredStream live gRPC** — not implemented (no verified proto); the gate
  refuses the unverified wire.
- **Executor wiring of `LandingService`** — the service/factory/policy are built
  and unit-tested; swapping them into the executor's broadcast path (replacing
  the built-in modes when `landing.enabled`) is a follow-up integration, not
  done here. With `landing.enabled = false` the executor is unchanged.
- **PostgreSQL / live feed / multi-replica** — NOT_RUN as before.

## Git hygiene

61 pre-existing mode-only diffs intact (zero content change), nothing committed.
Batch-8 tracked edits: `Cargo.toml` (+7 feature), `landing/mod.rs` (+7),
`lib.rs` (+3); 8 new untracked files.

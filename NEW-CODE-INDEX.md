# Newly written code only

Count: **87 new source/script/doc files** (additions and rewritten files in `repo_inspect`; `__pycache__` excluded) — the original 84, plus the 3 frontend test files added in the 2026-12-29 100%-verification pass:
- `apps/control-plane/src/__tests__/new-api-clients.test.ts`
- `apps/control-plane/src/__tests__/platform-revenue-panel.test.tsx`
- `apps/control-plane/src/__tests__/platform-page.test.tsx`

Step-1 key rotation: `ops/key_rotation_attestation.rs` (18/18), `evidence/security/key-rotation.json`, `docs/KEY-ROTATION-RUNBOOK.md`.
Step-2 audit readiness: `ops/audit_readiness_gate.rs` (23/23), `docs/AUDIT-READINESS-RFP.md`, hardened B3 gate (`scripts/verify-price-evidence.py`).
Step-3 legal transfer: `ops/legal_transfer_gate.rs` (15/15), `scripts/verify-legal-transfer.py`, `legal/OWNER-FILL-CHECKLIST.md`, `evidence/legal/ip-transfer-execution.json`, delegated C1 gate.
Step-4 live-evidence integrity: B1 hardened in `scripts/verify-price-evidence.py` (per-record `attestation_ref` / `self_attesting`+`endpoint_ref` rules, funded-proof ids excluded from the self-attesting escape, `INCONSISTENT` bucket), `ops/live_validation_gate.rs` (19/19), integrity rules appended to `docs/LIVE-VALIDATION.md` + `docs/KNOWN-LIMITATIONS.md`, `main.rs` startup assert (wiring: `ops/mod.rs`, `ops/deployment_preflight.rs`, `main.rs`).

Step-5 launcher readiness: `scripts/live-validation-launcher.sh` (22/22 shell tests `/home/user/live-validation-launcher-tests.txt`), `ops/live_launcher_gate.rs` (19/19 `/home/user/live-launcher-gate-tests.txt`), `docs/LIVE-VALIDATION-LAUNCHER.md`, double-confirmation `LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised`, secret-safe output. Also fixed: all `include_str!` paths in `crates/server/src/main.rs` (41 paths) — previously unresolvable from `crates/server/src/`; repo-wide literal `include_str!` resolves 189/189 after the fix.

`crates/core/src/db/repo.rs` was rewritten in-place for the tenant-guarded identity_collision_guard upsert (this session additionally fixed an unbound `result` binding caught by a real `cargo check`: **one real compile error**).

Wiring of the six gates lives in modified files (`ops/mod.rs`, `ops/deployment_preflight.rs`, `src/main.rs`) and is not re-listed here; each gate is re-measured at every startup and pinned by a `main.rs` fail-closed assert.

## New / rewritten files

- `crates/core/src/accounting/reconcile_scope_guard.rs`
- `crates/core/src/accounting/unattributed_event_guard.rs`
- `crates/core/src/billing/payout_evidence.rs`
- `crates/core/src/db/deployment_org_guard.rs`
- `crates/core/src/db/feed_retry_guard.rs`
- `crates/core/src/db/identity_collision_guard.rs`
- `crates/core/src/db/intent_replay.rs`
- `crates/core/src/db/ledger_replay.rs`
- `crates/core/src/db/risk_window_guard.rs`
- `crates/core/src/db/runtime_freshness_pg.rs`
- `crates/core/src/dedup_guard.rs`
- `crates/core/src/event_shutdown_order_guard.rs`
- `crates/core/src/execution/broadcast_error_guard.rs`
- `crates/core/src/execution/runtime_freshness.rs`
- `crates/core/src/execution/runtime_freshness_provider.rs`
- `crates/core/src/global_risk/decision_identity_guard.rs`
- `crates/core/src/ha/ha_fence_contract_guard.rs`
- `crates/core/src/recovery/cross_tenant_ownership_guard.rs`
- `crates/core/src/recovery/recon_enqueue_guard.rs`
- `crates/core/src/recovery/reservation_fence_guard.rs`
- `crates/core/src/recovery/sweep_guard.rs`
- `crates/core/src/storage_durability.rs`
- `crates/core/src/tenant/rls_path_guard.rs`
- `crates/core/src/trading_repository/executions/execution_page_guard.rs`
- `crates/core/src/trading_repository/fill_persistence_guard.rs`
- `crates/core/src/trading_repository/orders/idempotency_replay.rs`
- `crates/core/src/trading_repository/orders/terminal_guard.rs`
- `crates/core/src/trading_repository/platform_fee_guard.rs`
- `crates/core/src/trading_repository/positions/close_guard.rs`
- `crates/core/src/trading_repository/reporting/bounded_read.rs`
- `crates/core/src/trading_repository/reporting/snapshot_boundary.rs`
- `crates/core/src/trading_repository/reporting/snapshot_wiring_guard.rs`
- `crates/module-copy/src/tenant_dedup_key_guard.rs`
- `crates/module-copy/tests/common/stack.rs`
- `crates/module-polymarket/src/builder_fee_revenue_gate.rs`
- `crates/module-telegram/src/panel/gate_honesty_guard.rs`
- `crates/server/src/ops/audit_readiness_gate.rs`
- `crates/server/src/ops/control_claim_reaper.rs`
- `crates/server/src/ops/control_claim_sweep.rs`
- `crates/server/src/ops/control_claim_sweep_runner.rs`
- `crates/server/src/ops/execution_durability_guard.rs`
- `crates/server/src/ops/honesty_boundary_guard.rs`
- `crates/server/src/ops/integration_harness_guard.rs`
- `crates/server/src/ops/key_hygiene_guard.rs`
- `crates/server/src/ops/key_rotation_attestation.rs`
- `crates/server/src/ops/kill_switch_precedence.rs`
- `crates/server/src/ops/legal_transfer_gate.rs`
- `crates/server/src/ops/reservation_sweep_cursor.rs`
- `crates/server/src/ops/telegram_panel_position.rs`
- `crates/server/src/runtime_registry/fence_clock_guard.rs`
- `crates/server/src/saas/balance_scope_guard.rs`
- `crates/server/src/saas/builder_fee_review_guard.rs`
- `crates/server/src/saas/builder_fee_review_report.rs`
- `crates/server/src/saas/handler_auth_guard.rs`
- `crates/server/src/saas/portfolio_valuation_guard.rs`
- `crates/server/src/saas/report_window_guard.rs`
- `crates/server/src/saas/rls_rollout_guard.rs`
- `crates/server/src/saas/strict_fee_projection_guard.rs`
- `crates/server/src/saas/strict_fee_projection_report.rs`
- `crates/server/src/telegram_sell_scope_guard.rs`
- `crates/server/src/trading_data_plane/evidence_semantics.rs`
- `crates/server/src/trading_data_plane/handler_auth_guard.rs`
- `crates/server/src/trading_data_plane/lease_authority_guard.rs`
- `docs/AUDIT-READINESS-RFP.md`
- `docs/KEY-ROTATION-RUNBOOK.md`
- `evidence/legal/ip-transfer-execution.json`
- `evidence/security/key-rotation.json`
- `legal/OWNER-FILL-CHECKLIST.md`
- `scripts/run-measured-verification.sh`
- `scripts/verify-legal-transfer.py`
- `scripts/verify-price-evidence.py`
- `crates/server/src/ops/live_validation_gate.rs`
- `scripts/live-validation-launcher.sh`
- `crates/server/src/ops/live_launcher_gate.rs`
- `docs/LIVE-VALIDATION-LAUNCHER.md`
- `crates/core/src/db/repo.rs`
- `apps/control-plane/src/lib/api/platform-revenue-api.ts`
- `apps/control-plane/src/lib/api/crypto-billing-api.ts`
- `apps/control-plane/src/lib/api/copy-data-api.ts`
- `apps/control-plane/src/components/platform/PlatformRevenuePanel.tsx`
- `apps/control-plane/src/components/billing/CryptoInvoicesPanel.tsx`
- `apps/control-plane/src/components/trading/CopyDiscoveryPanel.tsx`
- `apps/control-plane/src/components/trading/TrackedWalletsPanel.tsx`
- `apps/control-plane/src/app/platform/page.tsx`
- `apps/control-plane/src/__tests__/new-api-clients.test.ts`
- `apps/control-plane/src/__tests__/platform-revenue-panel.test.tsx`
- `apps/control-plane/src/__tests__/platform-page.test.tsx`

Verification (SELF_MEASURED, latest 2026-12-30; the 2026-12-29 transport/zip figures below are superseded by the cont.³ line at the end): `verify-delivery.sh` **14 PASS / 0 FAIL** (2467 files / 51,043,315 bytes, `.git` excluded, build artifacts removed after local verification; top-level `docs/*.md` counted per `scripts/verify-delivery.sh`); 73 standalone measured-test logs / **1034 PASS / 0 FAIL**. `cargo check -p bot-core --offline`: all ~500 dependency crates typechecked; one real error found & fixed (`crates/core/src/db/repo.rs` unbound `result`); full-crate compilation is **NOT claimed** (2 GB RAM, no swap). Additional 2026-12-29 local gate audit: `verify-script-modes.sh` FAIL→OK (24 pre-existing `*.sh` → 100755); `stats_current.sh` FAIL→PASS (93 markers resynced; `rust_files` 1020, `test_attrs_plain` 3775, `test_attrs_tokio` 1750, `docs_canonical` 184, `evidence_not_run` 20); `scan-secrets.sh`, `forbid-fake-data.sh`, `evidence_truth.sh`, `verify-marketing-claims.sh` all PASS; all 15 workflow-referenced script paths exist. Buyer package gate: `scripts/build-release-package.sh` rewritten to the documented nested layout (source/ byte-exact 2383-file mirror + docs/ + manifests/ + sbom/ + licenses/ + evidence/external/ + package-root LICENSE/VERSION/CHANGELOG + checksums/{SHA256SUMS,all-files.sha256,SOURCE-TREE.sha256,Cargo.lock.sha256}); `verify-buyer-package.sh` PASS (35× OK), `compare-canonical-to-buyer-source.sh` PARITY OK (identical=2391 after the routes-vs-ui wiring landed), `buyer_parity.sh` PASS, `buyer_source_parity.sh` PASS (with drift negative control), `verify-release-integrity.sh` PASS, buyer-side `sha256sum -c checksums/SHA256SUMS` = 0 failures (2592 lines); `docs/BUYER-HANDOVER.md` updated flat→nested. Buyer package RE-verified 2026-12-29 after the frontend wiring landed (allow-list 2391; the 8 new frontend files ship in `source/`). `check-openapi-coverage.sh` FAIL→PASS (two fragments added to `openapi_control_plane_surface.rs` for this session's routes; artifact regenerated, `regen-openapi-artifact.py --check` PASS); `manifest_current.sh` PASS (manifest regenerated: `rust_files` 1020, `docs_files` 185, `test_count` 3775); `verify-migration-graph.sh` PASS; `pin-base-image-digests.sh --check` FAIL→PASS (postgres/redis/debian/node pins refreshed from Docker Hub registry resolution + 8 referencing files updated; images NOT pulled — no docker daemon here); `final-release-check.sh` step-6 counter fixed to the canonical `docs/*.md` method. `check-routes-vs-ui.sh` FAIL→PASS by OWNER-APPROVED full UI wiring (not exemption, not blind React — built against `node_modules` with the gates green): new typed clients `lib/api/{platform-revenue-api,crypto-billing-api,copy-data-api}.ts` + additive `requestText()` in `lib/api.ts`; new `/platform` page (platform-scope, evidence-class-labelled, tenant sessions see the server's `operator_only` 403 verbatim); `CryptoInvoicesPanel` on `/billing` (frozen-quote checkout/list/detail/cancel; the owner-only live `observe` endpoint deliberately NOT wired — new documented UI_EXEMPT entry); `CopyDiscoveryPanel` + `TrackedWalletsPanel` on `/trading/copy`. Verified locally 2026-12-29: `npm ci --ignore-scripts`, `typecheck`, `lint`, vitest **393/393** (85 files), node:test **14/14**, `check-frontend-contract.sh` PASS, `next build` PASS (`/platform` emitted), `check-routes-vs-ui.sh` PASS (203 scoped paths / 196 frontend literals; UI_EXEMPT now six entries each with reason). `docs/STATS.md` regenerated via `scripts/generate-stats.sh` (control_plane_pages 74→75, control_plane_ts_lines 34134→36056 (35703 + 3 test files from the 100%-verification pass); all other markers resynced to the previously verified values) and `tests/release/stats_current.sh` PASS. `check-rls-coverage.sh` RESOLVED 2026-12-29: executed end-to-end locally without Docker/root — official Debian `postgresql-17` server binaries (17.12, matching the preinstalled client) extracted to /tmp from deb.debian.org (no system changes); all 91 migrations applied with ON_ERROR_STOP; RLS foundation (0060-0062) re-applied; coverage assertions **PASS** (101 distinct tenant-keyed tables in public, all ENABLE+FORCE RLS, all 101 tenant_org_isolation policies, rls_exempt_tables EMPTY). The script's docker path pins PG16, its local path does not pin — 17.12 ran; docker remains unavailable. `docs/FINAL-FILE-INVENTORY.md` regenerated 2026-12-29 (2467 files / 50,293,733 bytes; dated; vs HEAD c1ef202): the generator's hardcoded baseline `4a59411` was not a valid object in this clone, so the tool itself was repaired (diff vs HEAD + list untracked-not-ignored files like the buyer allow-list); `--check` passes deterministically. `verify-delivery.sh` after all 2026-12-29 changes: **14 PASS / 0 FAIL — 2464 files / 50,992,980 bytes** (superseded below). Buyer package re-verified after the doc changes: build CLEAN, `verify-buyer-package.sh` PASS, parity 2391/2391, both parity regression tests PASS, `verify-release-integrity.sh` PASS (source-tree digest f8c72ce4…, superseded below). ALSO 2026-12-29 (cont.): `docker compose config` parse-only smoke RESOLVED — static docker CLI 29.10.2 + compose plugin v2.40.3 (no daemon; nothing built/pulled/started): base / base+host-network / base+backup / base+backup+pitr / base+tls / test / demo = ALL 7 render OK with the documented commands + dummy required env; the overlays error standalone by design; workflow lint via `actionlint` 1.7.10 + `shellcheck` 0.11.0 — one finding fixed (`ci.yml` SC2034 loop var `i`→`_`), three informational SC2012 remain, workflow files themselves STILL NOT executed. `tests/release/container_assets_live.sh` EXECUTED end-to-end 2026-12-29 (cont.): PASS — hadolint 2.14.0 clean on both Dockerfiles; 6 compose chains render; base refuses to render without env (fail-closed); ALL 9 image references resolve against the live `registry-1.docker.io` (7 digest-pinned, linux/amd64) — no image built, no container run. Five repo docs (`docs/CI-LOCAL-EQUIVALENCE.md`, `docs/CAPABILITY-MATRIX.md`, `docs/FEATURE-TRACEABILITY.md`, `docs/BUYER-DUE-DILIGENCE.md`, `docs/BUYER-RISK-REGISTER.md`) updated to record the parse-only execution; buyer chain re-verified AGAIN after those edits (digest e92a49d7…). ALSO 2026-12-29 (cont.²): 100%-verification pass of the new-code set — exhaustive audit found no unfinished implementation (Rust `unwrap()` confined to `#[cfg(test)]`; panics fail-closed; zero frontend TODOs/console.logs/mock literals; the 4 test-less report/adapter `.rs` files are exercised via include_str!-based guard suites, e.g. strict-fee-projection-report **12/12 PASS**, builder-fee-review-guard **12/12 PASS**). **Real gap found & fixed: the 8 new frontend files had zero tests** — 3 test files added (25 client tests, 6 panel tests, 1 page test); `npm ci` initially corrupted the FUSE-backed node_modules (JuiceFS "Transport endpoint is not connected") and was redone on a reliable filesystem; `tsc --noEmit` PASS, eslint PASS, vitest **393/393 (85 files)**, node:test **14/14**, check-frontend-contract PASS. **`next build` NOT reproduced this session — the 2 GB sandbox OOM-killed Turbopack twice and webpack once (exit 137); the prior 2026-12-29 Turbopack PASS for the same tree (minus the 3 test files) stands. Playwright e2e NOT re-run this session (no production build possible here); 69/69 stands.** New-code set now **87 files**; measured-test logs re-audited **1034 passed / 0 failed** (73 logs). ALSO 2026-12-29 (cont.): `scripts/regen-snapshot-manifest.sh` repaired to the union allow-list (tracked ∪ untracked-not-ignored); `SNAPSHOT-MANIFEST.sha256` regenerated (2463 rows; was 2188 tracked-only, missing 276 files — the delivered-ZIP fallback allow-list would otherwise have produced a silently smaller package). Buyer chain re-verified AGAIN: build CLEAN, `verify-buyer-package.sh` PASS, parity 2391/2391, both regression tests PASS, `verify-release-integrity.sh` PASS (source-tree digest 8e61ca1f…); transport zip `sniper-suite-0.1.0-src.zip` re-written (14,482,971 bytes, sha256 fda48ecd…, buyer-side sha256sum -c 2595/2595 OK). `verify-delivery.sh` after ALL 2026-12-29 changes: **14 PASS / 0 FAIL — 2464 files / 51,043,315 bytes** (236 git-status paths; gitignored `buyer-release/` build output held out of the delivery tree). Playwright e2e RESOLVED 2026-12-29: executed locally — `npx playwright install chromium` + `npx playwright test` (headless shell 153.0.8010.12, zero missing system libs, specs fully mock `/api/**`) — **69/69 passed (5.1m)**; every frontend CI pipeline step has now run locally. CI workflows themselves are present but **NOT executed** — unverified until a push/PR runs them. B1 (evidence/live, re-measured 2026-12-29): `funded proof PASSED with attestation=0, static PASSED=1 (protocol_drift_check), NOT_RUN=12, INCONSISTENT=0, total files=13` (unchanged). Whole-tree census via `tests/release/evidence_truth.sh` / `stats_current.sh`: 21 evidence JSON files, NOT_RUN=20, PASSED=1 (the +2 are this session's honest `key-rotation.json` and `ip-transfer-execution.json` stubs). Tampered-fixture negative tests confirm fabricated PASSED records are flagged (funded id without attestation, self-attested funded id, future timestamp, id/filename mismatch, unparsable JSON).

Honesty boundary: NOT an external audit, NOT a valuation, NOT a funded live-trading proof. `docs/audits/` intentionally empty; legal attestation stub NOT_RUN; every live funded id NOT_RUN; keypair rotation operator-pending. Nothing in this archive may be cited as proof of any of those.

ALSO 2026-12-30 (cont.³): `docs/FINAL-FILE-INVENTORY.md` regenerated (only the `Generated ... on` date line changed 2026-12-29 → 2026-12-30; content identical — 2467 files / 50,293,733 bytes; `--check` OK); `SNAPSHOT-MANIFEST.sha256` regenerated (2466 rows). Buyer chain re-executed 2026-12-30 after that edit: `build-release-package.sh` CLEAN (2394-file allow-list mirror), `verify-buyer-package.sh` PASS (35× OK; source-tree digest `26bfbfc4dd01dce625a51f3e25cb9bfa578c333a462424006991df34c30f4b0d`; SHA256SUMS 2595 lines), `compare-canonical-to-buyer-source.sh` PARITY OK (identical=2394 missing=0 stale=0 differs=0), both parity regression tests PASS, `verify-release-integrity.sh` PASS, transport zip `sniper-suite-0.1.0-src.zip` rewritten: **14,482,982 bytes, sha256 `6db116e32069d1fb0b577ccfc0b220e4de07e33edf83748bb24601ebe9f20065`** — the `fda48ecd…` / `8e61ca1f…` figures quoted in the 2026-12-29 entries above are superseded by this line; buyer-side `sha256sum -c` = **2595/2595 OK**. `verify-delivery.sh` with `buyer-release/` removed (it is regenerated by the builder and inflates the count): **14 PASS / 0 FAIL — 2467 files / 51,043,315 bytes**; 236 git-status paths. The new-code set is unchanged at **87 files** (the inventory regeneration touched only its generated date line); no new source/test files were added in cont.³. Delivery zips rebuilt 2026-12-30 embedding this index.

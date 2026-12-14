#![forbid(unsafe_code)]
#![recursion_limit = "1024"]
#![allow(dead_code)]
#![allow(clippy::result_large_err)]
//! sniper-suite library crate (Batch 7, §G/§H Batch 8).
//!
//! The binary crate (`main.rs`) owns the runtime; this lib mirrors the
//! SAME module tree so `cargo test --test ...` harnesses can exercise the
//! real production code (ops/solana/staking/billing/custody contracts,
//! the SaaS control plane, the trading data plane) through
//! `sniper_suite::*` instead of test-only copies. Every module here is
//! the same file on disk the binary compiles — there is exactly one
//! implementation of each concern.

pub mod accounting;
pub mod api;
pub mod backup;
pub mod dashboard;
pub mod discovery_refresh;
pub mod email;
pub mod ha;
pub mod ledger_round_trip_source;
pub mod market_data_pump;
pub mod module_runtime;
pub mod obs;
pub mod openapi_control_plane_surface;
pub mod openapi_team_security;
pub mod openapi_trading_data_plane;
pub mod ops;
pub mod persist;
pub mod provisioning;
pub mod recon;
pub mod reservation_chain;
pub mod runtime_registry;
pub mod saas;
pub mod telegram_panel_source;
pub mod telegram_settings_store;
pub mod telegram_trade_port;
pub mod telegram_trade_store_pg;
pub mod tenant;
pub mod tenant_background;
pub mod tenant_config;
pub mod tenant_observability;
pub mod tenant_streams;
pub mod trading_data_plane;
// TASK 7B — response-header hardening and the authenticated, tenant-scoped
// event stream. The two files live under src/security/; this inline parent
// module keeps the mandated file tree (no extra security/mod.rs).
// BATCH — production-safe CORS and reusable tenant-context extraction.
pub mod security {
    pub mod cors_policy;
    pub mod headers;
    pub mod legacy_websocket_guard;
    pub mod security_headers;
    pub mod tenant_context;
    pub mod websocket;
}
pub mod solana {
    pub mod connection_contract;
    pub mod geyser_contract;
    pub mod geyser_ingest;
}
pub mod staking {
    pub mod deployment_contract;
    pub mod validator_contract;
}
#[cfg(test)]
pub(crate) mod test_env {
    /// ONE lock for every test in this binary that reads or writes a
    /// process-global environment variable (billing opt-ins, custody
    /// credentials, live flags, provider keys, Geyser/public-base-URL config).
    ///
    /// `std::env` is process-wide, so two such tests running concurrently can
    /// observe each other's writes. Batch 12 saw this as a
    /// `paddle_handles_missing_url` flake; batch 13 guarded the billing family;
    /// batch 15 unified the custody family onto the SAME lock, because the
    /// `network_policy` canary clears `LIVE_CUSTODY`/`DEPLOYMENT_SMOKE_LIVE`/
    /// `STAKING_E2E` too — two separate locks could not prevent that race.
    ///
    /// Held for the WHOLE test body, not just around the mutation (the older
    /// `custody::test_support::ENV_LOCK` only covered the mutation, which let a
    /// reader observe a neighbour's value mid-test). A tokio mutex lets an async
    /// guard cross `.await` without tripping `clippy::await_holding_lock`; sync
    /// tests use `blocking_lock()`.
    ///
    /// Declared in both crate roots (lib and bin) because these modules compile
    /// into each. Each test binary is its own process, so each gets its own
    /// lock — exactly the scope of the environment it guards. Integration tests
    /// under `tests/` are separate binaries and declare a file-local lock.
    pub static PROCESS_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
}

pub mod billing {
    pub mod live_provider_contract;
    pub mod live_provider_fixture;
    pub mod paddle_adapter;
    pub mod provider_registry;
    pub mod stripe_adapter;
}
pub mod custody;
pub mod ws;

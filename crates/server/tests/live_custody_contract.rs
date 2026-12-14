//! Live Vault/KMS/HSM contract test (Batch 7).
//!
//! Runs on every ordinary `cargo test` run (gap #31 removed the blanket
//! `#[ignore]`): what is asserted here is the refusal contract — no local
//! fallback, no private-key extraction, EXTERNAL_REQUIRED without credentials.
//! The legs that need a reachable Vault stay operator-gated by configuration.
//! No private key extraction, ever.

use sniper_suite::custody::live_provider_contract::{LiveCustodyConfig, LiveCustodyContract};
use sniper_suite::ops::provider_contract::ProviderStatus;

#[test]
fn live_custody_requires_explicit_opt_in() {
    // LIVE_EXTERNAL — NOT `#[ignore]`d: the refusal contract runs on every
    // ordinary `cargo test`. The live leg needs LIVE_CUSTODY=1 + credentials.
    if std::env::var("LIVE_CUSTODY").unwrap_or_default() != "1" {
        let cfg = LiveCustodyConfig::stub("vault", true, true, false);
        let r = LiveCustodyContract::check(cfg);
        assert_eq!(r.status, ProviderStatus::NotRun);
        return;
    }
    let cfg = LiveCustodyConfig::from_env("vault");
    let r = LiveCustodyContract::check(cfg);
    // Without real credentials, must be EXTERNAL_REQUIRED, never fake PASS via local fallback
    assert!(
        r.status == ProviderStatus::NotRun
            || r.status == ProviderStatus::ExternalRequired
            || r.status == ProviderStatus::Fail
    );
    assert_ne!(r.status, ProviderStatus::Pass);
}

#[test]
fn live_custody_no_local_fallback() {
    // LIVE_EXTERNAL — even if LIVE_CUSTODY=1 but creds missing, must not fallback to local
    let cfg = LiveCustodyConfig::stub("vault", false, true, true);
    let r = LiveCustodyContract::check(cfg);
    assert_eq!(r.status, ProviderStatus::ExternalRequired);
    assert!(r.detail.contains("no local fallback") || r.detail.contains("EXTERNAL_REQUIRED"));
}

#[test]
fn live_custody_never_extracts_private_key() {
    // LIVE_EXTERNAL
    let cfg = LiveCustodyConfig::stub("vault", true, true, true);
    let r = LiveCustodyContract::check(cfg);
    assert_eq!(r.status, ProviderStatus::NotRun);
    let safe = r.to_safe_json();
    assert!(safe["public_key_derived"].is_null());
    assert!(safe["address_derived"].is_null());
    let json = safe.to_string();
    // Match the production module's material-leak checks: explanatory text
    // such as "no private key extraction" is not exported key material.
    assert!(!json.contains("BEGIN PRIVATE KEY"));
    assert!(!json.to_lowercase().contains("-----begin"));
    assert!(!json.to_lowercase().contains("private_key"));
}

#[test]
fn live_custody_hermetic_no_fallback() {
    // HERMETIC — ordinary test must show no local fallback
    let cfg = LiveCustodyConfig::stub("vault", false, true, true);
    let r = LiveCustodyContract::check(cfg);
    assert_eq!(r.status, ProviderStatus::ExternalRequired);
}

#[test]
fn live_custody_fail_when_sign_unavailable() {
    // HERMETIC
    let cfg = LiveCustodyConfig::stub("hsm", true, false, true);
    let r = LiveCustodyContract::check(cfg);
    assert_eq!(r.status, ProviderStatus::Fail);
}

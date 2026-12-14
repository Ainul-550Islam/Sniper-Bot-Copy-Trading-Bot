//! ShredStream-style early transaction intake (Part A batch 8) — feature-gated.
//!
//! Compiled machinery lives behind the `shredstream` cargo feature. The
//! governing rule: an ENABLED config without the feature is REFUSED, never
//! silently ignored (a config that says "intake on" must not quietly do
//! nothing).
//!
//! Honesty about the wire: this build ships the config GATE, not a verified
//! shred-proxy gRPC client. The Jito ShredStream proxy proto/layout has not
//! been verified against current docs or a recorded fixture here, so even
//! with the feature compiled in, [`ShredstreamIntake::spawn`] refuses with
//! `layout_unverified` rather than fabricate a gRPC handshake. Wiring the real
//! intake requires reading the CURRENT shred-proxy proto and recording a
//! fixture first (the same `layout_verified` discipline as every other
//! external endpoint in this repo).

use bot_core::config::ShredstreamConfig;

/// Whether the `shredstream` cargo feature is compiled in.
pub fn feature_enabled() -> bool {
    cfg!(feature = "shredstream")
}

/// Why ShredStream intake was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShredstreamRefusal {
    /// Intake is enabled but the cargo feature is absent.
    FeatureAbsent,
    /// Intake is enabled but no proxy endpoint is configured.
    EmptyEndpoint,
    /// The shred-proxy wire layout has not been verified (no fabricated gRPC).
    LayoutUnverified,
}

impl ShredstreamRefusal {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            ShredstreamRefusal::FeatureAbsent => "feature_absent",
            ShredstreamRefusal::EmptyEndpoint => "empty_endpoint",
            ShredstreamRefusal::LayoutUnverified => "layout_unverified",
        }
    }
}

/// Check the config gate. A DISABLED config is always `Ok` (intake off is the
/// default and needs neither the feature nor an endpoint). An ENABLED config
/// requires the feature and a non-empty endpoint.
pub fn check_config(cfg: &ShredstreamConfig) -> Result<(), ShredstreamRefusal> {
    if !cfg.enabled {
        return Ok(());
    }
    if !feature_enabled() {
        return Err(ShredstreamRefusal::FeatureAbsent);
    }
    if cfg.endpoint.trim().is_empty() {
        return Err(ShredstreamRefusal::EmptyEndpoint);
    }
    Ok(())
}

/// The intake handle. This build refuses to connect until a verified
/// shred-proxy layout is shipped; it never fabricates a gRPC handshake.
#[derive(Debug)]
pub struct ShredstreamIntake;

impl ShredstreamIntake {
    /// Attempt to start intake. Passes the config gate, then refuses the
    /// unverified wire. The refusal is explicit so an operator knows exactly
    /// what is missing (a verified proto/fixture), not a silent no-op.
    pub fn spawn(cfg: &ShredstreamConfig) -> Result<Self, ShredstreamRefusal> {
        check_config(cfg)?;
        // No verified shred-proxy proto/fixture ships in this build.
        Err(ShredstreamRefusal::LayoutUnverified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(enabled: bool, endpoint: &str) -> ShredstreamConfig {
        ShredstreamConfig {
            enabled,
            endpoint: endpoint.into(),
            regions: vec![],
            auth_token_env: "SHREDSTREAM_AUTH_TOKEN".into(),
        }
    }

    #[test]
    fn a_disabled_config_needs_neither_feature_nor_endpoint() {
        assert!(check_config(&cfg(false, "")).is_ok());
        assert!(check_config(&cfg(false, "http://proxy.invalid:1234")).is_ok());
    }

    #[test]
    fn an_enabled_config_without_the_feature_is_refused() {
        // The default test build does NOT enable the feature.
        if !feature_enabled() {
            assert_eq!(
                check_config(&cfg(true, "http://proxy.invalid:1234")).unwrap_err(),
                ShredstreamRefusal::FeatureAbsent
            );
        }
    }

    #[test]
    fn an_enabled_config_with_the_feature_needs_an_endpoint() {
        if feature_enabled() {
            assert_eq!(
                check_config(&cfg(true, "  ")).unwrap_err(),
                ShredstreamRefusal::EmptyEndpoint
            );
            assert!(check_config(&cfg(true, "http://proxy.invalid:1234")).is_ok());
        }
    }

    #[test]
    fn the_wire_is_never_fabricated() {
        // Even a fully-passing config refuses at the unverified wire.
        let result = ShredstreamIntake::spawn(&cfg(true, "http://proxy.invalid:1234"));
        match result {
            Err(ShredstreamRefusal::LayoutUnverified) => {}
            // Without the feature the gate refuses earlier — also honest.
            Err(ShredstreamRefusal::FeatureAbsent) => assert!(!feature_enabled()),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

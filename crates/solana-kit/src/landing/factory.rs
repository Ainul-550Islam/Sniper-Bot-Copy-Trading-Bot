//! Landing factory (Part A batch 8) — turn `[landing]` config into breaker-
//! wrapped routes, with an explicit refusal for every enabled route that is
//! not safe to send.
//!
//! Build discipline (the `layout_verified` pattern, defense in depth behind
//! config validation):
//! * a route must be enabled, have a non-empty URL, and declare
//!   `layout_verified = true`; otherwise it is REFUSED with a reason;
//! * `jito` → the proven bundle adapter; `helius` → the proven
//!   `sendTransaction` adapter; the six newer labels (`nozomi`, `zeroslot`,
//!   `nextblock`, `bloxroute`, `astralane`, `blockrazor`) → the standard
//!   Solana `sendTransaction` route ([`super::send_transaction`]), which
//!   speaks ONLY the stable public protocol and NO vendor extra;
//! * no endpoint, minimum tip, or proprietary layout is ever guessed. A
//!   vendor needing a proprietary wire format must get its own verified
//!   adapter before it can be enabled.
//!
//! [`LandingService`] dispatches sequential failover or parallel multi-send
//! per `landing.parallel_send`. With `landing.enabled = false` the factory
//! returns `None` and the executor's built-in broadcast is unchanged.

use std::sync::Arc;
use std::time::Duration;

use bot_core::config::{LandingConfig, LandingProviderConfig};
use bot_core::error::{BotError, BotResult};

use super::helius_sender::HeliusSender;
use super::jito::JitoLanding;
use super::parallel::send_parallel;
use super::send_transaction::SendTransactionRoute;
use super::{CircuitBreaker, LandingProvider, LandingRouter, SendReceipt};

/// The closed adapter vocabulary (matches config validation).
pub const LANDING_ADAPTERS: [&str; 8] = [
    "jito",
    "helius",
    "nozomi",
    "zeroslot",
    "nextblock",
    "bloxroute",
    "astralane",
    "blockrazor",
];

/// Why one enabled route was refused at build time. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingRefusal {
    /// No endpoint configured — no URL is guessed.
    EmptyUrl,
    /// The wire layout was not verified (`layout_verified = false`).
    LayoutUnverified,
    /// The name is outside the implemented adapter vocabulary.
    UnknownName,
    /// The HTTP client could not be built.
    ClientBuild,
}

impl LandingRefusal {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            LandingRefusal::EmptyUrl => "empty_url",
            LandingRefusal::LayoutUnverified => "layout_unverified",
            LandingRefusal::UnknownName => "unknown_name",
            LandingRefusal::ClientBuild => "client_build",
        }
    }
}

/// One refused route, with its configured name for the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedRoute {
    /// Configured route label.
    pub name: String,
    /// Why it was refused.
    pub reason: LandingRefusal,
}

/// The factory outcome: accepted breaker-wrapped routes plus refusals.
#[derive(Default)]
pub struct LandingBuild {
    /// Usable routes in preference order.
    pub routes: Vec<Arc<dyn LandingProvider>>,
    /// Enabled routes that were refused, with reasons.
    pub refused: Vec<RefusedRoute>,
}

/// Map a config name to its stable static label.
fn static_label(name: &str) -> Option<&'static str> {
    LANDING_ADAPTERS.iter().copied().find(|a| *a == name)
}

fn build_one(
    p: &LandingProviderConfig,
    breaker_threshold: u32,
    breaker_open: Duration,
) -> Result<Arc<dyn LandingProvider>, LandingRefusal> {
    let label = static_label(p.name.trim()).ok_or(LandingRefusal::UnknownName)?;
    if p.url.trim().is_empty() {
        return Err(LandingRefusal::EmptyUrl);
    }
    if !p.layout_verified {
        return Err(LandingRefusal::LayoutUnverified);
    }
    let timeout = Duration::from_millis(p.timeout_ms.max(1));
    // Wrap each CONCRETE route in its breaker, then erase to a trait object
    // (CircuitBreaker<P> implements LandingProvider for a concrete P).
    let route: Arc<dyn LandingProvider> = match label {
        "jito" => {
            let http = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|_| LandingRefusal::ClientBuild)?;
            Arc::new(CircuitBreaker::new(
                JitoLanding::with_client(p.url.clone(), http),
                breaker_threshold,
                breaker_open,
            ))
        }
        "helius" => {
            let http = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|_| LandingRefusal::ClientBuild)?;
            Arc::new(CircuitBreaker::new(
                HeliusSender::new(p.url.clone()).with_client(http),
                breaker_threshold,
                breaker_open,
            ))
        }
        // The six newer labels speak ONLY standard Solana sendTransaction.
        _ => Arc::new(CircuitBreaker::new(
            SendTransactionRoute::new(label, p.url.clone(), timeout)
                .map_err(|_| LandingRefusal::ClientBuild)?,
            breaker_threshold,
            breaker_open,
        )),
    };
    Ok(route)
}

/// Build every configured route. Disabled entries are skipped silently (the
/// default state); every ENABLED entry yields a route or an explicit refusal.
pub fn build_routes(cfg: &LandingConfig) -> LandingBuild {
    let mut build = LandingBuild::default();
    let breaker_open = Duration::from_millis(cfg.breaker_open_ms);
    for p in &cfg.providers {
        if !p.enabled {
            continue;
        }
        match build_one(p, cfg.breaker_failure_threshold, breaker_open) {
            Ok(route) => build.routes.push(route),
            Err(reason) => build.refused.push(RefusedRoute {
                name: p.name.trim().to_string(),
                reason,
            }),
        }
    }
    build
}

/// The configured landing surface: routes + the sequential/parallel dispatch
/// choice. One instance per executor; `send` is the only decision surface.
pub struct LandingService {
    routes: Vec<Arc<dyn LandingProvider>>,
    parallel: bool,
    first_ack_timeout: Duration,
}

impl LandingService {
    /// Build from config. `Ok(None)` when landing is disabled (the executor's
    /// built-in broadcast is unchanged). An enabled config with no usable
    /// route is a configuration error, never a silent fallback.
    pub fn from_config(cfg: &LandingConfig) -> BotResult<Option<Self>> {
        if !cfg.enabled {
            return Ok(None);
        }
        let build = build_routes(cfg);
        if !build.refused.is_empty() {
            let summary = build
                .refused
                .iter()
                .map(|r| format!("{}:{}", r.name, r.reason.as_str()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(BotError::config(format!(
                "landing: enabled routes refused at build ({summary}); verify the provider docs \
                 and set layout_verified, or disable the route"
            )));
        }
        if build.routes.is_empty() {
            return Err(BotError::config(
                "landing.enabled is on but no route is enabled/usable",
            ));
        }
        Ok(Some(LandingService {
            routes: build.routes,
            parallel: cfg.parallel_send,
            first_ack_timeout: Duration::from_millis(cfg.first_ack_timeout_ms.max(1)),
        }))
    }

    /// Wrap an explicit route set (tests / server injection).
    pub fn from_routes(
        routes: Vec<Arc<dyn LandingProvider>>,
        parallel: bool,
        first_ack_timeout: Duration,
    ) -> Self {
        LandingService {
            routes,
            parallel,
            first_ack_timeout,
        }
    }

    /// Number of usable routes.
    pub fn route_count(&self) -> usize {
        self.routes.len()
    }

    /// Whether this service multi-sends in parallel.
    pub fn is_parallel(&self) -> bool {
        self.parallel
    }

    /// Submit the signed bytes: parallel first-acceptance or sequential
    /// failover, per config. Acceptance ≠ landing.
    pub async fn send(&self, signed_tx_base64: &str, signature: &str) -> BotResult<SendReceipt> {
        if self.parallel {
            send_parallel(
                &self.routes,
                signed_tx_base64,
                signature,
                self.first_ack_timeout,
            )
            .await
        } else {
            LandingRouter::new(self.routes.clone())
                .send(signed_tx_base64, signature)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str) -> LandingProviderConfig {
        LandingProviderConfig {
            name: name.into(),
            url: "https://example.invalid/rpc".into(),
            enabled: true,
            layout_verified: true,
            min_tip_lamports: 0,
            timeout_ms: 1_500,
        }
    }

    fn cfg(providers: Vec<LandingProviderConfig>) -> LandingConfig {
        LandingConfig {
            enabled: true,
            providers,
            ..LandingConfig::default()
        }
    }

    #[test]
    fn disabled_landing_builds_nothing() {
        let mut c = cfg(vec![provider("jito")]);
        c.enabled = false;
        assert!(LandingService::from_config(&c).unwrap().is_none());
    }

    #[test]
    fn disabled_routes_are_skipped_silently() {
        let mut p = provider("nozomi");
        p.enabled = false;
        p.layout_verified = false; // would refuse if enabled
        let build = build_routes(&cfg(vec![p]));
        assert!(build.routes.is_empty());
        assert!(build.refused.is_empty());
    }

    #[test]
    fn every_build_refusal_is_explicit() {
        let mut p = provider("nozomi");
        p.url = "  ".into();
        assert_eq!(
            build_routes(&cfg(vec![p])).refused[0].reason,
            LandingRefusal::EmptyUrl
        );
        let mut p = provider("zeroslot");
        p.layout_verified = false;
        assert_eq!(
            build_routes(&cfg(vec![p])).refused[0].reason,
            LandingRefusal::LayoutUnverified
        );
        let p = provider("mystery");
        assert_eq!(
            build_routes(&cfg(vec![p])).refused[0].reason,
            LandingRefusal::UnknownName
        );
    }

    #[test]
    fn all_eight_adapters_build_when_verified() {
        for name in LANDING_ADAPTERS {
            let build = build_routes(&cfg(vec![provider(name)]));
            assert_eq!(build.routes.len(), 1, "{name} must build");
            assert!(build.refused.is_empty(), "{name} refused");
            assert_eq!(build.routes[0].name(), name);
        }
    }

    #[test]
    fn a_refused_enabled_route_is_a_startup_error() {
        let mut p = provider("astralane");
        p.layout_verified = false;
        assert!(LandingService::from_config(&cfg(vec![p])).is_err());
    }

    #[test]
    fn enabled_with_no_usable_route_is_an_error() {
        let mut p = provider("blockrazor");
        p.enabled = false;
        assert!(LandingService::from_config(&cfg(vec![p])).is_err());
    }

    #[test]
    fn the_service_honors_the_parallel_flag() {
        let mut c = cfg(vec![provider("jito"), provider("helius")]);
        c.parallel_send = true;
        let svc = LandingService::from_config(&c).unwrap().unwrap();
        assert!(svc.is_parallel());
        assert_eq!(svc.route_count(), 2);
        c.parallel_send = false;
        let svc = LandingService::from_config(&c).unwrap().unwrap();
        assert!(!svc.is_parallel());
    }
}

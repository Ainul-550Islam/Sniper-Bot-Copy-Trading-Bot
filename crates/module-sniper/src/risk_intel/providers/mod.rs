//! Verified third-party risk providers (`[sniper.risk_intel]`) — factory and
//! entry gate.
//!
//! Each parser lives in its own submodule and cites the official schema it
//! was verified against (read 2026-11-26):
//!
//! | provider     | endpoint                                            | parser source of truth                    |
//! |--------------|-----------------------------------------------------|-------------------------------------------|
//! | `rugcheck`   | `GET /v1/tokens/{mint}/report/summary`              | api.rugcheck.xyz/swagger/doc.json         |
//! | `goplus`     | `GET /api/v1/solana/token_security?contract_addresses={mint}` | docs.gopluslabs.io (Solana OpenAPI) |
//! | `birdeye`    | `GET /defi/token_security?address={mint}` (x-chain: solana) | data.birdeye.so security docs       |
//! | `dexscreener`| —                                                   | NO verified parser shipped ⇒ always refused |
//!
//! Build discipline (the `layout_verified` pattern, defense in depth behind
//! config validation):
//! * a provider must be enabled, named, have a non-empty base URL and declare
//!   `layout_verified = true`; otherwise it is REFUSED with a reason;
//! * `dexscreener` has no verified parser in this build, so it is refused even
//!   if an operator flips its flag — a config boolean cannot conjure a parser;
//! * Birdeye requires an API key (env var named by `api_key_env`); a missing
//!   credential is a refusal, never an anonymous call;
//! * with `fail_closed = true` (the default), ANY refused enabled provider is
//!   a startup error — an enabled check must not silently disappear.
//!
//! The gate ([`ExternalRiskGate::check`]) runs AFTER the local safety gates
//! on the entry path: `Some(false)` passes, `Some(true)` refuses, and `None`
//! (no provider could answer) refuses when `fail_closed` is on. A social
//! signal or a migration watch never reaches this gate's bypass — there is
//! none.

pub mod birdeye;
pub mod goplus;
pub mod rugcheck;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use solana_sdk::pubkey::Pubkey;

use bot_core::config::{RiskIntelConfig, RiskIntelProviderConfig};
use bot_core::error::{BotError, BotResult};

use super::external::{ExternalRiskClient, ExternalRiskProvider, HttpJsonProvider};

/// The closed provider vocabulary (matches config validation).
pub const PROVIDER_NAMES: [&str; 4] = ["rugcheck", "goplus", "birdeye", "dexscreener"];

/// Why one enabled provider was refused at build time. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRefusal {
    /// The name is outside the closed vocabulary.
    UnknownName,
    /// No base URL configured — no endpoint is guessed.
    EmptyBaseUrl,
    /// The base URL is not a plain http(s) origin (query/fragment/bad scheme).
    BadBaseUrl,
    /// The response schema was not verified (`layout_verified = false`).
    LayoutUnverified,
    /// No verified parser ships for this provider in this build.
    NoVerifiedParser,
    /// A required credential env var is unset or empty.
    MissingCredential,
    /// The credential cannot be encoded as an HTTP header value.
    BadCredential,
    /// The HTTP client could not be built (transport setup failure).
    ClientBuild,
}

impl ProviderRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderRefusal::UnknownName => "unknown_name",
            ProviderRefusal::EmptyBaseUrl => "empty_base_url",
            ProviderRefusal::BadBaseUrl => "bad_base_url",
            ProviderRefusal::LayoutUnverified => "layout_unverified",
            ProviderRefusal::NoVerifiedParser => "no_verified_parser",
            ProviderRefusal::MissingCredential => "missing_credential",
            ProviderRefusal::BadCredential => "bad_credential",
            ProviderRefusal::ClientBuild => "client_build",
        }
    }
}

/// One refused provider, with its configured name for the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedProvider {
    pub name: String,
    pub reason: ProviderRefusal,
}

/// The factory outcome: accepted provider handles plus explicit refusals.
#[derive(Default)]
pub struct ProviderBuild {
    pub providers: Vec<Arc<dyn ExternalRiskProvider>>,
    /// The accepted configs (same order as `providers`), for breaker sizing.
    pub accepted: Vec<RiskIntelProviderConfig>,
    pub refused: Vec<RefusedProvider>,
}

/// Normalize a configured base URL to a plain origin (scheme + host + path,
/// no trailing slash, no query/fragment). Returns `None` for anything else.
fn normalize_base_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

/// Read a credential from the named env var. Empty name ⇒ `Ok(None)` (the
/// provider decides whether a key is required); a named-but-unset/empty var
/// is a refusal, never an anonymous fallback.
fn read_credential(env_name: &str) -> Result<Option<String>, ProviderRefusal> {
    let name = env_name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(Some(v.trim().to_string())),
        _ => Err(ProviderRefusal::MissingCredential),
    }
}

/// The injected parser signature (see `super::external` for why parsing is
/// never hard-coded into the transport).
type ParseFn = fn(&serde_json::Value) -> BotResult<super::external::ExternalSignal>;

/// Build one provider handle from its config. `Err(reason)` is the explicit
/// refusal; disabled providers are skipped by the caller, not here.
fn build_one(
    p: &RiskIntelProviderConfig,
) -> Result<Arc<dyn ExternalRiskProvider>, ProviderRefusal> {
    let name = p.name.trim();
    if !PROVIDER_NAMES.contains(&name) {
        return Err(ProviderRefusal::UnknownName);
    }
    if p.base_url.trim().is_empty() {
        return Err(ProviderRefusal::EmptyBaseUrl);
    }
    if !p.layout_verified {
        return Err(ProviderRefusal::LayoutUnverified);
    }
    let base = normalize_base_url(&p.base_url).ok_or(ProviderRefusal::BadBaseUrl)?;

    let mut headers = reqwest::header::HeaderMap::new();
    let credential = read_credential(&p.api_key_env)?;

    let (label, template, parse): (&'static str, String, ParseFn) = match name {
        "rugcheck" => {
            if let Some(key) = &credential {
                let mut v = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| ProviderRefusal::BadCredential)?;
                v.set_sensitive(true);
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
            (
                "rugcheck",
                format!("{base}/v1/tokens/{{mint}}/report/summary"),
                rugcheck::parse_summary,
            )
        }
        "goplus" => {
            if let Some(key) = &credential {
                let mut v = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| ProviderRefusal::BadCredential)?;
                v.set_sensitive(true);
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
            (
                "goplus",
                format!("{base}/api/v1/solana/token_security?contract_addresses={{mint}}"),
                goplus::parse_token_security,
            )
        }
        "birdeye" => {
            // Birdeye's security endpoint requires a key; anonymous calls are
            // refused rather than attempted.
            let key = credential.ok_or(ProviderRefusal::MissingCredential)?;
            let mut v = reqwest::header::HeaderValue::from_str(&key)
                .map_err(|_| ProviderRefusal::BadCredential)?;
            v.set_sensitive(true);
            headers.insert(reqwest::header::HeaderName::from_static("x-api-key"), v);
            headers.insert(
                reqwest::header::HeaderName::from_static("x-chain"),
                reqwest::header::HeaderValue::from_static("solana"),
            );
            (
                "birdeye",
                format!("{base}/defi/token_security?address={{mint}}"),
                birdeye::parse_token_security,
            )
        }
        // No verified parser ships for dexscreener; the flag cannot conjure one.
        _ => return Err(ProviderRefusal::NoVerifiedParser),
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(p.timeout_ms.max(1)))
        .default_headers(headers)
        .build()
        .map_err(|_| ProviderRefusal::ClientBuild)?;
    let provider = HttpJsonProvider::new(label, template, parse)
        .map_err(|_| ProviderRefusal::ClientBuild)?
        .with_client(client);
    Ok(Arc::new(provider))
}

/// Build every configured provider. Disabled entries are skipped silently
/// (that is the default state); every ENABLED entry either produces a handle
/// or an explicit refusal.
pub fn build_providers(cfg: &RiskIntelConfig) -> ProviderBuild {
    let mut build = ProviderBuild::default();
    for p in &cfg.providers {
        if !p.enabled {
            continue;
        }
        match build_one(p) {
            Ok(handle) => {
                build.providers.push(handle);
                build.accepted.push(p.clone());
            }
            Err(reason) => build.refused.push(RefusedProvider {
                name: p.name.trim().to_string(),
                reason,
            }),
        }
    }
    build
}

/// Why the external gate refused an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalGateFailure {
    /// A provider answered "dangerous".
    Flagged,
    /// No provider could answer and `fail_closed` is on.
    Unavailable,
}

impl ExternalGateFailure {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExternalGateFailure::Flagged => "flagged",
            ExternalGateFailure::Unavailable => "unavailable",
        }
    }
}

/// The entry-path gate around an [`ExternalRiskClient`].
///
/// `check` is the ONLY decision surface: a clean verdict passes, a flagged
/// verdict refuses, and silence refuses when `fail_closed` is on. There is no
/// bypass for social signals, migration watches or any other caller.
pub struct ExternalRiskGate {
    client: ExternalRiskClient,
    fail_closed: bool,
}

impl ExternalRiskGate {
    /// Build from config. `Ok(None)` means no provider is enabled (the
    /// default) and the entry path is byte-for-byte unchanged. With
    /// `fail_closed` on, any refused enabled provider is a startup error.
    pub fn from_config(cfg: &RiskIntelConfig) -> BotResult<Option<Self>> {
        let build = build_providers(cfg);
        if !build.refused.is_empty() {
            let summary = build
                .refused
                .iter()
                .map(|r| format!("{}:{}", r.name, r.reason.as_str()))
                .collect::<Vec<_>>()
                .join(", ");
            if cfg.fail_closed {
                return Err(BotError::config(format!(
                    "sniper.risk_intel: enabled providers refused at build ({summary}); \
                     fix the config or disable them — an enabled check must not silently vanish"
                )));
            }
            tracing::warn!(
                refused = %summary,
                "risk_intel: enabled providers refused at build (fail_closed is off)"
            );
        }
        if build.providers.is_empty() {
            return Ok(None);
        }
        // The client shares one breaker parameter set across providers; size
        // it conservatively from the accepted configs: shed at the LOWEST
        // configured threshold and stay open for the LONGEST configured
        // cooldown.
        let threshold = build
            .accepted
            .iter()
            .map(|p| p.breaker_failure_threshold.max(1))
            .min()
            .unwrap_or(3);
        let cooldown_ms = build
            .accepted
            .iter()
            .map(|p| p.breaker_open_ms)
            .max()
            .unwrap_or(30_000);
        let client = ExternalRiskClient::enabled_with(
            build.providers,
            Duration::from_secs(cfg.verdict_ttl_secs),
            threshold,
            Duration::from_millis(cooldown_ms),
        );
        Ok(Some(ExternalRiskGate {
            client,
            fail_closed: cfg.fail_closed,
        }))
    }

    /// Wrap an existing client (tests / server injection).
    pub fn from_client(client: ExternalRiskClient, fail_closed: bool) -> Self {
        ExternalRiskGate {
            client,
            fail_closed,
        }
    }

    /// Whether this gate can produce verdicts at all.
    pub fn is_enabled(&self) -> bool {
        self.client.is_enabled()
    }

    /// Check one mint. See the type docs for the decision table.
    pub async fn check(
        &self,
        mint: &Pubkey,
        now: DateTime<Utc>,
    ) -> Result<(), ExternalGateFailure> {
        match self.client.evaluate(mint, now).await {
            Some(false) => Ok(()),
            Some(true) => Err(ExternalGateFailure::Flagged),
            None => {
                if self.fail_closed {
                    Err(ExternalGateFailure::Unavailable)
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::super::external::ExternalSignal;

    fn refusal_of(p: &RiskIntelProviderConfig) -> ProviderRefusal {
        match build_one(p) {
            Err(r) => r,
            Ok(_) => panic!("expected a refusal, got a provider handle"),
        }
    }

    fn provider_cfg(name: &str) -> RiskIntelProviderConfig {
        RiskIntelProviderConfig {
            name: name.into(),
            enabled: true,
            base_url: "https://api.example.com".into(),
            api_key_env: String::new(),
            layout_verified: true,
            timeout_ms: 2_000,
            breaker_failure_threshold: 3,
            breaker_open_ms: 30_000,
        }
    }

    fn intel_cfg(providers: Vec<RiskIntelProviderConfig>) -> RiskIntelConfig {
        RiskIntelConfig {
            providers,
            fail_closed: true,
            verdict_ttl_secs: 60,
        }
    }

    struct FakeProvider {
        flagged: bool,
        calls: AtomicU32,
    }

    #[async_trait]
    impl ExternalRiskProvider for FakeProvider {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn assess(&self, _mint: &Pubkey) -> BotResult<ExternalSignal> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ExternalSignal {
                flagged: self.flagged,
                source: "fake".into(),
                detail: String::new(),
            })
        }
    }

    #[test]
    fn the_default_config_builds_nothing() {
        let gate = ExternalRiskGate::from_config(&RiskIntelConfig::default()).unwrap();
        assert!(gate.is_none());
    }

    #[test]
    fn disabled_providers_are_skipped_silently() {
        let mut p = provider_cfg("rugcheck");
        p.enabled = false;
        p.layout_verified = false; // would refuse if enabled
        let build = build_providers(&intel_cfg(vec![p]));
        assert!(build.providers.is_empty());
        assert!(build.refused.is_empty());
    }

    #[test]
    fn every_build_refusal_is_explicit() {
        let mut p = provider_cfg("mystery");
        assert_eq!(refusal_of(&p), ProviderRefusal::UnknownName);
        p = provider_cfg("rugcheck");
        p.base_url = "  ".into();
        assert_eq!(refusal_of(&p), ProviderRefusal::EmptyBaseUrl);
        p = provider_cfg("rugcheck");
        p.base_url = "https://api.example.com?x=1".into();
        assert_eq!(refusal_of(&p), ProviderRefusal::BadBaseUrl);
        p = provider_cfg("rugcheck");
        p.layout_verified = false;
        assert_eq!(refusal_of(&p), ProviderRefusal::LayoutUnverified);
        p = provider_cfg("dexscreener");
        assert_eq!(refusal_of(&p), ProviderRefusal::NoVerifiedParser);
        p = provider_cfg("birdeye");
        assert_eq!(refusal_of(&p), ProviderRefusal::MissingCredential);
    }

    #[test]
    fn verified_providers_build_with_their_endpoints() {
        for name in ["rugcheck", "goplus"] {
            let p = provider_cfg(name);
            assert!(build_one(&p).is_ok(), "{name} must build");
        }
        let mut p = provider_cfg("birdeye");
        p.api_key_env = "SNIPER_TEST_BIRDEYE_KEY".into();
        std::env::set_var("SNIPER_TEST_BIRDEYE_KEY", "test-key");
        assert!(build_one(&p).is_ok());
        std::env::remove_var("SNIPER_TEST_BIRDEYE_KEY");
        // Named but unset env var ⇒ refusal, never anonymous.
        assert_eq!(refusal_of(&p), ProviderRefusal::MissingCredential);
    }

    #[test]
    fn fail_closed_turns_a_refused_enabled_provider_into_a_startup_error() {
        let mut p = provider_cfg("rugcheck");
        p.layout_verified = false;
        let cfg = intel_cfg(vec![p]);
        assert!(ExternalRiskGate::from_config(&cfg).is_err());
        // With fail_closed off the refusal is logged and the gate is absent.
        let mut loose = cfg.clone();
        loose.fail_closed = false;
        assert!(ExternalRiskGate::from_config(&loose).unwrap().is_none());
    }

    #[tokio::test]
    async fn the_gate_decision_table_is_exact() {
        let mint = Pubkey::new_unique();
        let now = Utc::now();
        let clean = ExternalRiskGate::from_client(
            ExternalRiskClient::enabled_with(
                vec![Arc::new(FakeProvider {
                    flagged: false,
                    calls: AtomicU32::new(0),
                })],
                Duration::from_secs(60),
                3,
                Duration::from_secs(30),
            ),
            true,
        );
        assert_eq!(clean.check(&mint, now).await, Ok(()));
        let flagged = ExternalRiskGate::from_client(
            ExternalRiskClient::enabled_with(
                vec![Arc::new(FakeProvider {
                    flagged: true,
                    calls: AtomicU32::new(0),
                })],
                Duration::from_secs(60),
                3,
                Duration::from_secs(30),
            ),
            true,
        );
        assert_eq!(
            flagged.check(&mint, now).await,
            Err(ExternalGateFailure::Flagged)
        );
        // Silence: fail_closed refuses, fail_open passes.
        let silent_closed = ExternalRiskGate::from_client(ExternalRiskClient::disabled(), true);
        assert_eq!(
            silent_closed.check(&mint, now).await,
            Err(ExternalGateFailure::Unavailable)
        );
        let silent_open = ExternalRiskGate::from_client(ExternalRiskClient::disabled(), false);
        assert_eq!(silent_open.check(&mint, now).await, Ok(()));
    }

    #[test]
    fn base_url_normalization_strips_trailing_slash_and_rejects_queries() {
        assert_eq!(
            normalize_base_url("https://api.rugcheck.xyz/"),
            Some("https://api.rugcheck.xyz".into())
        );
        assert_eq!(normalize_base_url("ftp://x.com"), None);
        assert_eq!(normalize_base_url("https://x.com/#frag"), None);
        assert_eq!(normalize_base_url("not a url"), None);
    }
}

//! Standard Solana `sendTransaction` landing route (Part A batch 8).
//!
//! This route speaks ONLY the stable, public Solana JSON-RPC
//! `sendTransaction` protocol (base64 encoding, `skipPreflight`, `maxRetries:
//! 0`) — the same shape the proven `helius_sender` uses. It implements NO
//! vendor-specific extra, NO proprietary bundle format, and guesses NO
//! endpoint or minimum tip.
//!
//! It is the adapter the factory maps the newer landing labels (`nozomi`,
//! `zeroslot`, `nextblock`, `bloxroute`, `astralane`, `blockrazor`) onto,
//! **only when the operator has set `layout_verified = true`** — i.e. attested
//! that the configured endpoint accepts standard `sendTransaction`. Until that
//! attestation the factory refuses the route; this type is never constructed
//! for an unverified config. A vendor that requires a proprietary wire format
//! must NOT be pointed here; it needs its own verified adapter first.
//!
//! Acceptance ≠ landing: a `SendReceipt` means the node took the bytes;
//! confirmation stays with the executor's confirm loop.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Client;
use serde_json::json;

use bot_core::error::{BotError, BotResult};

use super::{LandingProvider, SendReceipt};

/// A standard `sendTransaction` route with a stable, low-cardinality label.
#[derive(Clone)]
pub struct SendTransactionRoute {
    label: &'static str,
    http: Client,
    endpoint: String,
}

impl SendTransactionRoute {
    /// Build a route. `label` is the provider's config name; `endpoint` is the
    /// full RPC URL (may carry an auth query parameter — never logged).
    /// `timeout` bounds the request inside the landing window.
    pub fn new(
        label: &'static str,
        endpoint: impl Into<String>,
        timeout: Duration,
    ) -> BotResult<Self> {
        let endpoint = endpoint.into();
        if endpoint.trim().is_empty() {
            return Err(BotError::config(format!(
                "landing {label}: endpoint is not configured"
            )));
        }
        let http = Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| BotError::config(format!("landing {label}: http client: {e}")))?;
        Ok(SendTransactionRoute {
            label,
            http,
            endpoint,
        })
    }

    /// Share an HTTP client (connection pooling across routes).
    #[must_use]
    pub fn with_client(mut self, http: Client) -> Self {
        self.http = http;
        self
    }
}

#[async_trait]
impl LandingProvider for SendTransactionRoute {
    fn name(&self) -> &'static str {
        self.label
    }

    async fn send(&self, signed_tx_base64: &str, signature: &str) -> BotResult<SendReceipt> {
        if signed_tx_base64.is_empty() {
            return Err(BotError::invalid(format!(
                "landing {}: empty transaction bytes",
                self.label
            )));
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "sendTransaction",
            "params": [signed_tx_base64, {
                "encoding": "base64",
                "skipPreflight": true,
                "maxRetries": 0
            }]
        });
        let response = self
            .http
            .post(&self.endpoint)
            .json(&body)
            .send()
            .await
            .map_err(|e| BotError::http(format!("landing {} post: {e}", self.label)))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| BotError::http(format!("landing {} body: {e}", self.label)))?;
        if !status.is_success() {
            return Err(BotError::http(format!(
                "landing {} http {status}",
                self.label
            )));
        }
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| BotError::encoding(format!("landing {} json: {e}", self.label)))?;
        if let Some(err) = value.get("error") {
            return Err(BotError::solana(format!(
                "landing {} error: {err}",
                self.label
            )));
        }
        // sendTransaction echoes the signature on success; trust OURS.
        Ok(SendReceipt {
            provider: self.label.to_string(),
            signature: signature.to_string(),
            provider_receipt: None,
            accepted_at: Instant::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_bytes_are_rejected_offline() {
        let route =
            SendTransactionRoute::new("nozomi", "http://127.0.0.1:1", Duration::from_secs(1))
                .unwrap();
        let err = route.send("", "sig").await.unwrap_err();
        assert!(err.to_string().contains("empty transaction"));
    }

    #[test]
    fn an_empty_endpoint_is_a_configuration_error() {
        assert!(SendTransactionRoute::new("zeroslot", "  ", Duration::from_secs(1)).is_err());
    }

    #[test]
    fn the_label_is_the_provider_name() {
        let route = SendTransactionRoute::new(
            "blockrazor",
            "https://example.invalid/rpc",
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(route.name(), "blockrazor");
    }
}

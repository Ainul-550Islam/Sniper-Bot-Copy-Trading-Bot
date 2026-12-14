//! Parallel multi-send (Part A batch 8) — the SAME signed bytes to every
//! healthy route at once, first ACCEPTANCE wins.
//!
//! Because every route receives byte-identical input, the transaction
//! signature is identical on all of them: this can never produce two
//! different transactions, and a double-acceptance is the same landing, not
//! a double-spend. Confirmation still belongs to the executor's confirm loop.
//!
//! Semantics:
//! * a fast FAILURE does not win the race — the remaining routes keep going;
//! * the first `Ok` wins and the rest are dropped;
//! * if no route accepts within `first_ack_timeout`, the outcome is reported
//!   as AMBIGUOUS (the executor's ledger treats it as send-unknown, never as
//!   a definite rejection that could be blindly retried).

use std::sync::Arc;
use std::time::Duration;

use futures::future::{select_all, BoxFuture, FutureExt};

use bot_core::error::{BotError, BotResult};

use super::{LandingProvider, SendReceipt};

/// Send to all routes in parallel; return the first acceptance, or an
/// ambiguous error when the first-ack window elapses with no acceptance.
pub async fn send_parallel(
    providers: &[Arc<dyn LandingProvider>],
    signed_tx_base64: &str,
    signature: &str,
    first_ack_timeout: Duration,
) -> BotResult<SendReceipt> {
    if providers.is_empty() {
        return Err(BotError::config(
            "landing: parallel router has no providers configured",
        ));
    }
    let mut futs: Vec<BoxFuture<'static, BotResult<SendReceipt>>> = providers
        .iter()
        .map(|p| {
            let p = Arc::clone(p);
            let tx = signed_tx_base64.to_string();
            let sig = signature.to_string();
            async move { p.send(&tx, &sig).await }.boxed()
        })
        .collect();

    let race = async move {
        let mut last_err: Option<BotError> = None;
        while !futs.is_empty() {
            let (result, _idx, remaining) = select_all(futs).await;
            match result {
                Ok(receipt) => return Ok(receipt),
                Err(e) => {
                    last_err = Some(e);
                    futs = remaining;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| BotError::rpc("landing: every parallel route refused")))
    };

    match tokio::time::timeout(first_ack_timeout, race).await {
        Ok(inner) => inner,
        Err(_) => Err(BotError::rpc(
            "landing: no route accepted within the first-ack window (ambiguous)",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    struct Delayed {
        label: &'static str,
        delay: Duration,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl LandingProvider for Delayed {
        fn name(&self) -> &'static str {
            self.label
        }
        async fn send(&self, _tx: &str, sig: &str) -> BotResult<SendReceipt> {
            tokio::time::sleep(self.delay).await;
            if self.fail {
                return Err(BotError::rpc(format!("{}: refused", self.label)));
            }
            Ok(SendReceipt {
                provider: self.label.to_string(),
                signature: sig.to_string(),
                provider_receipt: None,
                accepted_at: Instant::now(),
            })
        }
    }

    fn arc(p: Delayed) -> Arc<dyn LandingProvider> {
        Arc::new(p)
    }

    #[tokio::test]
    async fn the_fastest_acceptance_wins() {
        let providers = vec![
            arc(Delayed {
                label: "slow",
                delay: Duration::from_millis(200),
                fail: false,
            }),
            arc(Delayed {
                label: "fast",
                delay: Duration::from_millis(5),
                fail: false,
            }),
        ];
        let receipt = send_parallel(&providers, "tx", "sig", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(receipt.provider, "fast");
        assert_eq!(receipt.signature, "sig");
    }

    #[tokio::test]
    async fn a_fast_failure_does_not_win_the_race() {
        let providers = vec![
            arc(Delayed {
                label: "quickfail",
                delay: Duration::from_millis(1),
                fail: true,
            }),
            arc(Delayed {
                label: "steady",
                delay: Duration::from_millis(30),
                fail: false,
            }),
        ];
        let receipt = send_parallel(&providers, "tx", "sig", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(receipt.provider, "steady");
    }

    #[tokio::test]
    async fn all_failures_surface_an_error() {
        let providers = vec![
            arc(Delayed {
                label: "a",
                delay: Duration::from_millis(1),
                fail: true,
            }),
            arc(Delayed {
                label: "b",
                delay: Duration::from_millis(2),
                fail: true,
            }),
        ];
        assert!(
            send_parallel(&providers, "tx", "sig", Duration::from_secs(2))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn no_acceptance_in_the_window_is_ambiguous() {
        let providers = vec![arc(Delayed {
            label: "tooslow",
            delay: Duration::from_millis(500),
            fail: false,
        })];
        let err = send_parallel(&providers, "tx", "sig", Duration::from_millis(20))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ambiguous"));
    }

    #[tokio::test]
    async fn an_empty_set_is_a_configuration_error() {
        let providers: Vec<Arc<dyn LandingProvider>> = vec![];
        assert!(
            send_parallel(&providers, "tx", "sig", Duration::from_secs(1))
                .await
                .is_err()
        );
    }
}

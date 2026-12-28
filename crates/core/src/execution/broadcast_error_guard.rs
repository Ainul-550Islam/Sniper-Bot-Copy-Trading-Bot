//! Fail-closed guard for broadcast-error classification
//! (`docs/KNOWN-LIMITATIONS.md` #45 — actual broadcast-error classification).
//!
//! A definite failure verdict re-arms an intent for a fresh broadcast, so
//! mistaking an ambiguous/landed error for a node rejection invites a double
//! spend. This guard pins the money-safety precedence in the REAL production
//! `FailureClass::classify_message` and in `solana-kit::execute::classify_send_error`:
//!
//! 1. `already processed` ⇒ `ConfirmationTimeout` (ambiguous; reconciliation owns it).
//! 2. Transport/gateway/unavailability markers ⇒ `TransportAmbiguous`, even when
//!    the text also carries a rejection word or an incidental "429" digit run.
//! 3. Only explicit node rejection wording or on-chain program failure is definite.

use super::FailureClass;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BroadcastErrorViolation {
    MissingContract(&'static str),
    ForbiddenDefiniteMarker(&'static str),
    MissingStartupAssert,
}

impl fmt::Display for BroadcastErrorViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "broadcast error contract missing: {needle}")
            }
            Self::ForbiddenDefiniteMarker(marker) => {
                write!(f, "ambiguous transport wording in definite table: {marker}")
            }
            Self::MissingStartupAssert => {
                f.write_str("broadcast error guard is not asserted at startup")
            }
        }
    }
}

impl std::error::Error for BroadcastErrorViolation {}

/// Messages that PROVE the signed transaction may already be on chain or that
/// the transport/gateway failed after a possible forward. None of these may
/// ever be classified as a definite node rejection.
pub const AMBIGUOUS_CORPUS: &[&str] = &[
    "Transaction was already processed",
    "sendTransaction: AlreadyProcessed",
    "node not available: invalid response",
    "invalid certificate while sending transaction",
    "connection closed after invalid header",
    "rpc service unavailable, request rejected",
    "timed out after 429ms",
    "HTTP 502 Bad Gateway: invalid status code",
    "error sending request: hyper::error",
    "DNS resolution failed for rpc endpoint",
    "gateway timeout with invalid body",
    "something nobody has seen",
];

/// Definite node / on-chain outcomes that must never become ambiguous.
pub const DEFINITE_CORPUS: &[(&str, FailureClass)] = &[
    (
        "invalid transaction: Versioned transaction message is not sanitized",
        FailureClass::Rejected,
    ),
    (
        "Transaction precompile verification failure BlockhashNotFound",
        FailureClass::BlockhashExpired,
    ),
    (
        "insufficient funds for rent",
        FailureClass::InsufficientFunds,
    ),
    ("HTTP 429 Too Many Requests", FailureClass::RateLimited),
    (
        "Transaction simulation failed: custom program error",
        FailureClass::SimulationRejected,
    ),
    (
        "Transaction failed: custom program error 0x1",
        FailureClass::LandedFailed,
    ),
];

/// Check the real production classifier on the full corpus. This is a runtime
/// invariant, not a source-text heuristic: any future edit that widens the
/// definite table to swallow an ambiguous message fails here.
pub fn verify_classifier_behavior() -> Result<(), BroadcastErrorViolation> {
    for msg in AMBIGUOUS_CORPUS {
        let class = FailureClass::classify_message(msg);
        if class == FailureClass::Rejected
            || class == FailureClass::InsufficientFunds
            || class == FailureClass::SimulationRejected
            || class == FailureClass::LandedFailed
        {
            return Err(BroadcastErrorViolation::ForbiddenDefiniteMarker(msg));
        }
        if !class.is_ambiguous() && !class.is_retryable_with_rebuild() {
            return Err(BroadcastErrorViolation::ForbiddenDefiniteMarker(msg));
        }
    }
    for (msg, expected) in DEFINITE_CORPUS {
        if FailureClass::classify_message(msg) != *expected {
            return Err(BroadcastErrorViolation::ForbiddenDefiniteMarker(msg));
        }
    }
    Ok(())
}

fn definite_table(src: &str) -> Option<&str> {
    let start = src.find("const DEFINITE: &[&str] = &[")?;
    let rest = &src[start..];
    let close = rest.find("];")?;
    Some(&rest[..close])
}

pub fn verify_broadcast_error_source(
    execution_src: &str,
    execute_src: &str,
    main_src: &str,
) -> Result<(), BroadcastErrorViolation> {
    for needle in [
        "pub fn classify_message(err: &str) -> FailureClass {",
        "lower.contains(\"already processed\")",
        "FailureClass::ConfirmationTimeout",
        "const AMBIGUOUS_TRANSPORT: &[&str] = &[",
        "if AMBIGUOUS_TRANSPORT.iter().any(|m| lower.contains(m)) {",
        "return FailureClass::LandedFailed;",
        "const DEFINITE: &[&str] = &[",
    ] {
        if !execution_src.contains(needle) {
            return Err(BroadcastErrorViolation::MissingContract(needle));
        }
    }
    // "already processed" and the ambiguous transport table must appear BEFORE
    // the definite rejection table in the classifier body.
    let classifier = execution_src
        .split("pub fn classify_message(err: &str) -> FailureClass {")
        .nth(1)
        .ok_or(BroadcastErrorViolation::MissingContract(
            "pub fn classify_message(err: &str) -> FailureClass {",
        ))?
        .split("\n    }\n")
        .next()
        .unwrap_or("");
    let pos_landed = classifier
        .find("lower.contains(\"already processed\")")
        .ok_or(BroadcastErrorViolation::MissingContract(
            "lower.contains(\"already processed\")",
        ))?;
    let pos_transport = classifier.find("const AMBIGUOUS_TRANSPORT").ok_or(
        BroadcastErrorViolation::MissingContract("const AMBIGUOUS_TRANSPORT"),
    )?;
    let pos_definite = classifier
        .find("const DEFINITE")
        .ok_or(BroadcastErrorViolation::MissingContract("const DEFINITE"))?;
    if !(pos_landed < pos_transport && pos_transport < pos_definite) {
        return Err(BroadcastErrorViolation::MissingContract(
            "money-safety classification precedence",
        ));
    }
    if let Some(table) = definite_table(execution_src) {
        for forbidden in ["\"not available\"", "\"invalid\",", "\"already processed\""] {
            if table.contains(forbidden) {
                return Err(BroadcastErrorViolation::ForbiddenDefiniteMarker(forbidden));
            }
        }
    } else {
        return Err(BroadcastErrorViolation::MissingContract(
            "const DEFINITE: &[&str] = &[",
        ));
    }
    for needle in [
        "match crate::provider::classify_message(err) {",
        "RpcErrorClass::RateLimited { .. } => SendFailure::Ambiguous",
        "RpcErrorClass::Unavailable => {",
    ] {
        if !execute_src.contains(needle) {
            return Err(BroadcastErrorViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_broadcast_error_source(") {
        return Err(BroadcastErrorViolation::MissingStartupAssert);
    }
    verify_classifier_behavior()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn production() -> Result<(), BroadcastErrorViolation> {
        verify_broadcast_error_source(
            &root("execution/mod.rs"),
            &root("../../solana-kit/src/execute.rs"),
            &root("../../server/src/main.rs"),
        )
    }

    #[test]
    fn real_production_classifier_is_money_safe() {
        assert_eq!(production(), Ok(()));
    }

    #[test]
    fn already_processed_is_ambiguous_and_parks_in_pending() {
        let c = FailureClass::classify_message("AlreadyProcessed: transaction landed");
        assert!(c.is_ambiguous());
        assert!(!c.is_retryable_with_rebuild());
        assert_eq!(c.terminal_state(), super::super::ExecutionState::Pending);
    }

    #[test]
    fn transport_markers_beat_definite_words() {
        assert_eq!(
            FailureClass::classify_message("invalid certificate: connection reset"),
            FailureClass::TransportAmbiguous
        );
        assert_eq!(
            FailureClass::classify_message("timed out after 429ms"),
            FailureClass::TransportAmbiguous
        );
    }

    #[test]
    fn reverting_to_the_old_definite_table_fails_closed() {
        let bad = root("execution/mod.rs").replace(
            "\"not sanitized\",",
            "\"not sanitized\",\n            \"not available\",\n            \"already processed\",",
        );
        assert!(matches!(
            verify_broadcast_error_source(
                &bad,
                &root("../../solana-kit/src/execute.rs"),
                &root("../../server/src/main.rs")
            ),
            Err(BroadcastErrorViolation::ForbiddenDefiniteMarker(_))
        ));
    }

    #[test]
    fn dropping_the_startup_assert_fails_closed() {
        let bad_main =
            root("../../server/src/main.rs").replace("verify_broadcast_error_source(", "");
        assert_eq!(
            verify_broadcast_error_source(
                &root("execution/mod.rs"),
                &root("../../solana-kit/src/execute.rs"),
                &bad_main
            ),
            Err(BroadcastErrorViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn dropping_transport_precedence_fails_closed() {
        let bad = root("execution/mod.rs").replace(
            "if AMBIGUOUS_TRANSPORT.iter().any(|m| lower.contains(m)) {",
            "",
        );
        assert_eq!(
            verify_broadcast_error_source(
                &bad,
                &root("../../solana-kit/src/execute.rs"),
                &root("../../server/src/main.rs")
            ),
            Err(BroadcastErrorViolation::MissingContract(
                "if AMBIGUOUS_TRANSPORT.iter().any(|m| lower.contains(m)) {"
            ))
        );
    }

    #[test]
    fn violations_have_actionable_display() {
        assert!(BroadcastErrorViolation::MissingStartupAssert
            .to_string()
            .contains("startup"));
        assert!(BroadcastErrorViolation::ForbiddenDefiniteMarker("x")
            .to_string()
            .contains("ambiguous"));
    }
}

//! Money-safety contract for execution identity and sink durability (#44).
//!
//! Two production fixes made in Batch 22 had only source review locally:
//!
//! 1. `execution/mod.rs::intent_id` length-prefixes parts containing the `|`
//!    separator under `INTENT_ID_AMBIGUOUS_VERSION = "v2"`, so two logically
//!    distinct transactions can no longer collide on one intent id (which the
//!    duplicate guard would treat as a replay). Unambiguous parts keep the
//!    exact `v1` bytes so in-flight ids survive an upgrade.
//! 2. `ExecutionSink::on_transition_checked` + `ExecutionLedgerSink` return
//!    `Err` when a lifecycle row or transition event could not be persisted;
//!    `ExecutionLedger::notify` records the intent in `unpersisted` and meters
//!    `bot_execution_sink_failures_total` instead of swallowing the failure.
//!
//! Both were executed directly from the real production files via standalone
//! `rustc --test` (58/58 in `/home/user/execution-real-tests.txt`, including
//! `intent_identity_tests` 3/3 and `sink_durability_tests` 2/2). This std-only
//! guard pins the source contract at server startup against future regressions.

use std::fmt;

/// Version tag used when any part contains the `|` separator.
pub const AMBIGUOUS_VERSION: &str = "v2";
/// Unambiguous parts keep the original `v1` encoding.
pub const LEGACY_VERSION: &str = "v1";
/// Metered by `ExecutionLedger::notify` when a checked sink fails.
pub const SINK_FAILURE_METRIC: &str = "bot_execution_sink_failures_total";
/// Metered by `ExecutionLedgerSink::meter_failure`.
pub const PERSIST_FAILURE_METRIC: &str = "bot_execution_persist_failures_total";

/// Reference v1 canonical encoding (byte-identical to the pre-fix format).
pub fn canonical_v1(parts: &[&str]) -> String {
    let mut out = String::from(LEGACY_VERSION);
    for p in parts {
        out.push('|');
        out.push_str(p);
    }
    out
}

/// Reference v2 length-prefixed encoding for ambiguous parts.
pub fn canonical_v2(parts: &[&str]) -> String {
    let mut out = String::from(AMBIGUOUS_VERSION);
    for p in parts {
        out.push('|');
        out.push_str(&p.len().to_string());
        out.push(':');
        out.push_str(p);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionDurabilityViolation {
    /// A required source contract needle is missing.
    MissingContract(&'static str),
    /// The checked sink path could silently report success on a write failure.
    SwallowedSinkFailure,
}

impl fmt::Display for ExecutionDurabilityViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "execution durability contract missing: {needle}")
            }
            Self::SwallowedSinkFailure => f.write_str(
                "checked execution sink must propagate persistence failures to the ledger",
            ),
        }
    }
}

impl std::error::Error for ExecutionDurabilityViolation {}

/// Verify `execution/mod.rs`, `persist.rs` and the `main.rs` startup wiring.
pub fn verify_execution_durability_source(
    ledger_src: &str,
    persist_src: &str,
    main_src: &str,
) -> Result<(), ExecutionDurabilityViolation> {
    let needle = |src: &str, expected: &'static str| -> Result<(), ExecutionDurabilityViolation> {
        if src.contains(expected) {
            Ok(())
        } else {
            Err(ExecutionDurabilityViolation::MissingContract(expected))
        }
    };

    for expected in [
        "pub const INTENT_ID_AMBIGUOUS_VERSION: &str = \"v2\"",
        "pub const INTENT_ID_VERSION: &str = \"v1\"",
        "if refs.iter().any(|p| p.contains('|'))",
        "canonical.push_str(&p.len().to_string())",
        "async fn on_transition_checked(",
        "unpersisted.insert(record.intent_id.clone(), e)",
        SINK_FAILURE_METRIC,
    ] {
        needle(ledger_src, expected)?;
    }
    for expected in [
        "impl ExecutionSink for ExecutionLedgerSink",
        "async fn on_transition_checked(",
        "Self::meter_failure(\"upsert\")",
        "Self::meter_failure(\"event\")",
        PERSIST_FAILURE_METRIC,
        "None => Ok(())",
    ] {
        needle(persist_src, expected)?;
    }
    needle(main_src, "verify_execution_durability_source(")?;

    // A checked sink that cannot return an error would silently reintroduce
    // the false "durable trail complete" answer.
    let checked = persist_src
        .split("async fn on_transition_checked(")
        .nth(1)
        .unwrap_or("");
    if !checked.contains("Err(bot_core::error::BotError::db(e))") {
        return Err(ExecutionDurabilityViolation::SwallowedSinkFailure);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
    }

    #[test]
    fn production_execution_durability_contract_holds() {
        let ledger = read("../../core/src/execution/mod.rs");
        let persist = read("persist.rs");
        let main = read("main.rs");
        assert_eq!(
            verify_execution_durability_source(&ledger, &persist, &main),
            Ok(())
        );
    }

    #[test]
    fn separator_inside_a_part_cannot_forge_another_identity() {
        assert_eq!(
            canonical_v1(&["a|b", "c"]),
            canonical_v1(&["a", "b|c"]),
            "v1 really did collide"
        );
        assert_ne!(canonical_v2(&["a|b", "c"]), canonical_v2(&["a", "b|c"]));
        assert_ne!(canonical_v2(&["a|b"]), canonical_v2(&["a", "b"]));
        assert_ne!(canonical_v2(&["x", ""]), canonical_v2(&["x|"]));
        assert_ne!(canonical_v2(&[]), canonical_v2(&[""]));
    }

    #[test]
    fn unambiguous_encoding_is_byte_identical_to_v1() {
        let parts = ["wallet-pubkey", "sniper-entry", "instruction-digest"];
        assert_eq!(
            canonical_v1(&parts),
            "v1|wallet-pubkey|sniper-entry|instruction-digest"
        );
        assert!(canonical_v2(&parts).starts_with("v2|13:wallet-pubkey|"));
    }

    #[test]
    fn length_prefixed_parts_encode_length_in_bytes_not_chars() {
        assert_eq!(canonical_v2(&["a|b", "c"]), "v2|3:a|b|1:c");
        assert_eq!(canonical_v2(&["é|", "x"]), "v2|3:é||1:x");
    }

    #[test]
    fn swallowed_sink_failure_is_refused() {
        let ledger = read("../../core/src/execution/mod.rs");
        let persist = read("persist.rs").replace("Err(bot_core::error::BotError::db(e))", "Ok(())");
        let main = read("main.rs");
        assert_eq!(
            verify_execution_durability_source(&ledger, &persist, &main),
            Err(ExecutionDurabilityViolation::SwallowedSinkFailure)
        );
    }

    #[test]
    fn missing_v2_prefix_is_refused() {
        let ledger = read("../../core/src/execution/mod.rs")
            .replace("canonical.push_str(&p.len().to_string())", "");
        let persist = read("persist.rs");
        let main = read("main.rs");
        assert_eq!(
            verify_execution_durability_source(&ledger, &persist, &main),
            Err(ExecutionDurabilityViolation::MissingContract(
                "canonical.push_str(&p.len().to_string())"
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(ExecutionDurabilityViolation::SwallowedSinkFailure
            .to_string()
            .contains("persistence failures"));
        assert!(ExecutionDurabilityViolation::MissingContract("x")
            .to_string()
            .contains("execution durability"));
    }
}

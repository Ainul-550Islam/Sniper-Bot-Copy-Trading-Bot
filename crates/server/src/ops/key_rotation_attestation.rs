//! Key-rotation attestation gate (leaked staking_suite keypair follow-up).
//!
//! `ops::key_hygiene_guard` fails closed when the operator tries to *use* the
//! publicly leaked key. Rotating that key, however, is an offline operator
//! action this binary cannot perform: generate a fresh keypair on an
//! air-gapped machine, move funds and token authorities, revoke approvals,
//! and purge the public remote history (filter-repo + force-push + GitHub
//! support confirmation). This module reads the operator's attestation file
//! (`evidence/security/key-rotation.json`, path overridable via the
//! `KEY_ROTATION_ATTESTATION_PATH` env var) and reports progress as a
//! **Warn-only** preflight check so that:
//!
//! * a fresh buyer who never held the leaked key is never blocked from
//!   starting the server (they have nothing to rotate);
//! * the operator still sees a loud, redacted reminder until the rotation is
//!   fully attested;
//! * the denylist fingerprints in `key_hygiene_guard` stay in force forever —
//!   an attestation never un-leaks the old key.
//!
//! Fail-closed rules (mirroring the runtime fence clock guard): an attestation
//! dated in the future beyond [`FUTURE_SKEW_TOLERANCE_SECS`], or dated before
//! the leak was confirmed, is [`RotationGate::Malformed`], never
//! [`RotationGate::Attested`]. A `pass` result requires every sub-step plus a
//! non-empty `attestation_ref` (support ticket id, transaction signature or
//! provider reference) — never fabricated.

use std::fs;

use chrono::{DateTime, Utc};

/// Default attestation file, relative to the server's working directory.
pub const DEFAULT_ATTESTATION_PATH: &str = "evidence/security/key-rotation.json";

/// Maximum clock skew accepted on a future `rotated_at_utc` (seconds).
/// Mirrors the runtime fence guard's `FUTURE_SKEW_TOLERANCE` so a skewed or
/// corrupt attestation can never claim a rotation that has not happened yet.
pub const FUTURE_SKEW_TOLERANCE_SECS: i64 = 5;

/// The leak was publicly confirmed on this UTC date (key-hygiene guard
/// provenance note). A rotation attested *before* the leak was known cannot
/// be a response to the leak and is rejected as malformed.
pub const LEAK_CONFIRMED_UTC: &str = "2026-12-22T00:00:00Z";

/// Allowed `history_purge` values, in completion order. Any other string is a
/// parse error so a typo can never be read as "confirmed".
pub const ALLOWED_HISTORY_PURGE: [&str; 4] = [
    "not_started",
    "local_rewrite_only",
    "force_pushed",
    "force_pushed_and_support_confirmed",
];

/// Operator-attested rotation facts, parsed strictly from the JSON file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationFacts {
    /// RFC3339 UTC instant of the rotation, or `None` while un-rotated.
    pub rotated_at_utc: Option<String>,
    /// All funds and token balances moved off the leaked key.
    pub funds_transferred: bool,
    /// Every delegate/approval/authority on the leaked key revoked.
    pub authorities_revoked: bool,
    /// One of [`ALLOWED_HISTORY_PURGE`].
    pub history_purge: String,
    /// Base58 pubkey of the replacement key (public material, safe to log).
    pub new_pubkey_base58: String,
    /// Non-empty real-world reference for the attestation. Never fabricated.
    pub attestation_ref: String,
}

/// Verdict of the rotation gate for one startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationGate {
    /// Every sub-step attested with a non-empty reference.
    Attested,
    /// Rotation started but some sub-steps are still missing.
    Incomplete,
    /// The file exists but no `rotated_at_utc` has been recorded yet.
    NotYetRotated,
    /// The file is absent (fresh deployment; nothing attested yet).
    Missing,
    /// The file is unreadable, unparsable, or fails a fail-closed bound.
    Malformed,
}

/// One redacted preflight result. Never carries secret material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationCheck {
    pub gate: RotationGate,
    pub detail: String,
}

impl RotationCheck {
    /// True only for a fully attested rotation.
    pub fn is_attested(&self) -> bool {
        self.gate == RotationGate::Attested
    }

    /// Preflight wording: Warn-only by design — the compromised-key case is
    /// already failed closed by `key_hygiene_guard`.
    pub fn status_word(&self) -> &'static str {
        if self.is_attested() {
            "pass"
        } else {
            "warn"
        }
    }
}

/// Parse the attestation file's facts strictly. Unknown top-level keys (for
/// example `status` or `rule`) are ignored; wrong types and unknown
/// `history_purge` values are hard errors.
pub fn parse_facts(raw: &str) -> Result<RotationFacts, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "attestation root must be a JSON object".to_string())?;

    let bool_field = |name: &str| -> Result<bool, String> {
        match object.get(name) {
            Some(serde_json::Value::Bool(flag)) => Ok(*flag),
            Some(_) => Err(format!("{name} must be a JSON boolean")),
            None => Err(format!("missing required field {name}")),
        }
    };
    let funds_transferred = bool_field("funds_transferred")?;
    let authorities_revoked = bool_field("authorities_revoked")?;

    let history_purge = match object.get("history_purge") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(_) => return Err("history_purge must be a string".to_string()),
        None => return Err("missing required field history_purge".to_string()),
    };
    if !ALLOWED_HISTORY_PURGE.contains(&history_purge.as_str()) {
        return Err(format!(
            "unknown history_purge value {history_purge:?}; expected one of {ALLOWED_HISTORY_PURGE:?}"
        ));
    }

    let rotated_at_utc = match object.get("rotated_at_utc") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) if text.trim().is_empty() => None,
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(_) => return Err("rotated_at_utc must be an RFC3339 string or null".to_string()),
    };

    let string_field = |name: &str| -> String {
        match object.get(name) {
            Some(serde_json::Value::String(text)) => text.clone(),
            _ => String::new(),
        }
    };

    Ok(RotationFacts {
        rotated_at_utc,
        funds_transferred,
        authorities_revoked,
        history_purge,
        new_pubkey_base58: string_field("new_pubkey_base58"),
        attestation_ref: string_field("attestation_ref"),
    })
}

/// Evaluate parsed facts against a fixed `now` (seconds resolution).
pub fn evaluate(facts: RotationFacts, now: DateTime<Utc>) -> RotationCheck {
    let Some(rotated_raw) = facts.rotated_at_utc else {
        return RotationCheck {
            gate: RotationGate::NotYetRotated,
            detail: format!(
                "operator rotation not yet attested (no rotated_at_utc in {}); \
                 follow docs/KEY-ROTATION-RUNBOOK.md",
                DEFAULT_ATTESTATION_PATH
            ),
        };
    };

    let rotated = match DateTime::parse_from_rfc3339(&rotated_raw) {
        Ok(parsed) => parsed.with_timezone(&Utc),
        Err(_) => {
            return RotationCheck {
                gate: RotationGate::Malformed,
                detail: format!("rotated_at_utc {rotated_raw:?} is not RFC3339"),
            };
        }
    };

    // Fail-closed bound #1: no future rotation beyond the skew tolerance.
    if rotated.timestamp() > now.timestamp() + FUTURE_SKEW_TOLERANCE_SECS {
        return RotationCheck {
            gate: RotationGate::Malformed,
            detail: format!(
                "rotated_at_utc {rotated_raw:?} is in the future beyond the {}s skew tolerance",
                FUTURE_SKEW_TOLERANCE_SECS
            ),
        };
    }

    // Fail-closed bound #2: a rotation cannot predate the leak confirmation.
    let leak_confirmed = DateTime::parse_from_rfc3339(LEAK_CONFIRMED_UTC)
        .expect("static LEAK_CONFIRMED_UTC must parse")
        .with_timezone(&Utc);
    if rotated.timestamp() < leak_confirmed.timestamp() {
        return RotationCheck {
            gate: RotationGate::Malformed,
            detail: format!(
                "rotated_at_utc {rotated_raw:?} predates the leak confirmation {LEAK_CONFIRMED_UTC}"
            ),
        };
    }

    let mut missing: Vec<&'static str> = Vec::new();
    if !facts.funds_transferred {
        missing.push("funds_transferred=false");
    }
    if !facts.authorities_revoked {
        missing.push("authorities_revoked=false");
    }
    if facts.history_purge != "force_pushed_and_support_confirmed" {
        missing.push("history_purge not force_pushed_and_support_confirmed");
    }
    if facts.attestation_ref.trim().is_empty() {
        missing.push("attestation_ref empty (real ticket/signature required)");
    }
    if facts.new_pubkey_base58.trim().is_empty() {
        missing.push("new_pubkey_base58 empty");
    }

    if missing.is_empty() {
        RotationCheck {
            gate: RotationGate::Attested,
            detail: "key rotation fully attested; denylist fingerprints stay in \
                     force for the leaked key forever"
                .to_string(),
        }
    } else {
        RotationCheck {
            gate: RotationGate::Incomplete,
            detail: format!(
                "rotation incomplete: {}; follow docs/KEY-ROTATION-RUNBOOK.md",
                missing.join("; ")
            ),
        }
    }
}

/// Read and evaluate the attestation file. A missing file is `Missing`
/// (Warn-only); other IO errors and bad content are `Malformed`.
pub fn evaluate_file(path: &str, now: DateTime<Utc>) -> RotationCheck {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return RotationCheck {
                gate: RotationGate::Missing,
                detail: format!(
                    "rotation attestation file {path} absent; operator rotation \
                     pending (docs/KEY-ROTATION-RUNBOOK.md)"
                ),
            };
        }
        Err(error) => {
            return RotationCheck {
                gate: RotationGate::Malformed,
                detail: format!("attestation file {path} unreadable: {error}"),
            };
        }
    };
    match parse_facts(&raw) {
        Ok(facts) => evaluate(facts, now),
        Err(reason) => RotationCheck {
            gate: RotationGate::Malformed,
            detail: format!("attestation file {path}: {reason}"),
        },
    }
}

/// Startup hook: read the attestation (path override via
/// `KEY_ROTATION_ATTESTATION_PATH`) and produce the Warn-only check.
pub fn rotation_checks_at_startup() -> Vec<RotationCheck> {
    let path = std::env::var("KEY_ROTATION_ATTESTATION_PATH")
        .unwrap_or_else(|_| DEFAULT_ATTESTATION_PATH.to_string());
    vec![evaluate_file(&path, Utc::now())]
}

/// Real-source contract violations detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationSourceViolation {
    /// The denylist fingerprints disappeared from `key_hygiene_guard`.
    MissingDenylistFingerprint,
    /// The preflight wiring for this gate was removed.
    MissingPreflightWiring,
    /// The `main.rs` startup assert for this contract was removed.
    MissingStartupAssert,
}

impl std::fmt::Display for RotationSourceViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::MissingDenylistFingerprint => "key_hygiene_guard denylist fingerprints missing",
            Self::MissingPreflightWiring => "deployment_preflight rotation wiring missing",
            Self::MissingStartupAssert => "main.rs rotation source assert missing",
        };
        write!(f, "{label}")
    }
}

/// Pin the whole chain as a fail-closed startup assert: the denylist keeps
/// both leaked-key fingerprints, preflight wires the Warn-only rotation gate,
/// and `main.rs` keeps this contract check itself.
pub fn verify_key_rotation_source(
    hygiene_src: &str,
    preflight_src: &str,
    main_src: &str,
) -> Result<(), RotationSourceViolation> {
    let has_pubkey = hygiene_src.contains("8tpPo8PMU4e8VdsScd3Wnb9w3CEVV8uRvYiSitoWNZbp");
    let has_fingerprint =
        hygiene_src.contains("30c27eb74bddb0729db1faeb32dd4c72425d641abe1a79932806795b18ba85da");
    if !(has_pubkey && has_fingerprint && hygiene_src.contains("COMPROMISED_KEYS")) {
        return Err(RotationSourceViolation::MissingDenylistFingerprint);
    }
    if !preflight_src.contains("key_rotation_attestation::rotation_checks_at_startup") {
        return Err(RotationSourceViolation::MissingPreflightWiring);
    }
    if !main_src.contains("key_rotation_attestation::verify_key_rotation_source")
        || !main_src.contains("key rotation attestation contract violated")
    {
        return Err(RotationSourceViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn attestation_repo_path() -> String {
        // `env!("CARGO_MANIFEST_DIR")` is crates/server; the attestation file
        // lives at the repository root, two levels up.
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../evidence/security/key-rotation.json"
        )
        .to_string()
    }

    fn hygiene_src() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ops/key_hygiene_guard.rs"
        ))
        .expect("hygiene guard source present")
    }

    fn preflight_src() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ops/deployment_preflight.rs"
        ))
        .expect("deployment_preflight source present")
    }

    fn main_src() -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
            .expect("main.rs present")
    }

    fn complete_facts(rotated_at: DateTime<Utc>) -> RotationFacts {
        RotationFacts {
            rotated_at_utc: Some(rotated_at.to_rfc3339()),
            funds_transferred: true,
            authorities_revoked: true,
            history_purge: "force_pushed_and_support_confirmed".to_string(),
            new_pubkey_base58: "NewPublicKeyBase58Placeholder11111111111111111".to_string(),
            attestation_ref: "support-ticket-2026-001".to_string(),
        }
    }

    #[test]
    fn shipped_stub_is_not_yet_rotated_and_warn_only() {
        let raw = std::fs::read_to_string(attestation_repo_path()).expect("stub present");
        let facts = parse_facts(&raw).expect("shipped stub parses");
        let check = evaluate(facts, Utc::now());
        assert_eq!(check.gate, RotationGate::NotYetRotated);
        assert!(!check.is_attested());
        assert_eq!(check.status_word(), "warn");
        assert!(check.detail.contains("KEY-ROTATION-RUNBOOK.md"));
    }

    #[test]
    fn complete_attestation_passes() {
        let now = Utc::now();
        let check = evaluate(complete_facts(now - Duration::days(1)), now);
        assert_eq!(check.gate, RotationGate::Attested);
        assert!(check.is_attested());
        assert_eq!(check.status_word(), "pass");
        assert!(check.detail.contains("denylist fingerprints stay in force"));
    }

    #[test]
    fn missing_file_reports_missing() {
        let check = evaluate_file("/nonexistent/key-rotation.json", Utc::now());
        assert_eq!(check.gate, RotationGate::Missing);
        assert!(!check.is_attested());
        assert_eq!(check.status_word(), "warn");
    }

    #[test]
    fn malformed_json_is_malformed() {
        let error = parse_facts("{not json").expect_err("must fail");
        assert!(error.contains("invalid JSON"));
    }

    #[test]
    fn unparsable_rotated_at_is_malformed() {
        let facts = RotationFacts {
            rotated_at_utc: Some("yesterday-ish".to_string()),
            ..complete_facts(Utc::now())
        };
        let check = evaluate(facts, Utc::now());
        assert_eq!(check.gate, RotationGate::Malformed);
        assert!(check.detail.contains("not RFC3339"));
    }

    #[test]
    fn future_attestation_beyond_tolerance_is_malformed() {
        let now = Utc::now();
        let check = evaluate(complete_facts(now + Duration::seconds(6)), now);
        assert_eq!(check.gate, RotationGate::Malformed);
        assert!(check.detail.contains("skew tolerance"));
    }

    #[test]
    fn future_attestation_within_tolerance_is_accepted() {
        let now = Utc::now();
        let check = evaluate(complete_facts(now + Duration::seconds(5)), now);
        assert_eq!(check.gate, RotationGate::Attested);
    }

    #[test]
    fn pre_leak_attestation_is_malformed() {
        let pre_leak = DateTime::parse_from_rfc3339(LEAK_CONFIRMED_UTC)
            .expect("static parse")
            .with_timezone(&Utc)
            - Duration::days(1);
        let check = evaluate(complete_facts(pre_leak), Utc::now());
        assert_eq!(check.gate, RotationGate::Malformed);
        assert!(check.detail.contains("predates the leak confirmation"));
    }

    #[test]
    fn missing_funds_transfer_is_incomplete() {
        let now = Utc::now();
        let mut facts = complete_facts(now - Duration::days(1));
        facts.funds_transferred = false;
        let check = evaluate(facts, now);
        assert_eq!(check.gate, RotationGate::Incomplete);
        assert!(check.detail.contains("funds_transferred=false"));
    }

    #[test]
    fn unrevoked_authorities_are_incomplete() {
        let now = Utc::now();
        let mut facts = complete_facts(now - Duration::days(1));
        facts.authorities_revoked = false;
        let check = evaluate(facts, now);
        assert_eq!(check.gate, RotationGate::Incomplete);
        assert!(check.detail.contains("authorities_revoked=false"));
    }

    #[test]
    fn unconfirmed_history_purge_is_incomplete() {
        let now = Utc::now();
        let mut facts = complete_facts(now - Duration::days(1));
        facts.history_purge = "force_pushed".to_string();
        let check = evaluate(facts, now);
        assert_eq!(check.gate, RotationGate::Incomplete);
        assert!(check
            .detail
            .contains("history_purge not force_pushed_and_support_confirmed"));
    }

    #[test]
    fn empty_attestation_ref_is_incomplete() {
        let now = Utc::now();
        let mut facts = complete_facts(now - Duration::days(1));
        facts.attestation_ref = "  ".to_string();
        let check = evaluate(facts, now);
        assert_eq!(check.gate, RotationGate::Incomplete);
        assert!(check.detail.contains("attestation_ref empty"));
    }

    #[test]
    fn boolean_type_error_is_parse_failure() {
        let error = parse_facts(
            r#"{"funds_transferred":"true","authorities_revoked":true,"history_purge":"not_started"}"#,
        )
        .expect_err("string boolean must fail");
        assert!(error.contains("must be a JSON boolean"));
    }

    #[test]
    fn unknown_history_purge_is_parse_failure() {
        let error = parse_facts(
            r#"{"funds_transferred":true,"authorities_revoked":true,"history_purge":"deleted_i_think"}"#,
        )
        .expect_err("unknown value must fail");
        assert!(error.contains("unknown history_purge value"));
    }

    #[test]
    fn real_source_contract_holds_on_current_tree() {
        verify_key_rotation_source(&hygiene_src(), &preflight_src(), &main_src())
            .expect("rotation source contract must hold");
    }

    #[test]
    fn tampered_preflight_source_fails() {
        let tampered = preflight_src().replace(
            "key_rotation_attestation::rotation_checks_at_startup",
            "removed_for_test",
        );
        assert_eq!(
            verify_key_rotation_source(&hygiene_src(), &tampered, &main_src()),
            Err(RotationSourceViolation::MissingPreflightWiring)
        );
    }

    #[test]
    fn tampered_main_source_fails() {
        let tampered = main_src().replace(
            "key rotation attestation contract violated",
            "other message",
        );
        assert_eq!(
            verify_key_rotation_source(&hygiene_src(), &preflight_src(), &tampered),
            Err(RotationSourceViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn tampered_hygiene_source_fails() {
        let tampered = hygiene_src().replace("8tpPo8PMU4e8VdsScd3Wnb9w3CEVV8uRvYiSitoWNZbp", "x");
        assert_eq!(
            verify_key_rotation_source(&tampered, &preflight_src(), &main_src()),
            Err(RotationSourceViolation::MissingDenylistFingerprint)
        );
    }
}

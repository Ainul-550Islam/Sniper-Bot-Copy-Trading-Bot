//! Legal-transfer readiness gate (C1 hardening, runtime mirror).
//!
//! The price gate `C1_legal_transfer_ready` previously flipped to VERIFIED as
//! soon as *any* string was typed into `legal/LICENSOR.txt` and the coarse
//! placeholder regex stopped matching — half-filled or reverted legal states
//! were invisible. `scripts/verify-legal-transfer.py` now machine-checks the
//! whole state: identity + zero unresolved template markers in the
//! transfer-defining documents + a schema-valid execution attestation whose
//! `licensor_name` matches `LICENSOR_NAME` character-for-character (see
//! `legal/OWNER-FILL-CHECKLIST.md`). This module is the fail-closed runtime
//! counterpart: at every startup the same documents and attestation are
//! re-measured (Warn-only — an unexecuted sale is the truthful state until
//! the owner executes one), and a `main.rs` startup assert pins the Python
//! verifier's hardening plus this wiring so neither half can silently vanish.
//!
//! Honesty rules mirrored here:
//!
//! * the tracked `LICENSE` deliberately says "The Licensor"; the name lives
//!   exactly once in `legal/LICENSOR.txt` — nothing here invents a name;
//! * per-deal placeholders in the Bill of Sale are resolved by counsel in the
//!   executed copy, not by editing templates to look "clean";
//! * an attestation dated in the future beyond
//!   [`FUTURE_DATE_TOLERANCE_SECS`], or with a `licensor_name` that does not
//!   match `LICENSOR_NAME`, is [`LegalGate::Malformed`], never [`LegalGate::Ready`].

use std::fs;

use chrono::{DateTime, Utc};
use serde_json::Value;

/// Repository-root-relative legal documents (override via `LEGAL_DOCS_ROOT`).
pub const DEFAULT_LEGAL_ROOT: &str = ".";

pub const LICENSOR_FILE: &str = "legal/LICENSOR.txt";
pub const LICENSE_FILE: &str = "LICENSE";
pub const BILL_OF_SALE_FILE: &str = "legal/SOURCE-CODE-BILL-OF-SALE.md";
pub const ASSIGNMENT_FILE: &str = "legal/IP-ASSIGNMENT-TEMPLATE.md";
pub const ATTESTATION_FILE: &str = "evidence/legal/ip-transfer-execution.json";

/// An executed transfer may be dated "today"; beyond this skew it is rejected.
pub const FUTURE_DATE_TOLERANCE_SECS: i64 = 86_400;

/// Case-insensitive unresolved-template marker prefixes, mirroring the
/// Python verifier's `RE_UNRESOLVED` vocabulary.
pub const MARKER_PREFIXES: [&str; 3] = [
    "[placeholder",
    "[amount + currency",
    "[governing law / forum",
];

/// Allowed transfer models, mirroring `ALLOWED_MODELS`.
pub const ALLOWED_MODELS: [&str; 2] = ["license", "assignment"];

/// Parse `LICENSOR.txt` into the declared legal name. Errors mirror the
/// Python verifier's reasons so both gates report identically.
pub fn parse_licensor_name(raw: &str) -> Result<String, String> {
    let mut name: Option<String> = None;
    for line in raw.lines() {
        let stripped = line.trim();
        if stripped.starts_with("LICENSOR_NAME=") {
            name = Some(
                stripped
                    .split_once('=')
                    .expect("prefix checked")
                    .1
                    .trim()
                    .to_string(),
            );
        }
    }
    let name = name.ok_or_else(|| format!("{LICENSOR_FILE} has no LICENSOR_NAME= line"))?;
    if name.is_empty() {
        return Err(
            "LICENSOR_NAME is empty — the copyright holder's legal name must be set by the owner (legal/OWNER-FILL-CHECKLIST.md)"
                .to_string(),
        );
    }
    let lower = name.to_ascii_lowercase();
    const MARKERS: [&str; 6] = [
        "empty",
        "tbd",
        "fixme",
        "replace_me",
        "placeholder",
        "your name",
    ];
    if MARKERS.iter().any(|marker| lower.contains(marker)) || lower.contains('<') {
        return Err(format!(
            "LICENSOR_NAME {name:?} looks like a template marker, not a legal name"
        ));
    }
    Ok(name)
}

/// Enumerate unresolved template markers as `(line, marker)` pairs.
pub fn scan_unresolved_markers(raw: &str) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    let lower = raw.to_ascii_lowercase();
    for prefix in MARKER_PREFIXES {
        let mut from = 0;
        while let Some(found) = lower[from..].find(prefix) {
            let start = from + found;
            let end = lower[start..]
                .find(']')
                .map(|close| start + close)
                .unwrap_or(lower.len().saturating_sub(1));
            let line = lower[..start].bytes().filter(|byte| *byte == b'\n').count() + 1;
            let marker: String = raw[start..=end].chars().take(80).collect();
            hits.push((line, marker));
            from = end + 1;
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

/// An executed-transfer record as submitted by the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferAttestation {
    pub transfer_executed: bool,
    pub model: String,
    pub bill_of_sale_no: String,
    pub effective_date_utc: String,
    pub signed_by_licensor: bool,
    pub signed_by_buyer: bool,
    pub counsel_reviewed: bool,
    pub licensor_name: String,
    pub transfer_ref: String,
}

/// Parse and validate the attestation JSON. Errors mirror the Python
/// verifier's rejection reasons.
pub fn parse_attestation(raw: &str, now: DateTime<Utc>) -> Result<TransferAttestation, String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|error| format!("{ATTESTATION_FILE}: not valid JSON ({error})"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("{ATTESTATION_FILE}: root must be a JSON object"))?;

    let bool_field = |key: &str| -> Result<bool, String> {
        match object.get(key) {
            Some(Value::Bool(flag)) => Ok(*flag),
            _ => Err(format!("{ATTESTATION_FILE}: {key} must be a boolean")),
        }
    };
    let transfer_executed = bool_field("transfer_executed")?;
    let signed_by_licensor = bool_field("signed_by_licensor")?;
    let signed_by_buyer = bool_field("signed_by_buyer")?;
    let counsel_reviewed = bool_field("counsel_reviewed")?;

    let model = match object.get("model") {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    if !ALLOWED_MODELS.contains(&model.as_str()) {
        return Err(format!(
            "{ATTESTATION_FILE}: model must be one of {ALLOWED_MODELS:?} (counsel must strike the other option in the Bill of Sale)"
        ));
    }

    let string_field = |key: &str| -> Result<String, String> {
        match object.get(key) {
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
            _ => Err(format!(
                "{ATTESTATION_FILE}: {key} must be a non-empty real reference"
            )),
        }
    };
    let bill_of_sale_no = string_field("bill_of_sale_no")?;
    let licensor_name = string_field("licensor_name")?;
    let transfer_ref = string_field("transfer_ref")?;

    let effective_raw = match object.get("effective_date_utc") {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    let effective = DateTime::parse_from_rfc3339(&effective_raw)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|_| format!("{ATTESTATION_FILE}: effective_date_utc must be RFC3339"))?;
    if effective.timestamp() > now.timestamp() + FUTURE_DATE_TOLERANCE_SECS {
        return Err(format!(
            "{ATTESTATION_FILE}: effective_date_utc is in the future — cannot be executed"
        ));
    }

    if !transfer_executed {
        return Err(format!(
            "{ATTESTATION_FILE}: transfer_executed=false — transfer not executed"
        ));
    }
    if !signed_by_licensor {
        return Err(format!(
            "{ATTESTATION_FILE}: signed_by_licensor=false — transfer not executed"
        ));
    }
    if !signed_by_buyer {
        return Err(format!(
            "{ATTESTATION_FILE}: signed_by_buyer=false — transfer not executed"
        ));
    }
    if !counsel_reviewed {
        return Err(format!(
            "{ATTESTATION_FILE}: counsel_reviewed=false — transfer not executed"
        ));
    }

    Ok(TransferAttestation {
        transfer_executed,
        model,
        bill_of_sale_no,
        effective_date_utc: effective_raw,
        signed_by_licensor,
        signed_by_buyer,
        counsel_reviewed,
        licensor_name,
        transfer_ref,
    })
}

/// Verdict of the startup legal-readiness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegalGate {
    /// Identity set, transfer-defining docs clean, attestation valid.
    Ready,
    /// The truthful pre-sale state; `reasons` enumerate every pending item.
    Pending,
    /// Present but unreadable/unparsable/inconsistent (never becomes Ready).
    Malformed,
}

/// Startup check result with the concrete pending/rejection reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegalGateCheck {
    pub gate: LegalGate,
    pub reasons: Vec<String>,
    pub licensor_name_declared: Option<String>,
}

impl LegalGateCheck {
    /// True only for a fully measured, executed, consistent transfer.
    pub fn is_ready(&self) -> bool {
        self.gate == LegalGate::Ready
    }

    /// Preflight wording: Warn-only by design — an unexecuted sale is honest;
    /// it must not block paper-mode startup.
    pub fn status_word(&self) -> &'static str {
        if self.is_ready() {
            "pass"
        } else {
            "warn"
        }
    }
}

fn read_or_note(root: &str, rel: &str, reasons: &mut Vec<String>) -> Option<String> {
    let path = format!("{root}/{rel}");
    match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            reasons.push(format!("{rel} is missing"));
            None
        }
        Err(error) => {
            reasons.push(format!("{rel} unreadable: {error}"));
            None
        }
    }
}

/// Evaluate the legal documents and attestation under `root` at `now`.
pub fn evaluate(root: &str, now: DateTime<Utc>) -> LegalGateCheck {
    let mut reasons: Vec<String> = Vec::new();

    let licensor = read_or_note(root, LICENSOR_FILE, &mut reasons);
    let declared = match licensor.as_deref().map(parse_licensor_name) {
        Some(Ok(name)) => Some(name),
        Some(Err(problem)) => {
            reasons.push(problem);
            None
        }
        None => None,
    };

    for rel in [LICENSE_FILE, BILL_OF_SALE_FILE, ASSIGNMENT_FILE] {
        if let Some(text) = read_or_note(root, rel, &mut reasons) {
            let hits = scan_unresolved_markers(&text);
            if !hits.is_empty() {
                let lines: Vec<String> = hits.iter().map(|(line, _)| line.to_string()).collect();
                reasons.push(format!(
                    "{rel}: {} unresolved template marker(s) at lines {} — counsel must resolve before signature",
                    hits.len(),
                    lines.join(", ")
                ));
            }
        }
    }

    match fs::read_to_string(format!("{root}/{ATTESTATION_FILE}")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            reasons.push(format!(
                "{ATTESTATION_FILE} is absent — executed transfer not recorded"
            ));
        }
        Err(error) => reasons.push(format!("{ATTESTATION_FILE} unreadable: {error}")),
        Ok(raw) => match parse_attestation(&raw, now) {
            Err(problem) => reasons.push(problem),
            Ok(attestation) => {
                if let Some(declared) = &declared {
                    if attestation.licensor_name.trim() != *declared {
                        reasons.push(format!(
                            "{ATTESTATION_FILE}: licensor_name {:?} does not match LICENSOR_NAME {declared:?}",
                            attestation.licensor_name
                        ));
                    }
                }
            }
        },
    }

    if reasons.is_empty() {
        LegalGateCheck {
            gate: LegalGate::Ready,
            reasons: Vec::new(),
            licensor_name_declared: declared,
        }
    } else {
        LegalGateCheck {
            gate: LegalGate::Pending,
            reasons,
            licensor_name_declared: declared,
        }
    }
}

/// Startup hook: read the legal tree (root override via `LEGAL_DOCS_ROOT`).
pub fn legal_checks_at_startup() -> Vec<LegalGateCheck> {
    let root = std::env::var("LEGAL_DOCS_ROOT").unwrap_or_else(|_| DEFAULT_LEGAL_ROOT.to_string());
    vec![evaluate(&root, Utc::now())]
}

/// Real-source contract violations detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegalSourceViolation {
    /// The Python legal verifier disappeared or lost its measured checks.
    VerifierNotPresent,
    /// The preflight wiring for this gate was removed.
    MissingPreflightWiring,
    /// The `main.rs` startup assert for this contract was removed.
    MissingStartupAssert,
}

impl std::fmt::Display for LegalSourceViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::VerifierNotPresent => "verify-legal-transfer.py missing or unmeasured",
            Self::MissingPreflightWiring => "deployment_preflight legal wiring missing",
            Self::MissingStartupAssert => "main.rs legal transfer assert missing",
        };
        write!(f, "{label}")
    }
}

/// Pin the whole chain as a fail-closed startup assert: the Python verifier
/// measures identity + markers + attestation, the preflight wires the
/// Warn-only gate, and `main.rs` keeps this contract check itself.
pub fn verify_legal_transfer_source(
    verifier_src: &str,
    preflight_src: &str,
    main_src: &str,
) -> Result<(), LegalSourceViolation> {
    let verifier_measured = verifier_src.contains("def evaluate(root")
        && verifier_src.contains("validate_attestation")
        && verifier_src.contains("LICENSOR_NAME");
    if !verifier_measured {
        return Err(LegalSourceViolation::VerifierNotPresent);
    }
    if !preflight_src.contains("legal_transfer_gate::legal_checks_at_startup") {
        return Err(LegalSourceViolation::MissingPreflightWiring);
    }
    if !main_src.contains("legal_transfer_gate::verify_legal_transfer_source")
        || !main_src.contains("legal transfer contract violated")
    {
        return Err(LegalSourceViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn verifier_src() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/verify-legal-transfer.py"
        ))
        .expect("legal verifier present")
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

    fn checklist_present() {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../legal/OWNER-FILL-CHECKLIST.md"
        ))
        .expect("owner fill checklist present");
    }

    #[test]
    fn licensor_name_parses_and_rejects_markers() {
        assert_eq!(
            parse_licensor_name("# c\nLICENSOR_NAME=Jane Q. Doe\n").expect("ok"),
            "Jane Q. Doe"
        );
        let empty = parse_licensor_name("LICENSOR_NAME=\n").expect_err("empty must fail");
        assert!(empty.contains("LICENSOR_NAME is empty"));
        let marker = parse_licensor_name("LICENSOR_NAME=[PLACEHOLDER]\n").expect_err("marker");
        assert!(marker.contains("template marker"));
        let missing = parse_licensor_name("# only comments\n").expect_err("missing");
        assert!(missing.contains("no LICENSOR_NAME= line"));
    }

    #[test]
    fn marker_scan_reports_lines_and_dedups() {
        let raw = "a\n[PLACEHOLDERS] and [AMOUNT + CURRENCY]\n[GOVERNING LAW / FORUM] end";
        let hits = scan_unresolved_markers(raw);
        let lines: Vec<usize> = hits.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, vec![2, 2, 3], "{hits:?}");
        assert!(scan_unresolved_markers("clean [x] [1] text").is_empty());
    }

    fn valid_attestation(now: DateTime<Utc>) -> String {
        format!(
            r#"{{
  "transfer_executed": true,
  "model": "assignment",
  "bill_of_sale_no": "BOS-2027-001",
  "effective_date_utc": "{}",
  "signed_by_licensor": true,
  "signed_by_buyer": true,
  "counsel_reviewed": true,
  "licensor_name": "Jane Q. Doe",
  "transfer_ref": "escrow receipt ER-2027-77"
}}"#,
            (now - Duration::days(1)).to_rfc3339()
        )
    }

    #[test]
    fn valid_attestation_parses() {
        let now = Utc::now();
        let attestation = parse_attestation(&valid_attestation(now), now).expect("ok");
        assert_eq!(attestation.model, "assignment");
        assert_eq!(attestation.licensor_name, "Jane Q. Doe");
        assert!(attestation.transfer_executed);
    }

    #[test]
    fn unexecuted_attestation_is_rejected() {
        let now = Utc::now();
        let raw = valid_attestation(now).replace(
            "\"transfer_executed\": true",
            "\"transfer_executed\": false",
        );
        let error = parse_attestation(&raw, now).expect_err("must fail");
        assert!(error.contains("transfer_executed=false"));
    }

    #[test]
    fn future_effective_date_is_rejected() {
        let now = Utc::now();
        let raw = valid_attestation(now).replace(
            &(now - Duration::days(1)).to_rfc3339(),
            &(now + Duration::days(30)).to_rfc3339(),
        );
        let error = parse_attestation(&raw, now).expect_err("must fail");
        assert!(error.contains("in the future"));
    }

    #[test]
    fn unknown_model_is_rejected() {
        let now = Utc::now();
        let raw = valid_attestation(now).replace("\"assignment\"", "\"handshake\"");
        let error = parse_attestation(&raw, now).expect_err("must fail");
        assert!(error.contains("model must be one of"));
    }

    #[test]
    fn bad_rfc3339_is_rejected() {
        let now = Utc::now();
        let raw =
            valid_attestation(now).replace(&(now - Duration::days(1)).to_rfc3339(), "tomorrow");
        let error = parse_attestation(&raw, now).expect_err("must fail");
        assert!(error.contains("must be RFC3339"));
    }

    #[test]
    fn empty_reference_is_rejected() {
        let now = Utc::now();
        let raw = valid_attestation(now).replace("escrow receipt ER-2027-77", "  ");
        let error = parse_attestation(&raw, now).expect_err("must fail");
        assert!(error.contains("transfer_ref"));
    }

    #[test]
    fn shipped_tree_is_pending_with_enumerated_reasons() {
        checklist_present();
        let check = evaluate(&format!("{}/../..", env!("CARGO_MANIFEST_DIR")), Utc::now());
        assert_eq!(check.gate, LegalGate::Pending);
        assert!(!check.is_ready());
        assert_eq!(check.status_word(), "warn");
        assert!(check.licensor_name_declared.is_none());
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains("LICENSOR_NAME is empty")));
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains("unresolved template marker")));
        // The shipped stub declares model "unselected", which parse_attestation
        // rejects before the execution booleans are even reached — assert the
        // attestation contributes its rejection reason.
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains(ATTESTATION_FILE)
                && reason.contains("model must be one of")));
    }

    #[test]
    fn synthetic_ready_tree_passes() {
        let root = std::env::temp_dir().join(format!("legal-gate-ready-{}", std::process::id()));
        std::fs::create_dir_all(root.join("legal")).expect("mkdir");
        std::fs::create_dir_all(root.join("evidence/legal")).expect("mkdir");
        std::fs::write(root.join(LICENSOR_FILE), "LICENSOR_NAME=Jane Q. Doe\n").expect("write");
        std::fs::write(
            root.join(LICENSE_FILE),
            "PROPRIETARY LICENSE. All rights reserved.\n",
        )
        .expect("write");
        std::fs::write(
            root.join(BILL_OF_SALE_FILE),
            "final executed copy, no brackets left\n",
        )
        .expect("write");
        std::fs::write(root.join(ASSIGNMENT_FILE), "executed assignment copy\n").expect("write");
        std::fs::write(root.join(ATTESTATION_FILE), valid_attestation(Utc::now())).expect("write");
        let check = evaluate(root.to_str().expect("utf8"), Utc::now());
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(check.gate, LegalGate::Ready, "{:?}'", check.reasons);
        assert!(check.is_ready());
        assert_eq!(check.status_word(), "pass");
        assert_eq!(check.licensor_name_declared.as_deref(), Some("Jane Q. Doe"));
    }

    #[test]
    fn licensor_name_mismatch_between_files_is_pending() {
        let root = std::env::temp_dir().join(format!("legal-gate-mismatch-{}", std::process::id()));
        std::fs::create_dir_all(root.join("legal")).expect("mkdir");
        std::fs::create_dir_all(root.join("evidence/legal")).expect("mkdir");
        std::fs::write(root.join(LICENSOR_FILE), "LICENSOR_NAME=Jane Q. Doe\n").expect("write");
        std::fs::write(root.join(LICENSE_FILE), "clean\n").expect("write");
        std::fs::write(root.join(BILL_OF_SALE_FILE), "clean\n").expect("write");
        std::fs::write(root.join(ASSIGNMENT_FILE), "clean\n").expect("write");
        let attestation = valid_attestation(Utc::now()).replace("Jane Q. Doe", "Someone Else");
        std::fs::write(root.join(ATTESTATION_FILE), attestation).expect("write");
        let check = evaluate(root.to_str().expect("utf8"), Utc::now());
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(check.gate, LegalGate::Pending);
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains("does not match LICENSOR_NAME")));
    }

    #[test]
    fn real_source_contract_holds_on_current_tree() {
        verify_legal_transfer_source(&verifier_src(), &preflight_src(), &main_src())
            .expect("legal transfer source contract must hold");
    }

    #[test]
    fn tampered_verifier_source_fails() {
        let tampered = verifier_src().replace("def evaluate(root", "def removed(root");
        assert_eq!(
            verify_legal_transfer_source(&tampered, &preflight_src(), &main_src()),
            Err(LegalSourceViolation::VerifierNotPresent)
        );
    }

    #[test]
    fn tampered_preflight_source_fails() {
        let tampered = preflight_src().replace(
            "legal_transfer_gate::legal_checks_at_startup",
            "removed_for_test",
        );
        assert_eq!(
            verify_legal_transfer_source(&verifier_src(), &tampered, &main_src()),
            Err(LegalSourceViolation::MissingPreflightWiring)
        );
    }

    #[test]
    fn tampered_main_source_fails() {
        let tampered = main_src().replace("legal transfer contract violated", "other message");
        assert_eq!(
            verify_legal_transfer_source(&verifier_src(), &preflight_src(), &tampered),
            Err(LegalSourceViolation::MissingStartupAssert)
        );
    }
}

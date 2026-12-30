//! Live-validation evidence integrity gate (B1 hardening, runtime mirror).
//!
//! `scripts/verify-price-evidence.py` historically counted ANY `PASSED` JSON
//! under `evidence/live/` as green — a fabricated or self-attested funded
//! record was invisible to `B1_live_funded_trading_proof`. The Python verifier
//! now enforces integrity (hardened 2026-12-22): a `PASSED` record is only
//! honoured with a non-empty `attestation_ref` (a real transaction signature or
//! provider reference id) OR — for explicitly self-attesting read-only probes
//! (`self_attesting: true`) — a non-empty `endpoint_ref`; the self-attesting
//! escape never applies to [`FUNDED_PROOF_IDS`], whose proof must be a real
//! transaction signature. Unparsable JSON, a `validation_id` that does not
//! match the filename, an RFC3339-invalid or future-dated `timestamp`, or a
//! `PASSED` without any reference, all land in the `INCONSISTENT` bucket.
//!
//! This module is the fail-closed runtime counterpart: at every startup the
//! same records are re-measured (Warn-only — an unexecuted live run is the
//! truthful state until the operator runs one), and a `main.rs` startup assert
//! pins the Python verifier's hardening plus this wiring so neither half can
//! silently vanish. `LiveGate::Inconsistent` never becomes `Ready`, no matter
//! how many `PASSED` flags a file claims.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

/// Repository-root-relative live evidence (override via `LIVE_EVIDENCE_ROOT`).
pub const DEFAULT_LIVE_ROOT: &str = ".";

/// Directory holding the live evidence records, relative to the root.
pub const LIVE_DIR: &str = "evidence/live";

/// A record dated "today" is fine; beyond this skew it is rejected.
pub const FUTURE_DATE_TOLERANCE_SECS: i64 = 86_400;

/// Funded-proof validation ids. For these ids `self_attesting` provides no
/// proof — only a non-empty `attestation_ref` (transaction signature) does.
/// Mirrors `FUNDED_PROOF_IDS` in `scripts/verify-price-evidence.py`.
pub const FUNDED_PROOF_IDS: [&str; 5] = [
    "solana_funded_preflight",
    "pumpfun_buy_sell_roundtrip",
    "pumpswap_buy_sell_roundtrip",
    "polymarket_order_roundtrip",
    "latency_report",
];

/// A parsed live-evidence record with its integrity problems enumerated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRecord {
    pub validation_id: String,
    pub status: String,
    pub timestamp: String,
    pub attestation_ref: String,
    pub endpoint_ref: String,
    pub self_attesting: bool,
    pub problems: Vec<String>,
}

impl LiveRecord {
    fn unparsable(file_stem: &str, reason: String) -> Self {
        Self {
            validation_id: file_stem.to_string(),
            status: "UNPARSEABLE".to_string(),
            timestamp: String::new(),
            attestation_ref: String::new(),
            endpoint_ref: String::new(),
            self_attesting: false,
            problems: vec![reason],
        }
    }

    /// True when every integrity check passed for this record.
    pub fn is_consistent(&self) -> bool {
        self.problems.is_empty()
    }

    /// True only for a `PASSED` record with acceptable proof and no problems.
    pub fn is_proven_passed(&self) -> bool {
        self.status == "PASSED" && self.is_consistent()
    }
}

fn string_field(object: &serde_json::Map<String, Value>, key: &str) -> String {
    match object.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        _ => String::new(),
    }
}

/// Parse and integrity-check one `evidence/live/*.json` record.
///
/// Never panics: any structural failure lands in `problems` and the caller
/// treats the whole record as `INCONSISTENT`.
pub fn parse_live_record(raw: &str, file_stem: &str, now: DateTime<Utc>) -> LiveRecord {
    let value: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => return LiveRecord::unparsable(file_stem, "unparsable JSON".to_string()),
    };
    let object = match value.as_object() {
        Some(object) => object,
        None => return LiveRecord::unparsable(file_stem, "root must be a JSON object".to_string()),
    };

    let validation_id = string_field(object, "validation_id");
    let status = string_field(object, "status");
    let timestamp = string_field(object, "timestamp");
    let attestation_ref = string_field(object, "attestation_ref");
    let endpoint_ref = string_field(object, "endpoint_ref");
    let self_attesting = matches!(object.get("self_attesting"), Some(Value::Bool(flag)) if *flag);

    let mut problems: Vec<String> = Vec::new();

    if validation_id.is_empty() {
        problems.push("validation_id missing or empty".to_string());
    } else if validation_id != file_stem {
        problems.push("validation_id does not match filename".to_string());
    }
    if status.is_empty() {
        problems.push("status missing or empty".to_string());
    }

    match DateTime::parse_from_rfc3339(&timestamp) {
        Ok(parsed) => {
            if parsed.timestamp() > now.timestamp() + FUTURE_DATE_TOLERANCE_SECS {
                problems.push("timestamp is in the future".to_string());
            }
        }
        Err(_) => problems.push("timestamp is not RFC3339".to_string()),
    }

    if status == "PASSED" {
        if !attestation_ref.is_empty() {
            // Strongest proof; valid for every id, funded or not.
        } else if self_attesting
            && !endpoint_ref.is_empty()
            && !FUNDED_PROOF_IDS.contains(&validation_id.as_str())
        {
            // Read-only probe self-attests via its endpoint reference.
        } else {
            problems.push(
                "PASSED without attestation_ref (self_attesting requires endpoint_ref and a non-funded id)"
                    .to_string(),
            );
        }
    }

    let effective_status = if problems.is_empty() {
        status
    } else {
        "INCONSISTENT".to_string()
    };

    LiveRecord {
        validation_id,
        status: effective_status,
        timestamp,
        attestation_ref,
        endpoint_ref,
        self_attesting,
        problems,
    }
}

/// Verdict of the startup live-evidence check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveGate {
    /// At least one funded-proof id PASSED with a real attestation and no
    /// record is inconsistent.
    FundedProofVerified,
    /// The truthful pre-live state; `reasons` enumerate why.
    Pending,
    /// Present but containing fabricated/invalid records (never becomes Ready).
    Inconsistent,
}

/// Startup check result with the concrete pending/rejection reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveValidationCheck {
    pub gate: LiveGate,
    pub reasons: Vec<String>,
    pub funded_attested: usize,
    pub static_passed: usize,
    pub not_run: usize,
    pub failed: usize,
    pub inconsistent: usize,
    pub total: usize,
}

impl LiveValidationCheck {
    /// True only when a funded live proof with a real attestation exists and
    /// no record is inconsistent.
    pub fn is_proven(&self) -> bool {
        self.gate == LiveGate::FundedProofVerified
    }

    /// Preflight wording: Warn-only by design — an unexecuted live run is
    /// honest; it must not block paper-mode startup.
    pub fn status_word(&self) -> &'static str {
        if self.is_proven() {
            "pass"
        } else {
            "warn"
        }
    }
}

fn live_dir_under(root: &Path) -> PathBuf {
    root.join(LIVE_DIR)
}

fn sorted_json_files(dir: &Path) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(entries) => {
            let mut files: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect();
            files.sort();
            files
        }
        Err(_) => Vec::new(),
    }
}

/// Evaluate the live evidence tree under `root` at `now`.
pub fn evaluate(root: &str, now: DateTime<Utc>) -> LiveValidationCheck {
    let dir = live_dir_under(Path::new(root));
    let mut reasons: Vec<String> = Vec::new();
    let files = sorted_json_files(&dir);

    if !dir.is_dir() {
        reasons.push(format!(
            "{LIVE_DIR} is absent under {root} — no live validation has been recorded"
        ));
    } else if files.is_empty() {
        reasons.push(format!(
            "{LIVE_DIR} contains no JSON records under {root} — no live validation has been recorded"
        ));
    }

    let mut funded_attested = 0usize;
    let mut static_passed = 0usize;
    let mut not_run = 0usize;
    let mut failed = 0usize;
    let mut inconsistent = 0usize;

    for path in &files {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let record = match fs::read_to_string(path) {
            Ok(raw) => parse_live_record(&raw, &stem, now),
            Err(error) => LiveRecord::unparsable(&stem, format!("unreadable: {error}")),
        };

        if !record.is_consistent() {
            inconsistent += 1;
            reasons.push(format!(
                "{LIVE_DIR}/{}: {}",
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                record.problems.join("; ")
            ));
            continue;
        }

        match record.status.as_str() {
            "PASSED" => {
                if FUNDED_PROOF_IDS.contains(&record.validation_id.as_str()) {
                    funded_attested += 1;
                } else {
                    static_passed += 1;
                }
            }
            "NOT_RUN" => not_run += 1,
            "FAILED" => failed += 1,
            _ => {}
        }
    }

    if funded_attested == 0 {
        reasons.push(
            "no funded live proof PASSED with a real attestation_ref has been recorded (docs/LIVE-VALIDATION.md)"
                .to_string(),
        );
    }

    let gate = if inconsistent > 0 {
        LiveGate::Inconsistent
    } else if funded_attested >= 1 {
        LiveGate::FundedProofVerified
    } else {
        LiveGate::Pending
    };

    LiveValidationCheck {
        gate,
        reasons,
        funded_attested,
        static_passed,
        not_run,
        failed,
        inconsistent,
        total: files.len(),
    }
}

/// Startup hook: read the live evidence tree (root override via `LIVE_EVIDENCE_ROOT`).
pub fn live_checks_at_startup() -> Vec<LiveValidationCheck> {
    let root =
        std::env::var("LIVE_EVIDENCE_ROOT").unwrap_or_else(|_| DEFAULT_LIVE_ROOT.to_string());
    vec![evaluate(&root, Utc::now())]
}

/// Real-source contract violations detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveValidationSourceViolation {
    /// The Python evidence verifier disappeared or lost its integrity checks.
    VerifierNotPresent,
    /// The preflight wiring for this gate was removed.
    MissingPreflightWiring,
    /// The `main.rs` startup assert for this contract was removed.
    MissingStartupAssert,
}

impl std::fmt::Display for LiveValidationSourceViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::VerifierNotPresent => {
                "verify-price-evidence.py missing or unmeasured (evidence_status/FUNDED_PROOF_IDS/INCONSISTENT)"
            }
            Self::MissingPreflightWiring => "deployment_preflight live wiring missing",
            Self::MissingStartupAssert => "main.rs live validation evidence assert missing",
        };
        write!(f, "{label}")
    }
}

/// Pin the whole chain as a fail-closed startup assert: the Python verifier
/// measures record integrity, the preflight wires the Warn-only gate, and
/// `main.rs` keeps this contract check itself.
pub fn verify_live_validation_source(
    verifier_src: &str,
    preflight_src: &str,
    main_src: &str,
) -> Result<(), LiveValidationSourceViolation> {
    let verifier_measured = verifier_src.contains("def evidence_status")
        && verifier_src.contains("FUNDED_PROOF_IDS")
        && verifier_src.contains("INCONSISTENT");
    if !verifier_measured {
        return Err(LiveValidationSourceViolation::VerifierNotPresent);
    }
    if !preflight_src.contains("live_validation_gate::live_checks_at_startup") {
        return Err(LiveValidationSourceViolation::MissingPreflightWiring);
    }
    if !main_src.contains("live_validation_gate::verify_live_validation_source")
        || !main_src.contains("live validation evidence contract violated")
    {
        return Err(LiveValidationSourceViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    fn record_json(validation_id: &str, status: &str) -> String {
        format!(
            r#"{{"validation_id":"{validation_id}","provider":"solana_rpc","environment":"live","timestamp":"{}","status":"{status}","command":"probe","attestation_ref":"","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        )
    }

    fn fixture_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "live-validation-gate-{tag}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        fs::create_dir_all(root.join(LIVE_DIR)).expect("fixture dir");
        root
    }

    fn write_record(root: &Path, name: &str, body: &str) {
        fs::write(root.join(LIVE_DIR).join(name), body).expect("fixture record");
    }

    #[test]
    fn funded_pass_with_attestation_is_consistent() {
        let body = format!(
            r#"{{"validation_id":"latency_report","provider":"solana_rpc","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"5xSigABC123","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        let record = parse_live_record(&body, "latency_report", now());
        assert!(record.is_consistent(), "problems: {:?}", record.problems);
        assert!(record.is_proven_passed());
        assert_eq!(record.status, "PASSED");
    }

    #[test]
    fn funded_pass_without_attestation_is_rejected() {
        let body = record_json("solana_funded_preflight", "PASSED");
        let record = parse_live_record(&body, "solana_funded_preflight", now());
        assert!(!record.is_consistent());
        assert_eq!(record.status, "INCONSISTENT");
        assert!(record
            .problems
            .iter()
            .any(|problem| problem.contains("attestation_ref")));
        assert!(!record.is_proven_passed());
    }

    #[test]
    fn funded_pass_self_attesting_is_still_rejected() {
        let body = format!(
            r#"{{"validation_id":"pumpfun_buy_sell_roundtrip","provider":"pump_fun","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"","self_attesting":true,"endpoint_ref":"RPC_URL=<redacted>","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        let record = parse_live_record(&body, "pumpfun_buy_sell_roundtrip", now());
        assert_eq!(record.status, "INCONSISTENT");
        assert!(!record.is_proven_passed());
    }

    #[test]
    fn static_self_attesting_with_endpoint_ref_is_accepted() {
        let body = format!(
            r#"{{"validation_id":"deployment_smoke","provider":"http","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"","self_attesting":true,"endpoint_ref":"DEPLOYMENT_BASE_URL=<redacted>","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        let record = parse_live_record(&body, "deployment_smoke", now());
        assert!(record.is_consistent(), "problems: {:?}", record.problems);
        assert!(record.is_proven_passed());
    }

    #[test]
    fn static_self_attesting_without_endpoint_ref_is_rejected() {
        let body = format!(
            r#"{{"validation_id":"deployment_smoke","provider":"http","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"","self_attesting":true,"redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        let record = parse_live_record(&body, "deployment_smoke", now());
        assert_eq!(record.status, "INCONSISTENT");
    }

    #[test]
    fn passed_without_any_reference_is_rejected() {
        let body = record_json("protocol_drift_check", "PASSED");
        let record = parse_live_record(&body, "protocol_drift_check", now());
        assert_eq!(record.status, "INCONSISTENT");
    }

    #[test]
    fn validation_id_mismatch_is_rejected() {
        let body = record_json("solana_funded_preflight", "NOT_RUN");
        let record = parse_live_record(&body, "some_other_file", now());
        assert_eq!(record.status, "INCONSISTENT");
        assert!(record
            .problems
            .iter()
            .any(|problem| problem.contains("does not match filename")));
    }

    #[test]
    fn future_timestamp_is_rejected() {
        let future = (Utc::now() + Duration::days(3)).format("%Y-%m-%dT%H:%M:%SZ");
        let body = format!(
            r#"{{"validation_id":"latency_report","provider":"solana_rpc","environment":"live","timestamp":"{future}","status":"NOT_RUN","command":"probe","attestation_ref":"","redacted_metadata":{{}}}}"#
        );
        let record = parse_live_record(&body, "latency_report", now());
        assert_eq!(record.status, "INCONSISTENT");
        assert!(record
            .problems
            .iter()
            .any(|problem| problem.contains("future")));
    }

    #[test]
    fn non_rfc3339_timestamp_is_rejected() {
        let body = r#"{"validation_id":"latency_report","timestamp":"yesterday-ish","status":"NOT_RUN","attestation_ref":""}"#;
        let record = parse_live_record(body, "latency_report", now());
        assert_eq!(record.status, "INCONSISTENT");
        assert!(record
            .problems
            .iter()
            .any(|problem| problem.contains("RFC3339")));
    }

    #[test]
    fn unparsable_json_is_rejected() {
        let record = parse_live_record("{not json", "latency_report", now());
        assert_eq!(record.status, "UNPARSEABLE");
        assert!(!record.is_consistent());
    }

    #[test]
    fn not_run_record_is_consistent() {
        let body = record_json("vault_transit", "NOT_RUN");
        let record = parse_live_record(&body, "vault_transit", now());
        assert!(record.is_consistent(), "problems: {:?}", record.problems);
        assert_eq!(record.status, "NOT_RUN");
        assert!(!record.is_proven_passed());
    }

    #[test]
    fn failed_record_is_consistent_but_unproven() {
        let body = record_json("vault_transit", "FAILED");
        let record = parse_live_record(&body, "vault_transit", now());
        assert!(record.is_consistent());
        assert!(!record.is_proven_passed());
    }

    #[test]
    fn evaluate_on_missing_dir_is_pending_with_reason() {
        let check = evaluate("/definitely/not/a/real/root-xyz-123", now());
        assert_eq!(check.gate, LiveGate::Pending);
        assert_eq!(check.total, 0);
        assert!(check.reasons.iter().any(|reason| reason.contains("absent")));
        assert_eq!(check.status_word(), "warn");
        assert!(!check.is_proven());
    }

    #[test]
    fn shipped_tree_is_pending_and_unattested() {
        // The shipped repository honestly records zero funded live proof.
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let check = evaluate(root, now());
        assert_eq!(check.gate, LiveGate::Pending);
        assert_eq!(check.funded_attested, 0);
        assert_eq!(check.inconsistent, 0);
        assert_eq!(check.not_run, 12);
        assert_eq!(check.static_passed, 1);
        assert_eq!(check.total, 13);
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains("docs/LIVE-VALIDATION.md")));
    }

    #[test]
    fn temp_dir_with_funded_attestation_verifies() {
        let root = fixture_dir("ready");
        let body = format!(
            r#"{{"validation_id":"solana_funded_preflight","provider":"solana_rpc","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"4xRealTxSignatureExample","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        write_record(&root, "solana_funded_preflight.json", &body);
        let check = evaluate(&root.to_string_lossy(), now());
        assert_eq!(check.gate, LiveGate::FundedProofVerified);
        assert!(check.is_proven());
        assert_eq!(check.status_word(), "pass");
        assert_eq!(check.funded_attested, 1);
        assert_eq!(check.inconsistent, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn temp_dir_with_fabricated_record_is_inconsistent() {
        let root = fixture_dir("fabricated");
        write_record(
            &root,
            "pumpswap_buy_sell_roundtrip.json",
            &record_json("pumpswap_buy_sell_roundtrip", "PASSED"),
        );
        let check = evaluate(&root.to_string_lossy(), now());
        assert_eq!(check.gate, LiveGate::Inconsistent);
        assert!(!check.is_proven());
        assert_eq!(check.status_word(), "warn");
        assert_eq!(check.inconsistent, 1);
        assert!(check
            .reasons
            .iter()
            .any(|reason| reason.contains("attestation_ref")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn funded_attested_but_inconsistent_elsewhere_never_verifies() {
        let root = fixture_dir("mixed");
        let ready = format!(
            r#"{{"validation_id":"latency_report","provider":"solana_rpc","environment":"live","timestamp":"{}","status":"PASSED","command":"probe","attestation_ref":"4xRealTxSignatureExample","redacted_metadata":{{}}}}"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        write_record(&root, "latency_report.json", &ready);
        write_record(
            &root,
            "vault_transit.json",
            &record_json("vault_transit", "PASSED"),
        );
        let check = evaluate(&root.to_string_lossy(), now());
        assert_eq!(check.gate, LiveGate::Inconsistent);
        assert!(!check.is_proven());
        assert_eq!(check.funded_attested, 1);
        assert_eq!(check.inconsistent, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn source_contract_pins_all_three_sides() {
        let verifier = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/verify-price-evidence.py"
        ))
        .expect("verifier present");
        let preflight = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ops/deployment_preflight.rs"
        ))
        .expect("preflight present");
        let main_src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
            .expect("main.rs present");
        verify_live_validation_source(&verifier, &preflight, &main_src)
            .expect("shipped wiring must satisfy the contract");
        assert_eq!(
            verify_live_validation_source("def evidence_status(:", &preflight, &main_src),
            Err(LiveValidationSourceViolation::VerifierNotPresent)
        );
        assert_eq!(
            verify_live_validation_source(&verifier, "// nothing", &main_src),
            Err(LiveValidationSourceViolation::MissingPreflightWiring)
        );
        assert_eq!(
            verify_live_validation_source(&verifier, &preflight, "// nothing"),
            Err(LiveValidationSourceViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violation_display_and_status_word_are_stable() {
        assert_eq!(
            LiveValidationSourceViolation::MissingStartupAssert.to_string(),
            "main.rs live validation evidence assert missing"
        );
        let pending = LiveValidationCheck {
            gate: LiveGate::Pending,
            reasons: vec!["x".into()],
            funded_attested: 0,
            static_passed: 0,
            not_run: 0,
            failed: 0,
            inconsistent: 0,
            total: 0,
        };
        assert_eq!(pending.status_word(), "warn");
        assert!(!pending.is_proven());
        let verified = LiveValidationCheck {
            gate: LiveGate::FundedProofVerified,
            ..pending
        };
        assert_eq!(verified.status_word(), "pass");
        assert!(verified.is_proven());
    }
}

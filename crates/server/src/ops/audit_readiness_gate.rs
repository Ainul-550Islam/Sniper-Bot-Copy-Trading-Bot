//! Independent-audit readiness gate (B3 hardening, runtime mirror).
//!
//! The price verifier previously treated *any* file under `docs/audits/` as a
//! VERIFIED independent audit. A template or marketing note could therefore
//! flip the gate without an auditor ever being engaged. `scripts/
//! verify-price-evidence.py` now validates the content of every file against
//! a strict schema (see `docs/AUDIT-READINESS-RFP.md` §4); this module is the
//! fail-closed runtime counterpart so a fake or placeholder "audit report"
//! dropped into the tree is also called out at every server startup — and it
//! is pinned by a `main.rs` startup assert, so removing either half of the
//! contract breaks the build-time source check.
//!
//! Honesty rules mirrored here:
//!
//! * an empty or missing `docs/audits/` is [`AuditGate::AwaitingAudit`] —
//!   Warn-only, because "not yet audited" is the truthful state today;
//! * at least one valid record is [`AuditGate::Attested`]; the detail line
//!   lists each verdict, so a real `fail` verdict is visible forever;
//! * files exist but none validates — placeholders, missing keys, fake
//!   digests, inconsistent verdicts — is [`AuditGate::Malformed`] with the
//!   concrete rejection reasons. Malformed never becomes pass.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;

/// Directory holding audit summary records, relative to the server CWD.
pub const DEFAULT_AUDIT_DIR: &str = "docs/audits";

/// Maximum bytes read from a single audit record file.
pub const MAX_AUDIT_FILE_BYTES: u64 = 2_000_000;

/// Maximum number of audit files inspected at startup (bounded walk).
pub const MAX_AUDIT_FILES: usize = 64;

/// Maximum directory nesting depth of the bounded audit walk.
pub const MAX_AUDIT_DIR_DEPTH: usize = 3;

/// A completed engagement may end at most this far in the future (seconds);
/// beyond that the record cannot describe work that has already happened.
pub const FUTURE_ENGAGEMENT_TOLERANCE_SECS: i64 = 86_400;

/// Allowed verdict values, mirroring `AUDIT_VERDICTS` in the Python verifier.
pub const ALLOWED_VERDICTS: [&str; 3] = ["pass", "pass_with_comments", "fail"];

/// Allowed finding severities, mirroring `AUDIT_SEVERITIES`.
pub const ALLOWED_SEVERITIES: [&str; 5] = ["critical", "high", "medium", "low", "informational"];

/// Allowed finding statuses, mirroring `AUDIT_FINDING_STATUS`.
pub const ALLOWED_FINDING_STATUS: [&str; 3] = ["open", "resolved", "accepted_risk"];

/// Required top-level keys, mirroring `AUDIT_REQUIRED_KEYS`.
pub const REQUIRED_KEYS: [&str; 11] = [
    "audit_id",
    "auditor_firm",
    "auditor_contact",
    "engagement_start_utc",
    "engagement_end_utc",
    "scope",
    "methodology",
    "findings",
    "verdict",
    "report_sha256",
    "attestation_ref",
];

/// True when the text contains a placeholder/template marker that makes the
/// file a stub rather than a real audit record. Case-insensitive; angle
/// bracket stubs like `<64 lowercase hex>` are caught too.
pub fn contains_placeholder_marker(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    const WORDS: [&str; 6] = [
        "template",
        "example",
        "todo",
        "fixme",
        "replace_me",
        "placeholder",
    ];
    if WORDS.iter().any(|word| lower.contains(word)) {
        return true;
    }
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'<' {
            if let Some(close) = bytes[index + 1..].iter().position(|byte| *byte == b'>') {
                let inner = close;
                if (2..=40).contains(&inner) {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

/// One audited finding as submitted by the auditor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub id: String,
    pub severity: String,
    pub status: String,
}

/// A parsed, schema-valid audit summary record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    pub audit_id: String,
    pub auditor_firm: String,
    pub auditor_contact: String,
    pub engagement_start_utc: String,
    pub engagement_end_utc: String,
    pub scope: Vec<String>,
    pub methodology: String,
    pub findings: Vec<AuditFinding>,
    pub verdict: String,
    pub report_sha256: String,
    pub attestation_ref: String,
}

fn parse_rfc3339_utc(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

/// Parse and validate one audit record file's contents. Errors mirror the
/// Python verifier's rejection reasons so both gates report identically.
pub fn parse_audit_record(raw: &str) -> Result<AuditRecord, String> {
    if raw.len() as u64 > MAX_AUDIT_FILE_BYTES {
        return Err(format!(
            "file exceeds {} byte scan limit",
            MAX_AUDIT_FILE_BYTES
        ));
    }
    if contains_placeholder_marker(raw) {
        return Err("placeholder/template marker present — not an audit".to_string());
    }
    let value: Value =
        serde_json::from_str(raw).map_err(|error| format!("not valid JSON ({error})"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "record root must be a JSON object".to_string())?;
    let missing: Vec<&str> = REQUIRED_KEYS
        .iter()
        .copied()
        .filter(|key| !object.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing required keys {missing:?}"));
    }

    let string_field = |key: &str| -> Result<String, String> {
        match object.get(key) {
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
            _ => Err(format!("{key} must be a non-empty string")),
        }
    };
    let audit_id = string_field("audit_id")?;
    let auditor_firm = string_field("auditor_firm")?;
    let auditor_contact = string_field("auditor_contact")?;
    let methodology = string_field("methodology")?;
    let attestation_ref = string_field("attestation_ref")?;

    let start_raw = string_field("engagement_start_utc")?;
    let end_raw = string_field("engagement_end_utc")?;
    let start = parse_rfc3339_utc(&start_raw)
        .ok_or_else(|| "engagement_*_utc must be RFC3339 timestamps".to_string())?;
    let end = parse_rfc3339_utc(&end_raw)
        .ok_or_else(|| "engagement_*_utc must be RFC3339 timestamps".to_string())?;
    if end < start {
        return Err("engagement ends before it starts".to_string());
    }
    if end.timestamp() > Utc::now().timestamp() + FUTURE_ENGAGEMENT_TOLERANCE_SECS {
        return Err("engagement ends in the future — cannot be completed".to_string());
    }

    let scope = match object.get("scope") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect::<Vec<String>>(),
        _ => Vec::new(),
    };
    if scope.len() < 2 || scope.iter().any(|item| item.trim().is_empty()) {
        return Err("scope must list at least 2 audited components".to_string());
    }

    let findings_value = object
        .get("findings")
        .ok_or_else(|| "missing required keys [\"findings\"]".to_string())?;
    let findings_raw = findings_value
        .as_array()
        .ok_or_else(|| "findings must be a list".to_string())?;
    let mut findings = Vec::with_capacity(findings_raw.len());
    for finding in findings_raw {
        let entry = finding
            .as_object()
            .ok_or_else(|| "each finding must be an object".to_string())?;
        let id = match entry.get("id") {
            Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
            _ => return Err("finding id required".to_string()),
        };
        let severity = match entry.get("severity") {
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        if !ALLOWED_SEVERITIES.contains(&severity.as_str()) {
            return Err(format!(
                "finding {id} severity must be one of {ALLOWED_SEVERITIES:?}"
            ));
        }
        let status = match entry.get("status") {
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        if !ALLOWED_FINDING_STATUS.contains(&status.as_str()) {
            return Err(format!(
                "finding {id} status must be one of {ALLOWED_FINDING_STATUS:?}"
            ));
        }
        findings.push(AuditFinding {
            id,
            severity,
            status,
        });
    }

    let verdict = string_field("verdict")?;
    if !ALLOWED_VERDICTS.contains(&verdict.as_str()) {
        return Err(format!("verdict must be one of {ALLOWED_VERDICTS:?}"));
    }

    let report_sha256 = string_field("report_sha256")?;
    let hex_ok = report_sha256.len() == 64
        && report_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !hex_ok {
        return Err(
            "report_sha256 must be a 64-char lowercase hex digest of the signed report".to_string(),
        );
    }

    let open_high: Vec<&str> = findings
        .iter()
        .filter(|finding| {
            (finding.severity == "critical" || finding.severity == "high")
                && finding.status == "open"
        })
        .map(|finding| finding.id.as_str())
        .collect();
    if (verdict == "pass" || verdict == "pass_with_comments") && !open_high.is_empty() {
        return Err(format!(
            "verdict {verdict} with open critical/high findings {open_high:?} is inconsistent"
        ));
    }

    Ok(AuditRecord {
        audit_id,
        auditor_firm,
        auditor_contact,
        engagement_start_utc: start_raw,
        engagement_end_utc: end_raw,
        scope,
        methodology,
        findings,
        verdict,
        report_sha256,
        attestation_ref,
    })
}

/// Verdict of the startup audit-readiness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditGate {
    /// No audit records exist yet — the truthful state until one is engaged.
    AwaitingAudit,
    /// At least one schema-valid record exists; verdicts stay visible.
    Attested,
    /// Files exist but none validates (placeholder, bad schema, fake digest).
    Malformed,
}

/// Startup check result with a redacted, human-readable detail line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditGateCheck {
    pub gate: AuditGate,
    pub detail: String,
}

impl AuditGateCheck {
    /// True only for a validated, submitted audit record.
    pub fn is_attested(&self) -> bool {
        self.gate == AuditGate::Attested
    }

    /// Preflight wording: Warn-only by design — awaiting an audit is honest;
    /// a fake audit file must be loud but must not block paper-mode startup.
    pub fn status_word(&self) -> &'static str {
        if self.is_attested() {
            "pass"
        } else {
            "warn"
        }
    }
}

/// Evaluate collected `(relative_path, contents)` entries against `now`.
pub fn evaluate_entries(entries: &[(String, String)], now: DateTime<Utc>) -> AuditGateCheck {
    let _ = now; // record validation uses its own future-window bound
    if entries.is_empty() {
        return AuditGateCheck {
            gate: AuditGate::AwaitingAudit,
            detail: format!(
                "no independent audit submitted yet ({DEFAULT_AUDIT_DIR} empty); \
                 see docs/AUDIT-READINESS-RFP.md"
            ),
        };
    }
    let mut verdicts: Vec<String> = Vec::new();
    let mut rejections: Vec<String> = Vec::new();
    for (path, contents) in entries {
        match parse_audit_record(contents) {
            Ok(record) => verdicts.push(format!("{}={}", path, record.verdict)),
            Err(reason) => rejections.push(format!("{path}: {reason}")),
        }
    }
    if verdicts.is_empty() {
        AuditGateCheck {
            gate: AuditGate::Malformed,
            detail: format!(
                "{} audit file(s) present but none is a valid audit record: {}",
                entries.len(),
                rejections.join("; ")
            ),
        }
    } else {
        AuditGateCheck {
            gate: AuditGate::Attested,
            detail: format!(
                "{} valid audit record(s); verdicts: {}{}",
                verdicts.len(),
                verdicts.join(", "),
                if rejections.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} invalid file(s) rejected: {}",
                        rejections.len(),
                        rejections.join("; ")
                    )
                }
            ),
        }
    }
}

/// Bounded recursive walk of the audit directory returning
/// `(relative_path, contents)` pairs. A missing directory yields an empty
/// vector (the honest `AwaitingAudit` state).
pub fn collect_audit_entries(dir: &str) -> Vec<(String, String)> {
    let root = Path::new(dir);
    let mut entries = Vec::new();
    if !root.is_dir() {
        return entries;
    }
    walk(root, root, 0, &mut entries);
    entries
}

fn walk(root: &Path, current: &Path, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > MAX_AUDIT_DIR_DEPTH || out.len() >= MAX_AUDIT_FILES {
        return;
    }
    let Ok(read) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<_> = read
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_AUDIT_FILES {
            return;
        }
        if path.is_dir() {
            walk(root, &path, depth + 1, out);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();
            match fs::read(&path) {
                Ok(bytes) if (bytes.len() as u64) <= MAX_AUDIT_FILE_BYTES => {
                    out.push((relative, String::from_utf8_lossy(&bytes).to_string()));
                }
                // Oversized file: record the path with empty contents so the
                // verifier-side size rejection surfaces as Malformed evidence.
                Ok(_) => out.push((relative, String::new())),
                Err(_) => out.push((relative, String::new())),
            }
        }
    }
}

/// Startup hook: read `docs/audits/` (path override via
/// `AUDIT_RECORDS_DIR`) and produce the Warn-only check.
pub fn audit_checks_at_startup() -> Vec<AuditGateCheck> {
    let dir = std::env::var("AUDIT_RECORDS_DIR").unwrap_or_else(|_| DEFAULT_AUDIT_DIR.to_string());
    let entries = collect_audit_entries(&dir);
    vec![evaluate_entries(&entries, Utc::now())]
}

/// Real-source contract violations detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditSourceViolation {
    /// The Python verifier still trusts file presence without validation.
    VerifierGateNotHardened,
    /// The preflight wiring for this gate was removed.
    MissingPreflightWiring,
    /// The `main.rs` startup assert for this contract was removed.
    MissingStartupAssert,
}

impl std::fmt::Display for AuditSourceViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::VerifierGateNotHardened => {
                "verify-price-evidence.py B3 gate not content-hardened"
            }
            Self::MissingPreflightWiring => "deployment_preflight audit readiness wiring missing",
            Self::MissingStartupAssert => "main.rs audit readiness assert missing",
        };
        write!(f, "{label}")
    }
}

/// Pin the whole chain as a fail-closed startup assert: the Python verifier
/// validates audit record content, the preflight wires the Warn-only gate,
/// and `main.rs` keeps this contract check itself.
pub fn verify_audit_readiness_source(
    verifier_src: &str,
    preflight_src: &str,
    main_src: &str,
) -> Result<(), AuditSourceViolation> {
    let verifier_hardened = verifier_src.contains("validate_audit_record")
        && verifier_src.contains("audit_records_valid")
        && verifier_src.contains("auditor_firm")
        && verifier_src.contains("report_sha256");
    if !verifier_hardened {
        return Err(AuditSourceViolation::VerifierGateNotHardened);
    }
    if !preflight_src.contains("audit_readiness_gate::audit_checks_at_startup") {
        return Err(AuditSourceViolation::MissingPreflightWiring);
    }
    if !main_src.contains("audit_readiness_gate::verify_audit_readiness_source")
        || !main_src.contains("audit readiness contract violated")
    {
        return Err(AuditSourceViolation::MissingStartupAssert);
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
            "/../../scripts/verify-price-evidence.py"
        ))
        .expect("price verifier present")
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

    fn rfp_doc_present() {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/AUDIT-READINESS-RFP.md"
        ))
        .expect("audit RFP document present");
    }

    fn valid_record(now: DateTime<Utc>) -> String {
        format!(
            r#"{{
  "audit_id": "meridian-staking-2027-q1",
  "auditor_firm": "Meridian Security Labs",
  "auditor_contact": "reports@meridian-security.audit",
  "engagement_start_utc": "{}",
  "engagement_end_utc": "{}",
  "scope": ["crates/core/src/execution", "crates/server/src"],
  "methodology": "manual review, fuzzing, threat model; CVSS v3.1",
  "findings": [
    {{"id": "SA-001", "title": "lease renewal race on re-org path", "severity": "medium", "status": "resolved"}},
    {{"id": "SA-002", "title": "verbose error surface on admin route", "severity": "low", "status": "accepted_risk"}}
  ],
  "verdict": "pass_with_comments",
  "report_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "attestation_ref": "engagement letter EL-2027-0042, auditor PGP 9F2A11CC"
}}"#,
            (now - Duration::days(40)).to_rfc3339(),
            (now - Duration::days(10)).to_rfc3339()
        )
    }

    #[test]
    fn shipped_tree_awaits_audit() {
        rfp_doc_present();
        let entries =
            collect_audit_entries(&format!("{}/../../docs/audits", env!("CARGO_MANIFEST_DIR")));
        let check = evaluate_entries(&entries, Utc::now());
        assert_eq!(check.gate, AuditGate::AwaitingAudit);
        assert!(!check.is_attested());
        assert_eq!(check.status_word(), "warn");
        assert!(check.detail.contains("AUDIT-READINESS-RFP.md"));
    }

    #[test]
    fn valid_record_attests_and_keeps_verdict_visible() {
        let now = Utc::now();
        let record = valid_record(now);
        let parsed = parse_audit_record(&record).expect("valid record must parse");
        assert_eq!(parsed.verdict, "pass_with_comments");
        assert_eq!(parsed.findings.len(), 2);
        let check = evaluate_entries(&[("docs/audits/meridian.json".to_string(), record)], now);
        assert_eq!(check.gate, AuditGate::Attested);
        assert!(check.is_attested());
        assert_eq!(check.status_word(), "pass");
        assert!(check.detail.contains("meridian.json=pass_with_comments"));
    }

    #[test]
    fn fail_verdict_is_still_a_real_audit_and_stays_visible() {
        let now = Utc::now();
        let mut record = valid_record(now);
        record = record.replace("pass_with_comments", "fail");
        let parsed = parse_audit_record(&record).expect("fail verdict still valid");
        assert_eq!(parsed.verdict, "fail");
        let check = evaluate_entries(&[("docs/audits/fail.json".to_string(), record)], now);
        assert_eq!(check.gate, AuditGate::Attested);
        assert!(check.detail.contains("fail.json=fail"));
    }

    #[test]
    fn missing_dir_is_awaiting() {
        let entries = collect_audit_entries("/nonexistent/audit-dir");
        assert!(entries.is_empty());
        let check = evaluate_entries(&entries, Utc::now());
        assert_eq!(check.gate, AuditGate::AwaitingAudit);
    }

    #[test]
    fn placeholder_marker_rejects_file() {
        let raw = r#"{"audit_id": "TEMPLATE", "auditor_firm": "x"}"#;
        let error = parse_audit_record(raw).expect_err("template must be rejected");
        assert!(error.contains("placeholder/template marker"));
    }

    #[test]
    fn angle_bracket_stub_rejects_file() {
        let raw = r#"{"audit_id": "a", "report_sha256": "<64 lowercase hex chars>"}"#;
        let error = parse_audit_record(raw).expect_err("stub must be rejected");
        assert!(error.contains("placeholder/template marker"));
    }

    #[test]
    fn missing_required_keys_are_reported() {
        let raw = r#"{"audit_id": "a", "auditor_firm": "b"}"#;
        let error = parse_audit_record(raw).expect_err("missing keys must fail");
        assert!(error.contains("missing required keys"));
    }

    #[test]
    fn invalid_json_is_rejected() {
        let error = parse_audit_record("{not json").expect_err("bad JSON must fail");
        assert!(error.contains("not valid JSON"));
    }

    #[test]
    fn non_rfc3339_window_is_rejected() {
        let now = Utc::now();
        let record =
            valid_record(now).replace("engagement_end_utc\": \"", "engagement_end_utc\": \"x");
        let error = parse_audit_record(&record).expect_err("bad timestamp must fail");
        assert!(error.contains("RFC3339"));
    }

    #[test]
    fn window_ending_before_start_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            &(now - Duration::days(40)).to_rfc3339(),
            &(now - Duration::days(5)).to_rfc3339(),
        );
        let error = parse_audit_record(&record).expect_err("reversed window must fail");
        assert!(error.contains("ends before it starts"));
    }

    #[test]
    fn future_engagement_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            &(now - Duration::days(10)).to_rfc3339(),
            &(now + Duration::days(30)).to_rfc3339(),
        );
        let error = parse_audit_record(&record).expect_err("future window must fail");
        assert!(error.contains("ends in the future"));
    }

    #[test]
    fn single_component_scope_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            "\"scope\": [\"crates/core/src/execution\", \"crates/server/src\"]",
            "\"scope\": [\"crates/core/src/execution\"]",
        );
        let error = parse_audit_record(&record).expect_err("1-item scope must fail");
        assert!(error.contains("at least 2 audited components"));
    }

    #[test]
    fn bad_severity_is_rejected() {
        let now = Utc::now();
        let record =
            valid_record(now).replace("\"severity\": \"medium\"", "\"severity\": \"major\"");
        let error = parse_audit_record(&record).expect_err("bad severity must fail");
        assert!(error.contains("severity must be one of"));
    }

    #[test]
    fn bad_sha256_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "ZZZZ",
        );
        let error = parse_audit_record(&record).expect_err("fake digest must fail");
        assert!(error.contains("64-char lowercase hex"));
    }

    #[test]
    fn uppercase_sha256_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        );
        let error = parse_audit_record(&record).expect_err("uppercase digest must fail");
        assert!(error.contains("64-char lowercase hex"));
    }

    #[test]
    fn pass_with_open_critical_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace(
            "\"severity\": \"low\", \"status\": \"accepted_risk\"",
            "\"severity\": \"critical\", \"status\": \"open\"",
        );
        let error = parse_audit_record(&record).expect_err("inconsistent verdict must fail");
        assert!(error.contains("is inconsistent"));
    }

    #[test]
    fn unknown_verdict_is_rejected() {
        let now = Utc::now();
        let record = valid_record(now).replace("pass_with_comments", "looks_good_to_us");
        let error = parse_audit_record(&record).expect_err("unknown verdict must fail");
        assert!(error.contains("verdict must be one of"));
    }

    #[test]
    fn placeholder_only_dir_is_malformed() {
        let entries = vec![(
            "docs/audits/audit-record-TEMPLATE.json".to_string(),
            r#"{"audit_id": "stub"}"#.to_string(),
        )];
        let check = evaluate_entries(&entries, Utc::now());
        assert_eq!(check.gate, AuditGate::Malformed);
        assert!(!check.is_attested());
        assert_eq!(check.status_word(), "warn");
        assert!(check.detail.contains("none is a valid audit record"));
    }

    #[test]
    fn mixed_valid_and_invalid_is_attested_with_rejections() {
        let now = Utc::now();
        let entries = vec![
            ("docs/audits/good.json".to_string(), valid_record(now)),
            (
                "docs/audits/bad.json".to_string(),
                r#"{"audit_id": "x"}"#.to_string(),
            ),
        ];
        let check = evaluate_entries(&entries, now);
        assert_eq!(check.gate, AuditGate::Attested);
        assert!(check.detail.contains("1 invalid file(s) rejected"));
    }

    #[test]
    fn real_source_contract_holds_on_current_tree() {
        verify_audit_readiness_source(&verifier_src(), &preflight_src(), &main_src())
            .expect("audit readiness source contract must hold");
    }

    #[test]
    fn tampered_verifier_source_fails() {
        let tampered = verifier_src().replace("validate_audit_record", "pass_through");
        assert_eq!(
            verify_audit_readiness_source(&tampered, &preflight_src(), &main_src()),
            Err(AuditSourceViolation::VerifierGateNotHardened)
        );
    }

    #[test]
    fn tampered_preflight_source_fails() {
        let tampered = preflight_src().replace(
            "audit_readiness_gate::audit_checks_at_startup",
            "removed_for_test",
        );
        assert_eq!(
            verify_audit_readiness_source(&verifier_src(), &tampered, &main_src()),
            Err(AuditSourceViolation::MissingPreflightWiring)
        );
    }

    #[test]
    fn tampered_main_source_fails() {
        let tampered = main_src().replace("audit readiness contract violated", "other message");
        assert_eq!(
            verify_audit_readiness_source(&verifier_src(), &preflight_src(), &tampered),
            Err(AuditSourceViolation::MissingStartupAssert)
        );
    }
}

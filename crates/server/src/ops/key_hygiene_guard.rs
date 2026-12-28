//! Key-hygiene and compromised-key startup guard.
//!
//! This module answers one operational question before any wallet is loaded
//! and before any trading module is spawned: *is the operator about to use a
//! key whose secret material is already public, or is secret key material
//! sitting inline where it does not belong?*
//!
//! Background (verified 2026-12-22 against the public remote history of
//! `Ainul-550Islam/Sniper-Bot-Copy-Trading-Bot`):
//!
//! * Commit `3a97f18` ("Initial commit") contained a real 64-byte Solana
//!   keypair at `work/artifacts/staking_suite-keypair.json`.
//! * Commit `e622faa` deleted the file from the tip, and `GAP-MISSING-FILES.md`
//!   documents a local `git filter-branch` rewrite that was **never
//!   force-pushed** to the remote. Any clone of the remote history still
//!   contains the raw secret.
//! * Rotating the key is the only real remedy. A denylist cannot un-leak a
//!   key, but it can stop an operator from loading that key by accident.
//!
//! Design constraints:
//!
//! 1. **Never embed the leaked secret in source code.** Publishing the 64
//!    secret bytes inside a denylist would create a second leak. Instead the
//!    denylist holds only *public* facts: the base58 public key and the
//!    SHA-256 fingerprint of the 64-byte keypair file. Both are safe to commit.
//! 2. **Never print or return secret material.** Every [`KeyFinding`] carries
//!    only a source label (env var name, config key, or file path) and an
//!    enum violation; [`KeyFinding::redacted_detail`] is safe for logs and
//!    preflight reports.
//! 3. **Fail closed.** Compromised material produces `PreflightStatus::Block`,
//!    which `main` turns into a startup error before any key is used.
//! 4. **Mirror `Wallet::load` resolution.** A keypair spec may be a file path,
//!    an inline JSON byte array, or an inline base58 secret. All three are
//!    inspected. Intermediate decoded bytes are wrapped in `zeroize::Zeroizing`.
//! 5. **Honest scope.** This guard checks the configured key sources and a
//!    bounded file scan. It is not a substitute for rotating a leaked key or
//!    for an external security audit.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::config::Config;
use crate::ops::deployment_preflight::{PreflightCheck, PreflightStatus};

/// Maximum bytes read from a single candidate keypair file.
const MAX_KEYPAIR_FILE_BYTES: usize = 8 * 1024;

/// Maximum bytes read from a single config text file during hygiene scanning.
const MAX_CONFIG_FILE_BYTES: usize = 512 * 1024;

/// Maximum number of filesystem entries visited by [`scan_directory`].
const MAX_SCAN_ENTRIES: usize = 1024;

/// Maximum directory nesting depth visited by [`scan_directory`].
const MAX_SCAN_DEPTH: usize = 3;

/// Operator-facing remediation text. Contains no secret values.
pub const ROTATION_GUIDANCE: &str = "ROTATE THIS KEY NOW: generate a fresh keypair with \
    `solana-keygen new -o <new-path>`, transfer all funds and token authorities to the \
    new address, revoke old authorities/approvals, and never load any key that appeared \
    in git history. Rewriting local history does not invalidate public clones; any \
    address whose secret was published must be treated as compromised permanently.";

/// One public fingerprint of a keypair whose secret is known to be public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompromisedKey {
    /// Base58-encoded 32-byte Ed25519 public key (the last 32 bytes of a
    /// Solana 64-byte keypair JSON array).
    pub pubkey_base58: &'static str,
    /// Lowercase hex SHA-256 of the full 64-byte keypair byte sequence.
    pub keypair_sha256_hex: &'static str,
    /// Human-readable provenance, safe to log.
    pub reason: &'static str,
}

/// Public fingerprints of keys committed to the public repository history.
///
/// No secret bytes appear here by design.
pub const COMPROMISED_KEYS: &[CompromisedKey] = &[CompromisedKey {
    pubkey_base58: "8tpPo8PMU4e8VdsScd3Wnb9w3CEVV8uRvYiSitoWNZbp",
    keypair_sha256_hex: "30c27eb74bddb0729db1faeb32dd4c72425d641abe1a79932806795b18ba85da",
    reason: "work/artifacts/staking_suite-keypair.json in public commit 3a97f18 \
             (removed from tip in e622faa; history rewrite was not force-pushed)",
}];

/// Classification of a detected key-hygiene problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyHygieneViolation {
    /// The loaded keypair's public key matches a compromised public key.
    CompromisedPubkey,
    /// The loaded 64-byte keypair's SHA-256 matches a compromised file.
    CompromisedKeypairFingerprint,
    /// A 64-byte keypair was pasted inline (env value, config value, or file
    /// text) instead of being loaded from a protected keypair file.
    InlinePlaintextKeypair,
    /// A PEM-encoded private key was found in an inspected text source.
    InlinePemPrivateKey,
}

impl KeyHygieneViolation {
    /// True when the violation means the key itself is already public.
    pub fn is_compromised(self) -> bool {
        matches!(
            self,
            Self::CompromisedPubkey | Self::CompromisedKeypairFingerprint
        )
    }
}

impl fmt::Display for KeyHygieneViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::CompromisedPubkey => "compromised public key",
            Self::CompromisedKeypairFingerprint => "compromised keypair fingerprint",
            Self::InlinePlaintextKeypair => "inline plaintext keypair",
            Self::InlinePemPrivateKey => "inline PEM private key",
        };
        f.write_str(label)
    }
}

/// A single detection. `source` is a redacted label, never key material.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KeyFinding {
    /// Env var name, config key, or filesystem path where the material was seen.
    pub source: String,
    /// What was detected.
    pub violation: KeyHygieneViolation,
}

impl KeyFinding {
    /// Safe for logs, API responses, and preflight reports: never includes
    /// key bytes, hashes of the presented key, or the raw spec string.
    pub fn redacted_detail(&self) -> String {
        match self.violation {
            KeyHygieneViolation::CompromisedPubkey => format!(
                "{}: public key is on the compromised-key denylist; {}",
                self.source, ROTATION_GUIDANCE
            ),
            KeyHygieneViolation::CompromisedKeypairFingerprint => format!(
                "{}: keypair byte sequence matches a publicly committed key; {}",
                self.source, ROTATION_GUIDANCE
            ),
            KeyHygieneViolation::InlinePlaintextKeypair => format!(
                "{}: 64-byte Solana keypair found inline as plaintext; move it to a \
                 mode-0600 keypair file referenced by path and keep it out of config.toml / .env",
                self.source
            ),
            KeyHygieneViolation::InlinePemPrivateKey => format!(
                "{}: PEM private key found inline as plaintext; store key material in \
                 an approved secret backend or a mode-0600 keypair file, never in config text",
                self.source
            ),
        }
    }
}

/// Aggregated, deduplicated result of one guard pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyHygieneReport {
    /// Findings sorted by `(source, violation)`.
    pub findings: Vec<KeyFinding>,
    /// Number of distinct key specs / text sources inspected.
    pub inspected_sources: usize,
}

impl KeyHygieneReport {
    /// True when any finding proves the key material is already public.
    pub fn has_compromised_key(&self) -> bool {
        self.findings.iter().any(|f| f.violation.is_compromised())
    }

    /// Redacted, deterministic summary safe for operator logs.
    pub fn redacted_summary(&self) -> String {
        if self.findings.is_empty() {
            return format!(
                "no compromised or inline key material in {} inspected sources",
                self.inspected_sources
            );
        }
        let sources: Vec<&str> = self.findings.iter().map(|f| f.source.as_str()).collect();
        format!(
            "{} finding(s) in: {}",
            self.findings.len(),
            sources.join(", ")
        )
    }

    fn record(&mut self, finding: Option<KeyFinding>) {
        if let Some(finding) = finding {
            self.findings.push(finding);
        }
    }

    fn dedup(&mut self) {
        let unique: BTreeSet<KeyFinding> = self.findings.iter().cloned().collect();
        self.findings = unique.into_iter().collect();
    }
}

/// Convert a report into startup preflight checks.
///
/// Pure function so it can be tested without mutating process-wide env vars.
pub fn checks_from_report(report: &KeyHygieneReport, live_trading: bool) -> Vec<PreflightCheck> {
    let compromised: Vec<&KeyFinding> = report
        .findings
        .iter()
        .filter(|f| f.violation.is_compromised())
        .collect();

    let compromised_check = if compromised.is_empty() {
        PreflightCheck {
            name: "compromised_key_denylist".into(),
            status: PreflightStatus::Pass,
            detail: format!(
                "{} public key fingerprint(s) checked across {} source(s); no match",
                COMPROMISED_KEYS.len(),
                report.inspected_sources
            ),
        }
    } else {
        let sources: Vec<&str> = compromised.iter().map(|f| f.source.as_str()).collect();
        PreflightCheck {
            name: "compromised_key_denylist".into(),
            status: PreflightStatus::Block,
            detail: format!(
                "compromised key material detected in {}; {}",
                sources.join(", "),
                ROTATION_GUIDANCE
            ),
        }
    };

    let pem_findings: Vec<&KeyFinding> = report
        .findings
        .iter()
        .filter(|f| f.violation == KeyHygieneViolation::InlinePemPrivateKey)
        .collect();
    let inline_json_findings: Vec<&KeyFinding> = report
        .findings
        .iter()
        .filter(|f| f.violation == KeyHygieneViolation::InlinePlaintextKeypair)
        .collect();

    // A PEM private key in config text is never acceptable. An inline 64-byte
    // Solana keypair is supported by `Wallet::load` for local development, so
    // it warns in paper mode and hard-blocks once live trading is enabled.
    let hygiene_status =
        if !pem_findings.is_empty() || (live_trading && !inline_json_findings.is_empty()) {
            PreflightStatus::Block
        } else if !inline_json_findings.is_empty() {
            PreflightStatus::Warn
        } else {
            PreflightStatus::Pass
        };
    let hygiene_sources: Vec<&str> = pem_findings
        .iter()
        .chain(inline_json_findings.iter())
        .map(|f| f.source.as_str())
        .collect();
    let hygiene_check = PreflightCheck {
        name: "inline_key_hygiene".into(),
        status: hygiene_status,
        detail: if hygiene_sources.is_empty() {
            "no inline private key material in inspected config/env sources".into()
        } else {
            format!(
                "inline private key material in {}; use a mode-0600 keypair file \
                 referenced by path instead",
                hygiene_sources.join(", ")
            )
        },
    };

    vec![compromised_check, hygiene_check]
}

/// Startup checks derived from the live `Config` plus environment variables.
pub fn config_checks(cfg: &Config) -> Vec<PreflightCheck> {
    let report = inspect_config(cfg);
    let live_trading = cfg.execution.mode.is_live() && cfg.execution.allow_live_trading;
    checks_from_report(&report, live_trading)
}

/// Inspect every key source that can reach `Wallet::load` or
/// `build_signer_registry`, plus config text files that operators commonly
/// paste secrets into.
pub fn inspect_config(cfg: &Config) -> KeyHygieneReport {
    let mut report = KeyHygieneReport::default();

    // 1. Resolved primary keypair spec.
    if let Some(spec) = cfg.secrets.solana_keypair.as_deref() {
        if !spec.trim().is_empty() {
            report.record(inspect_spec("SOLANA_KEYPAIR", spec));
        }
        report.inspected_sources += 1;
    }

    // 2. Explicit env overrides. Check every alias so a stale but compromised
    //    alias cannot slip past `Wallet::load`'s fallback chain.
    for env_name in ["SOLANA_KEYPAIR", "KEYPAIR_PATH", "WALLET_PATH"] {
        report.inspected_sources += 1;
        if let Ok(spec) = std::env::var(env_name) {
            if !spec.trim().is_empty() {
                report.record(inspect_spec(env_name, &spec));
            }
        }
    }

    // 3. Named signer identities.
    for identity in &cfg.signing.identities {
        let label = format!("signing.identities[{}]", identity.name);
        if let Some(path) = identity.keypair_path.as_deref() {
            report.inspected_sources += 1;
            report.record(inspect_spec(&format!("{label}.keypair_path"), path));
        }
        if let Some(env_name) = identity.keypair_env.as_deref() {
            report.inspected_sources += 1;
            if let Ok(spec) = std::env::var(env_name) {
                if !spec.trim().is_empty() {
                    report.record(inspect_spec(
                        &format!("{label}.keypair_env={env_name}"),
                        &spec,
                    ));
                }
            }
        }
    }

    // 4. Config and dotenv files on disk (inline paste detection).
    let config_path = std::env::var("CONFIG_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./config.toml"));
    for path in [config_path, PathBuf::from(".env")] {
        if let Some(text) = read_bounded_text(&path, MAX_CONFIG_FILE_BYTES) {
            report.inspected_sources += 1;
            let label = format!("file {}", path.display());
            if let Some(finding) = inspect_config_text(&label, &text) {
                report.findings.push(finding);
            }
        }
    }

    report.dedup();
    report
}

/// Inspect one keypair spec using the same resolution order as `Wallet::load`:
/// inline JSON array, filesystem path, inline base58.
///
/// `source` must be a redacted label (env var name, config key, or path); it
/// is never populated from inline secret bytes.
pub fn inspect_spec(source: &str, spec: &str) -> Option<KeyFinding> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('[') || looks_like_pem_private_key(trimmed) {
        return inspect_inline_spec(source, trimmed);
    }

    let path = Path::new(trimmed);
    if path.is_file() {
        let label = format!("file {}", path.display());
        let bytes = fs::read(path).ok()?;
        let bounded = if bytes.len() > MAX_KEYPAIR_FILE_BYTES {
            return None;
        } else {
            Zeroizing::new(bytes)
        };
        return inspect_file_bytes(&label, &bounded);
    }

    inspect_inline_spec(source, trimmed)
}

/// Inspect raw bytes of a keypair file or pasted token.
pub fn inspect_file_bytes(source: &str, bytes: &[u8]) -> Option<KeyFinding> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.starts_with('[') {
        if let Some(keypair) = parse_json_keypair(trimmed) {
            return inspect_keypair_bytes(source, &keypair).or_else(|| {
                Some(KeyFinding {
                    source: source.to_string(),
                    violation: KeyHygieneViolation::InlinePlaintextKeypair,
                })
            });
        }
        return None;
    }

    if let Some(keypair) = decode_base58_keypair(trimmed) {
        if let Some(finding) = inspect_keypair_bytes(source, &keypair) {
            return Some(finding);
        }
        return Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::InlinePlaintextKeypair,
        });
    }

    if looks_like_pem_private_key(trimmed) {
        return Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::InlinePemPrivateKey,
        });
    }

    None
}

/// Inspect a config/dotenv text file for pasted PEM keys or 64-byte keypairs.
pub fn inspect_config_text(source: &str, text: &str) -> Option<KeyFinding> {
    if looks_like_pem_private_key(text) {
        return Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::InlinePemPrivateKey,
        });
    }

    // First check any bracketed integer array on a single line or spanning a
    // short TOML multiline value.
    for candidate in bracketed_arrays(text, MAX_CONFIG_FILE_BYTES) {
        if let Some(keypair) = parse_json_keypair(&candidate) {
            if let Some(finding) = inspect_keypair_bytes(source, &keypair) {
                return Some(finding);
            }
            return Some(KeyFinding {
                source: source.to_string(),
                violation: KeyHygieneViolation::InlinePlaintextKeypair,
            });
        }
    }

    // Then check whitespace-delimited base58 tokens for 64-byte keypairs.
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| {
            c == '"' || c == '\'' || c == ',' || c == '=' || c == ';' || c == '\\'
        });
        if token.len() < 64 || token.len() > 128 {
            continue;
        }
        if let Some(keypair) = decode_base58_keypair(token) {
            if let Some(finding) = inspect_keypair_bytes(source, &keypair) {
                return Some(finding);
            }
            return Some(KeyFinding {
                source: source.to_string(),
                violation: KeyHygieneViolation::InlinePlaintextKeypair,
            });
        }
    }

    None
}

/// Bounded recursive directory scan for compromised or inline key material.
///
/// Skips `.git`, `target`, `node_modules`, symlinks, and files larger than
/// [`MAX_CONFIG_FILE_BYTES`]. Never follows links and never returns secret
/// values — only file paths and violation kinds.
pub fn scan_directory(root: &Path) -> KeyHygieneReport {
    let mut report = KeyHygieneReport::default();
    let mut visited = 0usize;
    scan_dir_inner(root, 0, &mut visited, &mut report);
    report.dedup();
    report
}

fn scan_dir_inner(dir: &Path, depth: usize, visited: &mut usize, report: &mut KeyHygieneReport) {
    if depth > MAX_SCAN_DEPTH || *visited >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        *visited += 1;
        if *visited >= MAX_SCAN_ENTRIES {
            break;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if matches!(name, ".git" | "target" | "node_modules" | ".cache") {
                continue;
            }
        }
        if ft.is_dir() {
            scan_dir_inner(&path, depth + 1, visited, report);
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Some(text) = read_bounded_text(&path, MAX_CONFIG_FILE_BYTES) else {
            continue;
        };
        report.inspected_sources += 1;
        let label = format!("file {}", path.display());
        if let Some(finding) = inspect_config_text(&label, &text) {
            let compromised = finding.violation.is_compromised();
            report.findings.push(finding);
            if compromised {
                // One compromised key is enough to fail closed; stop scanning.
                break;
            }
        }
    }
}

fn inspect_inline_spec(source: &str, spec: &str) -> Option<KeyFinding> {
    if spec.starts_with('[') {
        if let Some(keypair) = parse_json_keypair(spec) {
            return inspect_keypair_bytes(source, &keypair).or(Some(KeyFinding {
                source: source.to_string(),
                violation: KeyHygieneViolation::InlinePlaintextKeypair,
            }));
        }
        return None;
    }

    if let Some(keypair) = decode_base58_keypair(spec) {
        return inspect_keypair_bytes(source, &keypair).or(Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::InlinePlaintextKeypair,
        }));
    }

    if looks_like_pem_private_key(spec) {
        return Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::InlinePemPrivateKey,
        });
    }

    None
}

/// Compare a 64-byte Solana keypair against the public-key and SHA-256
/// denylists. The input is wrapped in `Zeroizing` by callers and is never
/// formatted into a finding.
pub fn inspect_keypair_bytes(source: &str, keypair: &[u8]) -> Option<KeyFinding> {
    if keypair.len() != 64 {
        return None;
    }
    let digest = hex::encode(Sha256::digest(keypair));
    let fingerprint_hit = COMPROMISED_KEYS
        .iter()
        .any(|k| ct_eq_ascii(&digest, k.keypair_sha256_hex));

    if fingerprint_hit {
        return Some(KeyFinding {
            source: source.to_string(),
            violation: KeyHygieneViolation::CompromisedKeypairFingerprint,
        });
    }

    if let Some(pubkey) = pubkey_base58(keypair) {
        let pubkey_hit = COMPROMISED_KEYS
            .iter()
            .any(|k| ct_eq_ascii(&pubkey, k.pubkey_base58));
        if pubkey_hit {
            return Some(KeyFinding {
                source: source.to_string(),
                violation: KeyHygieneViolation::CompromisedPubkey,
            });
        }
    }

    None
}

fn parse_json_keypair(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let trimmed = text.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    if inner.trim().is_empty() {
        return None;
    }
    let mut bytes = Vec::with_capacity(64);
    for part in inner.split(',') {
        let value: u8 = part.trim().parse().ok()?;
        bytes.push(value);
        if bytes.len() > 64 {
            return None;
        }
    }
    if bytes.len() != 64 {
        return None;
    }
    Some(Zeroizing::new(bytes))
}

fn decode_base58_keypair(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let bytes = bs58::decode(text.trim()).into_vec().ok()?;
    if bytes.len() != 64 {
        return None;
    }
    Some(Zeroizing::new(bytes))
}

fn pubkey_base58(keypair: &[u8]) -> Option<String> {
    if keypair.len() != 64 {
        return None;
    }
    Some(bs58::encode(&keypair[32..64]).into_string())
}

fn looks_like_pem_private_key(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    upper.contains("-----BEGIN ") && upper.contains("PRIVATE KEY-----")
}

fn bracketed_arrays(text: &str, max_bytes: usize) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let limit = bytes.len().min(max_bytes);
    let mut i = 0usize;
    while i < limit {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = start + 1;
        let mut found = false;
        while j < limit && j - start <= 4096 {
            if bytes[j] == b']' {
                out.push(text[start..=j].to_string());
                i = j + 1;
                found = true;
                break;
            }
            j += 1;
        }
        if !found {
            i = start + 1;
        }
    }
    out
}

fn read_bounded_text(path: &Path, max_bytes: usize) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Fixed-work ASCII equality. Denylist entries are public, so this is
/// defence-in-depth rather than a secret-dependent comparison.
fn ct_eq_ascii(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let len = a.len().max(b.len());
    let mut diff = 0u8;
    for i in 0..len {
        let x = if i < a.len() { a[i] } else { 0 };
        let y = if i < b.len() { b[i] } else { 0 };
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0 && a.len() == b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compromised_pubkey_bytes() -> Zeroizing<Vec<u8>> {
        let mut bytes = vec![7u8; 64];
        let pubkey = bs58::decode(COMPROMISED_KEYS[0].pubkey_base58)
            .into_vec()
            .expect("denylist pubkey is valid base58");
        assert_eq!(pubkey.len(), 32);
        bytes[32..64].copy_from_slice(&pubkey);
        Zeroizing::new(bytes)
    }

    fn json_array(bytes: &[u8]) -> String {
        let parts: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
        format!("[{}]", parts.join(","))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sniper-key-hygiene-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn denylist_contains_only_public_fingerprints() {
        assert_eq!(COMPROMISED_KEYS.len(), 1);
        for key in COMPROMISED_KEYS {
            assert_eq!(key.keypair_sha256_hex.len(), 64);
            assert!(key
                .keypair_sha256_hex
                .chars()
                .all(|c| c.is_ascii_hexdigit()));
            assert_eq!(
                bs58::decode(key.pubkey_base58)
                    .into_vec()
                    .expect("valid base58")
                    .len(),
                32
            );
        }
    }

    #[test]
    fn compromised_public_key_is_blocked_without_echoing_key_bytes() {
        let keypair = compromised_pubkey_bytes();
        let finding = inspect_keypair_bytes("SOLANA_KEYPAIR", &keypair)
            .expect("denylisted pubkey must be detected");
        assert_eq!(finding.violation, KeyHygieneViolation::CompromisedPubkey);
        assert_eq!(finding.source, "SOLANA_KEYPAIR");
        let detail = finding.redacted_detail();
        assert!(detail.contains("ROTATE THIS KEY NOW"));
        assert!(!detail.contains(&json_array(&keypair)));
        assert!(!detail.contains(&bs58::encode(&*keypair).into_string()));

        let report = KeyHygieneReport {
            findings: vec![finding],
            inspected_sources: 1,
        };
        let checks = checks_from_report(&report, false);
        assert_eq!(checks[0].status, PreflightStatus::Block);
        assert_eq!(checks[0].name, "compromised_key_denylist");
    }

    #[test]
    fn clean_keypair_does_not_trigger_denylist() {
        let clean = Zeroizing::new(vec![0u8; 64]);
        assert!(inspect_keypair_bytes("SOLANA_KEYPAIR", &clean).is_none());
    }

    #[test]
    fn inline_json_keypair_is_plaintext_hygiene_warning_in_paper_and_block_in_live() {
        let clean = vec![3u8; 64];
        let spec = json_array(&clean);
        let finding =
            inspect_inline_spec("SOLANA_KEYPAIR", &spec).expect("inline keypair must be flagged");
        assert_eq!(
            finding.violation,
            KeyHygieneViolation::InlinePlaintextKeypair
        );
        assert!(!finding.redacted_detail().contains(&spec));

        let report = KeyHygieneReport {
            findings: vec![finding],
            inspected_sources: 1,
        };
        assert_eq!(
            checks_from_report(&report, false)[1].status,
            PreflightStatus::Warn
        );
        assert_eq!(
            checks_from_report(&report, true)[1].status,
            PreflightStatus::Block
        );
    }

    #[test]
    fn inline_compromised_json_keypair_blocks_even_in_paper_mode() {
        let spec = json_array(&compromised_pubkey_bytes());
        let finding = inspect_inline_spec("SOLANA_KEYPAIR", &spec).expect("must be detected");
        assert!(finding.violation.is_compromised());
        let report = KeyHygieneReport {
            findings: vec![finding],
            inspected_sources: 1,
        };
        assert_eq!(
            checks_from_report(&report, false)[0].status,
            PreflightStatus::Block
        );
    }

    #[test]
    fn inline_pem_private_key_blocks() {
        let finding = inspect_inline_spec(
            "POLYGON_PRIVATE_KEY",
            "-----BEGIN EC PRIVATE KEY----- abc -----END EC PRIVATE KEY-----",
        )
        .expect("PEM key must be flagged");
        assert_eq!(finding.violation, KeyHygieneViolation::InlinePemPrivateKey);
        let report = KeyHygieneReport {
            findings: vec![finding],
            inspected_sources: 1,
        };
        assert_eq!(
            checks_from_report(&report, false)[1].status,
            PreflightStatus::Block
        );
    }

    #[test]
    fn config_text_detects_pasted_keypair_and_pem() {
        let config = format!(
            "[network]\ncluster = \"devnet\"\n[secrets]\nsolana_keypair = '{}'\n",
            json_array(&compromised_pubkey_bytes())
        );
        let finding = inspect_config_text("file ./config.toml", &config).expect("must detect");
        assert!(finding.violation.is_compromised());
        assert!(
            inspect_config_text("file .env", "KEY=\"-----BEGIN PRIVATE KEY-----\"\n")
                .is_some_and(|f| f.violation == KeyHygieneViolation::InlinePemPrivateKey)
        );
        assert!(inspect_config_text("file ./config.toml", "api_bind_port = 8080\n").is_none());
    }

    #[test]
    fn inspect_spec_reads_keypair_file_by_path() {
        let dir = temp_dir("spec");
        let path = dir.join("id.json");
        fs::write(&path, json_array(&compromised_pubkey_bytes())).expect("write keypair");
        let finding = inspect_spec("SOLANA_KEYPAIR", path.to_str().expect("utf8 path"))
            .expect("file must be inspected");
        assert_eq!(finding.violation, KeyHygieneViolation::CompromisedPubkey);
        assert!(finding.source.contains("id.json"));
        assert!(!finding.redacted_detail().contains("["));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_directory_finds_compromised_keypair_and_skips_git() {
        let dir = temp_dir("scan");
        fs::create_dir_all(dir.join(".git")).expect("create .git");
        fs::write(
            dir.join(".git").join("leaked.json"),
            json_array(&compromised_pubkey_bytes()),
        )
        .expect("write ignored key");
        fs::create_dir_all(dir.join("nested")).expect("create nested");
        fs::write(
            dir.join("nested").join("wallet.json"),
            json_array(&compromised_pubkey_bytes()),
        )
        .expect("write active key");

        let report = scan_directory(&dir);
        assert!(report.has_compromised_key());
        assert_eq!(report.findings.len(), 1);
        assert!(report.findings[0].source.contains("wallet.json"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_report_passes_all_checks() {
        let report = KeyHygieneReport::default();
        let checks = checks_from_report(&report, true);
        assert_eq!(checks.len(), 2);
        assert!(checks.iter().all(|c| c.status == PreflightStatus::Pass));
        assert!(report.redacted_summary().contains("no compromised"));
    }

    #[test]
    fn dedup_removes_repeated_findings() {
        let finding = KeyFinding {
            source: "SOLANA_KEYPAIR".into(),
            violation: KeyHygieneViolation::CompromisedPubkey,
        };
        let mut report = KeyHygieneReport {
            findings: vec![finding.clone(), finding.clone()],
            inspected_sources: 2,
        };
        report.dedup();
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.inspected_sources, 2);
    }

    #[test]
    fn inspection_bounds_reject_oversized_files() {
        let dir = temp_dir("bounds");
        let path = dir.join("huge.json");
        fs::write(&path, vec![b' '; MAX_KEYPAIR_FILE_BYTES + 1]).expect("write huge file");
        let finding = inspect_spec("SOLANA_KEYPAIR", path.to_str().expect("utf8 path"));
        assert!(finding.is_none());
        let _ = fs::remove_dir_all(dir);
    }
}

//! Live-validation launcher integrity gate (step-5 readiness, runtime mirror).
//!
//! `scripts/live-validation-launcher.sh` is the operator's single guarded door
//! to a supervised mainnet live validation: offline readiness check, read-only
//! probes, and a double-confirmed `--execute` that delegates to
//! `scripts/run-live-validation.sh` — which alone may write `PASSED` and only
//! after a captured attestation. This gate re-measures both scripts at every
//! startup and is pinned by a `main.rs` fail-closed startup assert, mirroring
//! the other readiness gates. `ToolingGate::Inconsistent` never becomes
//! `Intact`, no matter how the scripts are edited afterwards.
//!
//! Honesty rules mirrored here:
//!
//! * the launcher never writes evidence files and never emits `"status":
//!   "PASSED"` itself — any such literal in its source is a defect;
//! * the launcher never touches `LICENSOR_NAME` or any legal attestation —
//!   any such literal is a defect;
//! * execution requires `LIVE_VALIDATION_CONFIRM=execute-live-validation-supervised`
//!   — removal of that guard is a defect;
//! * the runner owns evidence writing and attestation capture
//!   (`missing_attestation`) — removal is a defect.

use std::fs;
use std::path::{Path, PathBuf};

/// Repository-root-relative launcher (override via `LIVE_LAUNCHER_ROOT`).
pub const DEFAULT_LIVE_LAUNCHER_ROOT: &str = ".";

pub const LAUNCHER_FILE: &str = "scripts/live-validation-launcher.sh";
pub const RUNNER_FILE: &str = "scripts/run-live-validation.sh";

/// Pins the launcher source must carry (double-confirmed, delegated, no
/// self-written evidence).
pub const LAUNCHER_REQUIRED_PINS: [&str; 4] = [
    "set -euo pipefail",
    "LIVE_VALIDATION_CONFIRM",
    "execute-live-validation-supervised",
    "run-live-validation.sh",
];

/// Literals that must NEVER appear in the launcher source: it must not emit
/// a PASSED verdict itself nor touch legal-identity attestation state.
pub const LAUNCHER_FORBIDDEN_PINS: [&str; 2] = ["\"status\": \"PASSED\"", "LICENSOR_NAME="];

/// Pins the runner source must carry (attestation capture with explicit
/// refusal of unattested success).
pub const RUNNER_REQUIRED_PINS: [&str; 2] = ["missing_attestation", "write_evidence"];

/// Verdict of the launcher tooling check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolingGate {
    /// Both scripts measured and all pins hold.
    Intact,
    /// Not present yet (fresh checkout / deploy artifact without scripts/).
    Pending,
    /// Present but tampered/inconsistent (never becomes Intact).
    Inconsistent,
}

/// Startup check result with the concrete problems enumerated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveLauncherCheck {
    pub gate: ToolingGate,
    pub reasons: Vec<String>,
}

impl LiveLauncherCheck {
    /// True only when both scripts were measured and every pin held.
    pub fn is_intact(&self) -> bool {
        self.gate == ToolingGate::Intact
    }

    /// Preflight wording: tooling integrity is Pass/Warn — this is NOT a
    /// claim that any live validation ran or passed.
    pub fn status_word(&self) -> &'static str {
        if self.is_intact() {
            "pass"
        } else {
            "warn"
        }
    }
}

/// Measure the launcher source; returns the list of problems (empty = intact).
pub fn measure_launcher(raw: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for pin in LAUNCHER_REQUIRED_PINS {
        if !raw.contains(pin) {
            problems.push(format!("{LAUNCHER_FILE}: required pin missing: {pin:?}"));
        }
    }
    for pin in LAUNCHER_FORBIDDEN_PINS {
        if raw.contains(pin) {
            problems.push(format!(
                "{LAUNCHER_FILE}: forbidden literal present: {pin:?} — the launcher must never emit PASSED or touch legal attestation state"
            ));
        }
    }
    problems
}

/// Measure the runner source; returns the list of problems (empty = intact).
pub fn measure_runner(raw: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for pin in RUNNER_REQUIRED_PINS {
        if !raw.contains(pin) {
            problems.push(format!("{RUNNER_FILE}: required pin missing: {pin:?}"));
        }
    }
    problems
}

fn read_source(root: &Path, rel: &str, reasons: &mut Vec<String>) -> Option<String> {
    match fs::read_to_string(root.join(rel)) {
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

/// Evaluate launcher + runner under `root`.
pub fn evaluate(root: &str) -> LiveLauncherCheck {
    let root_path = PathBuf::from(root);
    let mut reasons: Vec<String> = Vec::new();
    let launcher = read_source(&root_path, LAUNCHER_FILE, &mut reasons);
    let runner = read_source(&root_path, RUNNER_FILE, &mut reasons);
    if let Some(raw) = launcher.as_deref() {
        reasons.extend(measure_launcher(raw));
    }
    if let Some(raw) = runner.as_deref() {
        reasons.extend(measure_runner(raw));
    }
    let gate = if reasons
        .iter()
        .any(|r| r.contains("forbidden literal") || r.contains("required pin missing"))
    {
        ToolingGate::Inconsistent
    } else if reasons.is_empty() {
        ToolingGate::Intact
    } else {
        ToolingGate::Pending
    };
    LiveLauncherCheck { gate, reasons }
}

/// Startup hook: read the scripts (root override via `LIVE_LAUNCHER_ROOT`).
pub fn live_launcher_checks_at_startup() -> Vec<LiveLauncherCheck> {
    let root = std::env::var("LIVE_LAUNCHER_ROOT")
        .unwrap_or_else(|_| DEFAULT_LIVE_LAUNCHER_ROOT.to_string());
    vec![evaluate(&root)]
}

/// Real-source contract violations detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherSourceViolation {
    /// The launcher disappeared or lost its confirmation/delegation guards.
    LauncherNotMeasured,
    /// The runner lost its attestation-capture contract.
    RunnerNotMeasured,
    /// The preflight wiring for this gate was removed.
    MissingPreflightWiring,
    /// The `main.rs` startup assert for this contract was removed.
    MissingStartupAssert,
}

impl std::fmt::Display for LauncherSourceViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::LauncherNotMeasured => "live-validation-launcher.sh missing or unmeasured",
            Self::RunnerNotMeasured => "run-live-validation.sh missing or unmeasured",
            Self::MissingPreflightWiring => "deployment_preflight live-launcher wiring missing",
            Self::MissingStartupAssert => "main.rs live validation launcher assert missing",
        };
        write!(f, "{label}")
    }
}

/// Pin the whole chain as a fail-closed startup assert: the launcher holds no
/// self-issued verdicts, the runner owns attestation capture, the preflight
/// wires the Warn/Pass gate, and `main.rs` keeps this contract check itself.
pub fn verify_live_launcher_source(
    launcher_src: &str,
    runner_src: &str,
    preflight_src: &str,
    main_src: &str,
) -> Result<(), LauncherSourceViolation> {
    if !measure_launcher(launcher_src).is_empty() {
        return Err(LauncherSourceViolation::LauncherNotMeasured);
    }
    if !measure_runner(runner_src).is_empty() {
        return Err(LauncherSourceViolation::RunnerNotMeasured);
    }
    if !preflight_src.contains("live_launcher_gate::live_launcher_checks_at_startup") {
        return Err(LauncherSourceViolation::MissingPreflightWiring);
    }
    if !main_src.contains("live_launcher_gate::verify_live_launcher_source")
        || !main_src.contains("live validation launcher contract violated")
    {
        return Err(LauncherSourceViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launcher_src() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/live-validation-launcher.sh"
        ))
        .expect("launcher present")
    }

    fn runner_src() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/run-live-validation.sh"
        ))
        .expect("runner present")
    }

    fn fixture_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "live-launcher-gate-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(root.join("scripts")).expect("fixture dir");
        root
    }

    fn write_fixture(root: &Path, launcher: Option<&str>, runner: Option<&str>) {
        if let Some(text) = launcher {
            std::fs::write(root.join(LAUNCHER_FILE), text).expect("launcher fixture");
        }
        if let Some(text) = runner {
            std::fs::write(root.join(RUNNER_FILE), text).expect("runner fixture");
        }
    }

    #[test]
    fn measure_launcher_accepts_shipped_script() {
        assert_eq!(measure_launcher(&launcher_src()), Vec::<String>::new());
    }

    #[test]
    fn measure_runner_accepts_shipped_script() {
        assert_eq!(measure_runner(&runner_src()), Vec::<String>::new());
    }

    #[test]
    fn launcher_missing_confirm_guard_is_a_defect() {
        let bad = launcher_src().replace("LIVE_VALIDATION_CONFIRM", "SOMETHING_ELSE");
        let problems = measure_launcher(&bad);
        assert!(problems
            .iter()
            .any(|p| p.contains("LIVE_VALIDATION_CONFIRM")));
    }

    #[test]
    fn launcher_missing_delegation_is_a_defect() {
        let bad = launcher_src().replace("run-live-validation.sh", "do-everything.sh");
        let problems = measure_launcher(&bad);
        assert!(problems
            .iter()
            .any(|p| p.contains("run-live-validation.sh")));
    }

    #[test]
    fn launcher_emitting_passed_is_a_defect() {
        let bad = format!(
            "{}\nprintf '%s\\n' '\"status\": \"PASSED\"'\n",
            launcher_src()
        );
        let problems = measure_launcher(&bad);
        assert!(problems.iter().any(|p| p.contains("forbidden literal")));
    }

    #[test]
    fn launcher_touching_licensor_name_is_a_defect() {
        let bad = format!("{}\nLICENSOR_NAME=Example Corp\n", launcher_src());
        let problems = measure_launcher(&bad);
        assert!(problems.iter().any(|p| p.contains("LICENSOR_NAME=")));
    }

    #[test]
    fn launcher_without_pipefail_is_a_defect() {
        let bad = launcher_src().replace("set -euo pipefail", "set -u");
        assert!(measure_launcher(&bad)
            .iter()
            .any(|p| p.contains("pipefail")));
    }

    #[test]
    fn runner_without_attestation_capture_is_a_defect() {
        let bad = runner_src().replace("missing_attestation", "nothing_here");
        assert!(measure_runner(&bad)
            .iter()
            .any(|p| p.contains("missing_attestation")));
    }

    #[test]
    fn runner_without_evidence_writer_is_a_defect() {
        let bad = runner_src().replace("write_evidence", "quiet_write");
        assert!(measure_runner(&bad)
            .iter()
            .any(|p| p.contains("write_evidence")));
    }

    #[test]
    fn shipped_tree_is_intact() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let check = evaluate(root);
        assert_eq!(
            check.gate,
            ToolingGate::Intact,
            "reasons: {:?}",
            check.reasons
        );
        assert!(check.is_intact());
        assert_eq!(check.status_word(), "pass");
    }

    #[test]
    fn missing_scripts_are_pending() {
        let root = fixture_dir("pending");
        let check = evaluate(&root.to_string_lossy());
        assert_eq!(check.gate, ToolingGate::Pending);
        assert!(!check.is_intact());
        assert_eq!(check.status_word(), "warn");
        assert!(check
            .reasons
            .iter()
            .any(|r| r.contains("LAUNCHER") || r.contains("launcher")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tampered_launcher_is_inconsistent() {
        let root = fixture_dir("tampered");
        let forged = launcher_src().replace("LIVE_VALIDATION_CONFIRM", "\"status\": \"PASSED\"");
        write_fixture(&root, Some(&forged), Some(&runner_src()));
        let check = evaluate(&root.to_string_lossy());
        assert_eq!(check.gate, ToolingGate::Inconsistent);
        assert!(!check.is_intact());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_runner_with_good_launcher_is_pending_with_reason() {
        let root = fixture_dir("no-runner");
        write_fixture(&root, Some(&launcher_src()), None);
        let check = evaluate(&root.to_string_lossy());
        assert_eq!(check.gate, ToolingGate::Pending);
        assert!(check
            .reasons
            .iter()
            .any(|r| r.contains("run-live-validation.sh")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn launcher_only_failure_still_inconsistent() {
        let root = fixture_dir("launcher-only");
        let forged = launcher_src().replace("run-live-validation.sh", "x.sh");
        write_fixture(&root, Some(&forged), Some(&runner_src()));
        let check = evaluate(&root.to_string_lossy());
        assert_eq!(check.gate, ToolingGate::Inconsistent);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_contract_pins_all_four_sides() {
        let preflight = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ops/deployment_preflight.rs"
        ))
        .expect("preflight present");
        let main_src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
            .expect("main.rs present");
        verify_live_launcher_source(&launcher_src(), &runner_src(), &preflight, &main_src)
            .expect("shipped wiring must satisfy the contract");
        assert_eq!(
            verify_live_launcher_source("set -u\n", &runner_src(), &preflight, &main_src),
            Err(LauncherSourceViolation::LauncherNotMeasured)
        );
        assert_eq!(
            verify_live_launcher_source(&launcher_src(), "write_evidence\n", &preflight, &main_src),
            Err(LauncherSourceViolation::RunnerNotMeasured)
        );
        assert_eq!(
            verify_live_launcher_source(&launcher_src(), &runner_src(), "// nothing", &main_src),
            Err(LauncherSourceViolation::MissingPreflightWiring)
        );
        assert_eq!(
            verify_live_launcher_source(&launcher_src(), &runner_src(), &preflight, "// nothing"),
            Err(LauncherSourceViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violation_display_and_status_word_are_stable() {
        assert_eq!(
            LauncherSourceViolation::MissingStartupAssert.to_string(),
            "main.rs live validation launcher assert missing"
        );
        let pending = LiveLauncherCheck {
            gate: ToolingGate::Pending,
            reasons: vec!["x".into()],
        };
        assert_eq!(pending.status_word(), "warn");
        assert!(!pending.is_intact());
        let intact = LiveLauncherCheck {
            gate: ToolingGate::Intact,
            reasons: Vec::new(),
        };
        assert_eq!(intact.status_word(), "pass");
        assert!(intact.is_intact());
        let inconsistent = LiveLauncherCheck {
            gate: ToolingGate::Inconsistent,
            reasons: vec!["y".into()],
        };
        assert_eq!(inconsistent.status_word(), "warn");
        assert!(!inconsistent.is_intact());
    }

    #[test]
    fn fixture_intact_roundtrip() {
        let root = fixture_dir("roundtrip");
        write_fixture(&root, Some(&launcher_src()), Some(&runner_src()));
        let check = evaluate(&root.to_string_lossy());
        assert_eq!(
            check.gate,
            ToolingGate::Intact,
            "reasons: {:?}",
            check.reasons
        );
        assert_eq!(check.status_word(), "pass");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_runner_is_inconsistent() {
        let check = measure_runner("");
        assert_eq!(check.len(), RUNNER_REQUIRED_PINS.len());
    }

    #[test]
    fn empty_launcher_is_inconsistent() {
        let problems = measure_launcher("");
        assert_eq!(problems.len(), LAUNCHER_REQUIRED_PINS.len());
    }
}

//! Durable JSONL framing and fsync policy (`docs/KNOWN-LIMITATIONS.md` #30).
//!
//! The legacy JSONL `Store::append` flushes a line but never calls `fsync`,
//! and does not fsync the parent directory when the journal file is created.
//! A flush only hands bytes to the OS page cache: a crash or power loss can
//! still lose an acknowledged append, or lose a freshly created file's
//! directory entry. This `std`-only module supplies the missing primitives:
//!
//! * [`DurabilityMode`] — `best_effort`, `sync_data`, or `sync_all`;
//! * [`separate_torn_tail`] — terminate an unterminated trailing fragment
//!   before a new record so the next valid JSON line is never merged into it;
//! * [`append_durable`] — write one framed line, flush, `fsync` the file
//!   according to the mode, and `fsync` the parent directory on creation;
//! * [`complete_lines`] / [`torn_tail_bytes`] — pure framing checks for
//!   recovery, so readers never interpret a torn tail as a valid record.
//!
//! This does NOT serialize independent `Store` instances or OS processes:
//! cross-process rotation/append races remain a separate concern, and no
//! claim of power-loss durability is made unless `sync_all` is configured
//! and the underlying filesystem honours it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Whether an acknowledged append is synced to stable storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurabilityMode {
    /// Flush to the OS page cache only (legacy best-effort behaviour).
    BestEffort,
    /// `File::sync_data()` after each append, plus directory fsync on create.
    SyncData,
    /// `File::sync_all()` after each append, plus directory fsync on create.
    SyncAll,
}

impl DurabilityMode {
    /// Strict config parser. Unknown values are refused, never downgraded.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "best_effort" => Some(DurabilityMode::BestEffort),
            "sync_data" => Some(DurabilityMode::SyncData),
            "sync_all" => Some(DurabilityMode::SyncAll),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DurabilityMode::BestEffort => "best_effort",
            DurabilityMode::SyncData => "sync_data",
            DurabilityMode::SyncAll => "sync_all",
        }
    }

    pub fn is_durable(self) -> bool {
        !matches!(self, DurabilityMode::BestEffort)
    }
}

/// A clustered non-paper deployment tried to acknowledge money-journal
/// appends without `fsync` (`docs/KNOWN-LIMITATIONS.md` #29/#30).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurabilityPolicyViolation {
    /// `best_effort` on a clustered simulate/live deployment: a crash can
    /// silently drop dead-letter or intent-journal entries.
    UnsyncedJournalOnClusteredNonPaper,
}

impl std::fmt::Display for DurabilityPolicyViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsyncedJournalOnClusteredNonPaper => f.write_str(
                "storage.jsonl_durability = 'best_effort' is refused for clustered \
                 simulate/live; configure sync_data or sync_all",
            ),
        }
    }
}

impl std::error::Error for DurabilityPolicyViolation {}

/// Fail-closed startup policy: `best_effort` is allowed only for single-node
/// or paper deployments. A clustered simulate/live deployment parks real
/// money-failure dead letters in JSONL, so an unsynced append could lose the
/// only record of a failed trade/position/OMS write on power loss.
pub fn check_startup_durability_policy(
    mode: DurabilityMode,
    clustered: bool,
    paper: bool,
) -> Result<(), DurabilityPolicyViolation> {
    if !mode.is_durable() && clustered && !paper {
        Err(DurabilityPolicyViolation::UnsyncedJournalOnClusteredNonPaper)
    } else {
        Ok(())
    }
}

/// What one durable append actually accomplished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendReport {
    pub bytes_written: u64,
    pub torn_tail_separated: bool,
    pub data_fsynced: bool,
    pub dir_fsynced: bool,
}

/// Fsync a directory so a newly created journal filename survives a crash.
pub fn sync_parent_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// If `file` ends with an unterminated fragment, append `'\n'` to isolate it.
/// Returns whether a separator was written.
pub fn separate_torn_tail(file: &mut File) -> io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(false);
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(true)
}

/// Append one framed JSONL line with the configured fsync discipline.
///
/// `dir_needs_sync` must be `true` when the journal file was just created.
/// Rejects empty lines or embedded newlines/CR so framing can never be
/// corrupted by the writer itself.
pub fn append_durable(
    file: &mut File,
    dir: &Path,
    line: &str,
    mode: DurabilityMode,
    dir_needs_sync: bool,
) -> io::Result<AppendReport> {
    validate_line(line)?;
    let torn_tail_separated = separate_torn_tail(file)?;
    file.seek(SeekFrom::End(0))?;
    let payload = line.as_bytes();
    file.write_all(payload)?;
    file.write_all(b"\n")?;
    file.flush()?;
    let data_fsynced = match mode {
        DurabilityMode::BestEffort => false,
        DurabilityMode::SyncData => {
            file.sync_data()?;
            true
        }
        DurabilityMode::SyncAll => {
            file.sync_all()?;
            true
        }
    };
    let dir_fsynced = if dir_needs_sync && mode.is_durable() {
        sync_parent_dir(dir)?;
        true
    } else {
        false
    };
    Ok(AppendReport {
        bytes_written: (payload.len() + 1) as u64,
        torn_tail_separated,
        data_fsynced,
        dir_fsynced,
    })
}

/// Reject lines that would corrupt the JSONL framing.
pub fn validate_line(line: &str) -> io::Result<()> {
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "jsonl line must be non-empty and contain no newline or carriage return",
        ));
    }
    Ok(())
}

/// Convenience for opening a journal path and appending one durable line.
/// Validates the line BEFORE creating the file so a bad frame leaves no file.
pub fn durable_append_line(
    path: &Path,
    line: &str,
    mode: DurabilityMode,
) -> io::Result<AppendReport> {
    validate_line(line)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let dir_needs_sync = !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    append_durable(&mut file, dir, line, mode, dir_needs_sync)
}

/// Pure framing: every NEWLINE-TERMINATED non-empty line, in order. A final
/// unterminated fragment (a torn tail) is never yielded as a line; a torn tail
/// that was separated by [`separate_torn_tail`] becomes its own terminated
/// line, which the JSON reader skips as corrupt rather than merging with the
/// next record.
pub fn complete_lines(raw: &[u8]) -> Vec<Vec<u8>> {
    let mut parts: Vec<&[u8]> = raw.split(|b| *b == b'\n').collect();
    parts.pop(); // drop the trailing (unterminated) segment, if any
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// Byte length of the trailing unterminated fragment (0 when the file ends
/// with `'\n'` or is empty).
pub fn torn_tail_bytes(raw: &[u8]) -> usize {
    if raw.is_empty() || raw.last() == Some(&b'\n') {
        0
    } else {
        raw.iter()
            .rposition(|b| *b == b'\n')
            .map_or(raw.len(), |p| raw.len() - p - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(label: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "jsonl-durability-{}-{}-{}",
            label,
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn durability_mode_parsing_is_strict() {
        assert_eq!(
            DurabilityMode::parse("best_effort"),
            Some(DurabilityMode::BestEffort)
        );
        assert_eq!(
            DurabilityMode::parse("SYNC_DATA"),
            Some(DurabilityMode::SyncData)
        );
        assert_eq!(
            DurabilityMode::parse(" sync_all "),
            Some(DurabilityMode::SyncAll)
        );
        assert_eq!(DurabilityMode::parse("fsync"), None);
        assert_eq!(DurabilityMode::parse(""), None);
        assert!(!DurabilityMode::BestEffort.is_durable());
        assert!(DurabilityMode::SyncData.is_durable());
        assert!(DurabilityMode::SyncAll.is_durable());
        assert_eq!(DurabilityMode::SyncAll.as_str(), "sync_all");
    }

    #[test]
    fn complete_lines_never_yield_a_torn_tail() {
        let raw = b"{\"n\":1}\n{\"n\":2}\n{\"n\":3";
        let lines = complete_lines(raw);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], b"{\"n\":1}");
        assert_eq!(lines[1], b"{\"n\":2}");
        assert_eq!(torn_tail_bytes(raw), b"{\"n\":3".len());
    }

    #[test]
    fn torn_tail_bytes_handles_boundaries() {
        assert_eq!(torn_tail_bytes(b""), 0);
        assert_eq!(torn_tail_bytes(b"a\n"), 0);
        assert_eq!(torn_tail_bytes(b"a"), 1);
        assert_eq!(torn_tail_bytes(b"\ntorn-fragment"), 13);
        assert_eq!(torn_tail_bytes(b"{\"id\":\"x\"}"), 10);
    }

    #[test]
    fn torn_tail_is_separated_before_the_next_record() {
        let dir = scratch_dir("torn");
        let path = dir.join("trades.jsonl");
        std::fs::write(&path, b"{\"id\":1}\n{\"id\":2").unwrap();
        let report = durable_append_line(&path, "{\"id\":3}", DurabilityMode::SyncAll).unwrap();
        assert!(report.torn_tail_separated);
        assert!(report.data_fsynced);
        assert_eq!(report.bytes_written, 9);
        let raw = std::fs::read(&path).unwrap();
        let lines = complete_lines(&raw);
        // The old torn fragment is isolated as its own corrupt line; the next
        // complete JSON record is NOT merged into it and is recoverable.
        assert_eq!(
            lines,
            vec![
                b"{\"id\":1}".to_vec(),
                b"{\"id\":2".to_vec(),
                b"{\"id\":3}".to_vec(),
            ]
        );
        assert_eq!(
            valid_records(&lines),
            vec![b"{\"id\":1}".to_vec(), b"{\"id\":3}".to_vec()]
        );
        assert_eq!(torn_tail_bytes(&raw), 0);
    }

    #[test]
    fn newline_terminated_file_needs_no_separator() {
        let dir = scratch_dir("clean");
        let path = dir.join("events.jsonl");
        std::fs::write(&path, b"{\"id\":1}\n").unwrap();
        let report = durable_append_line(&path, "{\"id\":2}", DurabilityMode::SyncData).unwrap();
        assert!(!report.torn_tail_separated);
        assert!(report.data_fsynced);
        assert_eq!(complete_lines(&std::fs::read(&path).unwrap()).len(), 2);
    }

    #[test]
    fn empty_file_needs_no_separator_and_syncs_dir_on_creation() {
        let dir = scratch_dir("create");
        let path = dir.join("positions.jsonl");
        let report = durable_append_line(&path, "{\"id\":1}", DurabilityMode::SyncAll).unwrap();
        assert!(!report.torn_tail_separated);
        assert!(report.data_fsynced);
        assert!(report.dir_fsynced);
        assert_eq!(
            complete_lines(&std::fs::read(&path).unwrap()),
            vec![b"{\"id\":1}".to_vec()]
        );
    }

    #[test]
    fn creating_a_second_file_also_syncs_its_parent_dir() {
        let dir = scratch_dir("create-two");
        let a = dir.join("a.jsonl");
        let b = dir.join("b.jsonl");
        assert!(
            durable_append_line(&a, "1", DurabilityMode::SyncData)
                .unwrap()
                .dir_fsynced
        );
        assert!(
            durable_append_line(&b, "2", DurabilityMode::SyncData)
                .unwrap()
                .dir_fsynced
        );
        sync_parent_dir(&dir).expect("directory fsync succeeds");
    }

    #[test]
    fn best_effort_reports_no_fsync() {
        let dir = scratch_dir("best-effort");
        let path = dir.join("events.jsonl");
        let report =
            durable_append_line(&path, "{\"ok\":true}", DurabilityMode::BestEffort).unwrap();
        assert_eq!(
            report,
            AppendReport {
                bytes_written: 12,
                torn_tail_separated: false,
                data_fsynced: false,
                dir_fsynced: false,
            }
        );
        assert_eq!(complete_lines(&std::fs::read(&path).unwrap()).len(), 1);
    }

    #[test]
    fn malformed_framing_is_rejected_before_any_write() {
        let dir = scratch_dir("framing");
        let path = dir.join("trades.jsonl");
        for bad in ["", "a\nb", "a\rb", "a\n"] {
            assert_eq!(
                durable_append_line(&path, bad, DurabilityMode::SyncAll)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(!path.exists());
    }

    #[test]
    fn repeated_appends_preserve_order_and_completeness() {
        let dir = scratch_dir("order");
        let path = dir.join("trades.jsonl");
        for n in 0..25 {
            durable_append_line(&path, &format!("{{\"n\":{n}}}"), DurabilityMode::SyncAll).unwrap();
        }
        let lines = complete_lines(&std::fs::read(&path).unwrap());
        assert_eq!(lines.len(), 25);
        for (n, line) in lines.iter().enumerate() {
            assert_eq!(line, format!("{{\"n\":{n}}}").as_bytes());
        }
    }

    #[test]
    fn torn_tail_after_complete_records_is_isolated_without_losing_earlier_lines() {
        let dir = scratch_dir("mixed");
        let path = dir.join("events.jsonl");
        durable_append_line(&path, "{\"n\":1}", DurabilityMode::SyncAll).unwrap();
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            f.write_all(b"{\"n\":2").unwrap();
            f.sync_all().unwrap();
        }
        durable_append_line(&path, "{\"n\":3}", DurabilityMode::SyncAll).unwrap();
        let lines = complete_lines(&std::fs::read(&path).unwrap());
        assert_eq!(
            valid_records(&lines),
            vec![b"{\"n\":1}".to_vec(), b"{\"n\":3}".to_vec()]
        );
    }

    /// Minimal framing-level validity check used by tests (the production
    /// reader uses `serde_json::from_str` and skips corrupt lines).
    fn valid_records(lines: &[Vec<u8>]) -> Vec<Vec<u8>> {
        lines
            .iter()
            .filter(|l| l.starts_with(b"{") && l.ends_with(b"}"))
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonlDurabilityViolation {
    /// A required framing/fsync contract needle is missing.
    MissingContract(&'static str),
}

impl std::fmt::Display for JsonlDurabilityViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "JSONL durability contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for JsonlDurabilityViolation {}

/// Pin the measured #30 chain: `StorageConfig::jsonl_durability` is parsed
/// fail-closed, torn tails are separated before new records, file + parent-dir
/// fsync follow the chosen mode, and the dead-letter file stays separate.
pub fn verify_jsonl_durability_source(
    storage_src: &str,
    durability_src: &str,
    config_src: &str,
    main_src: &str,
) -> Result<(), JsonlDurabilityViolation> {
    for needle in [
        "DurabilityMode::parse(&cfg.jsonl_durability)",
        "crate::storage_durability::validate_line(&line)?",
        "last[0] != b'\\n'",
        "file.sync_data().await?",
        "file.sync_all().await?",
        "sync_parent_dir(&self.dir)?",
        "pub const DEAD_LETTER_FILE",
    ] {
        if !storage_src.contains(needle) {
            return Err(JsonlDurabilityViolation::MissingContract(needle));
        }
    }
    for needle in [
        "pub fn parse(",
        "BestEffort",
        "SyncData",
        "SyncAll",
        "pub fn validate_line",
        "pub fn separate_torn_tail",
        "pub fn sync_parent_dir",
        "pub fn complete_lines",
        "pub fn torn_tail_bytes",
        "pub fn append_durable",
        "pub fn check_startup_durability_policy(",
        "UnsyncedJournalOnClusteredNonPaper",
    ] {
        if !durability_src.contains(needle) {
            return Err(JsonlDurabilityViolation::MissingContract(needle));
        }
    }
    for needle in [
        "check_startup_durability_policy(",
        "clustered simulate/live",
    ] {
        if !config_src.contains(needle) {
            return Err(JsonlDurabilityViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_jsonl_durability_source(") {
        return Err(JsonlDurabilityViolation::MissingContract(
            "verify_jsonl_durability_source(",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/").to_string() + rel)
            .expect("source readable")
    }

    #[test]
    fn production_jsonl_durability_chain_holds() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .expect("main.rs readable");
        assert_eq!(
            verify_jsonl_durability_source(
                &read("storage.rs"),
                &read("storage_durability.rs"),
                &read("config.rs"),
                &main
            ),
            Ok(())
        );
    }

    #[test]
    fn missing_torn_tail_separator_is_refused() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        let bad = read("storage.rs").replace("last[0] != b'\\n'", "false");
        assert_eq!(
            verify_jsonl_durability_source(
                &bad,
                &read("storage_durability.rs"),
                &read("config.rs"),
                &main,
            ),
            Err(JsonlDurabilityViolation::MissingContract(
                "last[0] != b'\\n'"
            ))
        );
    }

    #[test]
    fn missing_parent_dir_fsync_is_refused() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        let bad = read("storage.rs").replace("sync_parent_dir(&self.dir)?;", "");
        assert_eq!(
            verify_jsonl_durability_source(
                &bad,
                &read("storage_durability.rs"),
                &read("config.rs"),
                &main,
            ),
            Err(JsonlDurabilityViolation::MissingContract(
                "sync_parent_dir(&self.dir)?"
            ))
        );
    }

    #[test]
    fn clustered_nons_paper_durability_gate_is_required() {
        let main = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/main.rs"
        ))
        .unwrap();
        let bad = read("config.rs").replace("check_startup_durability_policy(", "");
        assert_eq!(
            verify_jsonl_durability_source(
                &read("storage.rs"),
                &read("storage_durability.rs"),
                &bad,
                &main,
            ),
            Err(JsonlDurabilityViolation::MissingContract(
                "check_startup_durability_policy("
            ))
        );
    }

    #[test]
    fn startup_policy_refuses_unsynced_clustered_non_paper() {
        assert_eq!(
            check_startup_durability_policy(DurabilityMode::BestEffort, true, false),
            Err(DurabilityPolicyViolation::UnsyncedJournalOnClusteredNonPaper)
        );
        assert!(
            DurabilityPolicyViolation::UnsyncedJournalOnClusteredNonPaper
                .to_string()
                .contains("sync_data or sync_all")
        );
    }

    #[test]
    fn durable_modes_and_single_node_or_paper_are_allowed() {
        for mode in [DurabilityMode::SyncData, DurabilityMode::SyncAll] {
            for (clustered, paper) in [(true, false), (true, true), (false, false)] {
                assert_eq!(
                    check_startup_durability_policy(mode, clustered, paper),
                    Ok(())
                );
            }
        }
        assert_eq!(
            check_startup_durability_policy(DurabilityMode::BestEffort, false, false),
            Ok(())
        );
        assert_eq!(
            check_startup_durability_policy(DurabilityMode::BestEffort, true, true),
            Ok(())
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(JsonlDurabilityViolation::MissingContract("x")
            .to_string()
            .contains("JSONL durability"));
    }
}

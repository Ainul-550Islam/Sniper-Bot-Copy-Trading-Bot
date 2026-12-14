//! Watch-list import: text lines → validated `wallet_tracker` entries.
//!
//! Format (one wallet per line):
//!
//! ```text
//! # comment lines and blank lines are ignored
//! 9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin            <- wallet only
//! 7YttLkHDoNj9wyDur5aqMzxjt6UKa4F8mE4gY6v6XH6a, whale-1    <- wallet, label
//! ```
//!
//! Honesty rules:
//! * an invalid line is an ERROR with its line number and reason — never a
//!   silent skip (a typo'd address must not vanish from an import audit);
//! * a duplicate wallet keeps the FIRST entry and is counted, so the report
//!   says what happened instead of quietly double-following;
//! * the entry count is capped; lines beyond the cap are explicit errors,
//!   not a silent truncation;
//! * every accepted entry is provenance-tagged `import` — the tracker row
//!   keeps that source even after later edits (0084).
//!
//! This module only PARSES and VALIDATES. Persisting goes through the
//! tenant-scoped `wallet_tracker` repository, which enforces RLS.

use std::str::FromStr;

use solana_sdk::pubkey::Pubkey;

/// One validated import entry, ready for `wallet_tracker` upsert with
/// `source = 'import'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEntry {
    /// Canonical base58 address (re-serialized from the parsed key).
    pub wallet: String,
    /// Optional human label (trimmed; empty labels are refused).
    pub label: Option<String>,
}

/// A rejected line: 1-based line number + a stable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    /// 1-based source line number (0 for a whole-import refusal).
    pub line: usize,
    /// Stable refusal reason.
    pub reason: ImportErrorReason,
    /// The trimmed offending line, for the audit report.
    pub text: String,
}

/// Why an import line was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportErrorReason {
    /// Not a 32-byte base58 Solana address.
    InvalidAddress,
    /// More than one comma: the format is `wallet[,label]`.
    TooManyFields,
    /// A label was present but empty after trimming.
    EmptyLabel,
    /// The import exceeded its entry cap.
    CapacityExceeded,
}

impl ImportErrorReason {
    /// Stable machine-readable reason id.
    pub fn as_str(&self) -> &'static str {
        match self {
            ImportErrorReason::InvalidAddress => "invalid_address",
            ImportErrorReason::TooManyFields => "too_many_fields",
            ImportErrorReason::EmptyLabel => "empty_label",
            ImportErrorReason::CapacityExceeded => "capacity_exceeded",
        }
    }
}

/// The full outcome of an import parse. `entries` are in file order,
/// deduplicated; `errors` are in line order; `duplicates` counts repeated
/// wallets (first entry wins, including its label).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Accepted entries in file order, deduplicated (first wins).
    pub entries: Vec<ImportEntry>,
    /// Rejected lines in line order, each with number and reason.
    pub errors: Vec<ImportError>,
    /// Repeated wallets skipped after the first entry.
    pub duplicates: usize,
}

impl ImportReport {
    /// True when nothing was rejected and nothing was duplicated.
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.duplicates == 0
    }
}

/// Parse a watch-list import. `max_entries` must be >= 1 (a zero cap refuses
/// the whole import as a configuration error, reported on line 0).
pub fn parse_watchlist(text: &str, max_entries: usize) -> ImportReport {
    let mut report = ImportReport::default();
    if max_entries == 0 {
        report.errors.push(ImportError {
            line: 0,
            reason: ImportErrorReason::CapacityExceeded,
            text: "max_entries = 0".into(),
        });
        return report;
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split(',');
        let wallet_raw = parts.next().unwrap_or("").trim();
        let label_raw = parts.next().map(str::trim);
        if parts.next().is_some() {
            report.errors.push(ImportError {
                line: line_no,
                reason: ImportErrorReason::TooManyFields,
                text: line.to_string(),
            });
            continue;
        }
        let key = match Pubkey::from_str(wallet_raw) {
            Ok(key) => key,
            Err(_) => {
                report.errors.push(ImportError {
                    line: line_no,
                    reason: ImportErrorReason::InvalidAddress,
                    text: line.to_string(),
                });
                continue;
            }
        };
        let label = match label_raw {
            None => None,
            Some("") => {
                report.errors.push(ImportError {
                    line: line_no,
                    reason: ImportErrorReason::EmptyLabel,
                    text: line.to_string(),
                });
                continue;
            }
            Some(l) => Some(l.to_string()),
        };
        let wallet = key.to_string();
        if !seen.insert(wallet.clone()) {
            report.duplicates += 1;
            continue;
        }
        if report.entries.len() >= max_entries {
            report.errors.push(ImportError {
                line: line_no,
                reason: ImportErrorReason::CapacityExceeded,
                text: line.to_string(),
            });
            continue;
        }
        report.entries.push(ImportEntry { wallet, label });
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u8) -> String {
        Pubkey::new_from_array([n; 32]).to_string()
    }

    #[test]
    fn parses_wallets_labels_comments_and_blanks() {
        let text = format!("# watch list\n\n{}\n{}, whale-1\n", addr(1), addr(2));
        let report = parse_watchlist(&text, 10);
        assert!(report.is_clean());
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.entries[0].wallet, addr(1));
        assert_eq!(report.entries[0].label, None);
        assert_eq!(report.entries[1].label.as_deref(), Some("whale-1"));
    }

    #[test]
    fn invalid_addresses_are_errors_with_line_numbers() {
        let text = format!("{}\nnot-a-key\n{}\n", addr(1), addr(2));
        let report = parse_watchlist(&text, 10);
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].line, 2);
        assert_eq!(report.errors[0].reason, ImportErrorReason::InvalidAddress);
        assert!(!report.is_clean());
    }

    #[test]
    fn duplicates_keep_the_first_entry_and_are_counted() {
        let text = format!("{}, first\n{}, second\n", addr(1), addr(1));
        let report = parse_watchlist(&text, 10);
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].label.as_deref(), Some("first"));
        assert_eq!(report.duplicates, 1);
        assert!(report.errors.is_empty());
    }

    #[test]
    fn extra_fields_and_empty_labels_are_refused() {
        let text = format!("{}, a, b\n{},\n", addr(1), addr(2));
        let report = parse_watchlist(&text, 10);
        assert!(report.entries.is_empty());
        assert_eq!(report.errors.len(), 2);
        assert_eq!(report.errors[0].reason, ImportErrorReason::TooManyFields);
        assert_eq!(report.errors[1].reason, ImportErrorReason::EmptyLabel);
    }

    #[test]
    fn the_cap_is_explicit_not_a_silent_truncation() {
        let text = format!("{}\n{}\n{}\n", addr(1), addr(2), addr(3));
        let report = parse_watchlist(&text, 2);
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].line, 3);
        assert_eq!(report.errors[0].reason, ImportErrorReason::CapacityExceeded);
    }

    #[test]
    fn a_zero_cap_refuses_the_whole_import() {
        let report = parse_watchlist(&addr(1), 0);
        assert!(report.entries.is_empty());
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].reason, ImportErrorReason::CapacityExceeded);
    }

    #[test]
    fn empty_input_is_a_clean_empty_report() {
        let report = parse_watchlist("# nothing here\n\n", 10);
        assert!(report.is_clean());
        assert!(report.entries.is_empty());
    }

    #[test]
    fn addresses_are_canonicalized_through_the_parsed_key() {
        // Leading/trailing whitespace around a valid key is trimmed, and the
        // stored form is the canonical re-serialization.
        let text = format!("  {}  , spaced label \n", addr(7));
        let report = parse_watchlist(&text, 10);
        assert!(report.is_clean());
        assert_eq!(report.entries[0].wallet, addr(7));
        assert_eq!(report.entries[0].label.as_deref(), Some("spaced label"));
    }
}

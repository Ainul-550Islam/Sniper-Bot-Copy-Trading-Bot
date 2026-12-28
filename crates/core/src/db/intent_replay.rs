//! Exact intent-payload comparison and 64-bit advisory-lock identity
//! (`docs/KNOWN-LIMITATIONS.md` #34).
//!
//! Two distinct defects were recorded against the write-ahead intent journal
//! and tenant advisory locks:
//!
//! 1. `execution_intents` is keyed by `(organization_id, intent_id)` and the
//!    old `INSERT … ON CONFLICT DO NOTHING` silently ignored a reused ID even
//!    when the incoming economic payload (module, symbol, wallet, side, qty)
//!    was DIFFERENT. A replay of the same intent is benign; an aliased intent
//!    with different economics must be refused as a conflict.
//! 2. Advisory locks first used one 32-bit `hashtext(tenant || purpose)`,
//!    so unrelated tenants/purposes could contend. The two-key form
//!    `(hashtext(prefix || org), hashtext(purpose))` compares a 64-bit pair.
//!
//! This module is `std`-only: the admission decision and the exact lock
//! identity are tested standalone with real assertions, including a real
//! 32-bit FNV-1a collision witness demonstrating why the 64-bit pair matters.
//! The SQL constants below are the exact statements used by
//! `IntentRepo::record_checked` to serialize insert and conflict checks.

/// The economic identity of a pre-broadcast intent. Every field is compared
/// verbatim (after trimming surrounding whitespace); no silent numeric or
/// case normalization is applied to money-bearing fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentPayload {
    pub module: String,
    pub symbol: String,
    pub wallet: String,
    pub side: String,
    /// Human-readable quantity (string keeps token decimals out of the schema).
    pub qty: String,
}

impl IntentPayload {
    pub fn new(
        module: impl Into<String>,
        symbol: impl Into<String>,
        wallet: impl Into<String>,
        side: impl Into<String>,
        qty: impl Into<String>,
    ) -> Self {
        Self {
            module: module.into().trim().to_string(),
            symbol: symbol.into().trim().to_string(),
            wallet: wallet.into().trim().to_string(),
            side: side.into().trim().to_string(),
            qty: qty.into().trim().to_string(),
        }
    }

    /// Field names that actually differ, for an auditable refusal message.
    /// Never includes signatures, keys, or secrets.
    pub fn diff_fields(&self, other: &Self) -> Vec<&'static str> {
        let mut diffs = Vec::new();
        if self.module != other.module {
            diffs.push("module");
        }
        if self.symbol != other.symbol {
            diffs.push("symbol");
        }
        if self.wallet != other.wallet {
            diffs.push("wallet");
        }
        if self.side != other.side {
            diffs.push("side");
        }
        if self.qty != other.qty {
            diffs.push("qty");
        }
        diffs
    }
}

/// What a reused `intent_id` means relative to its already-journaled row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayOutcome {
    /// No existing row: safe to journal.
    Insert,
    /// Same economic payload: idempotent retry, preserve original row.
    IdenticalReplay,
    /// Same ID, different economics: refuse; never silently ignore.
    PayloadConflict,
}

/// Compare an existing journaled payload against an incoming attempt.
pub fn classify_replay(existing: &IntentPayload, incoming: &IntentPayload) -> ReplayOutcome {
    if existing == incoming {
        ReplayOutcome::IdenticalReplay
    } else {
        ReplayOutcome::PayloadConflict
    }
}

/// Admission decision for one `(organization_id, intent_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentAdmission {
    Insert,
    AcceptIdempotentReplay,
}

/// A refused aliased intent, carrying only field names that differed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentReplayConflict {
    pub differing_fields: Vec<&'static str>,
}

/// Wire-safe decision used by `IntentRepo::record_checked` after reading any
/// existing row `FOR UPDATE`. `Ok(_)` allows the caller to proceed;
/// `Err(_)` must abort before any broadcast future is polled.
pub fn admit_intent(
    existing: Option<&IntentPayload>,
    incoming: &IntentPayload,
) -> Result<IntentAdmission, IntentReplayConflict> {
    match existing {
        None => Ok(IntentAdmission::Insert),
        Some(row) => match classify_replay(row, incoming) {
            ReplayOutcome::IdenticalReplay => Ok(IntentAdmission::AcceptIdempotentReplay),
            ReplayOutcome::PayloadConflict => Err(IntentReplayConflict {
                differing_fields: row.diff_fields(incoming),
            }),
            ReplayOutcome::Insert => unreachable!("an existing payload cannot be absent"),
        },
    }
}

/// Deterministic, non-cryptographic 64-bit FNV-1a digest over length-prefixed
/// fields. Used ONLY as a correlation hint for logs/alerts: authoritative
/// replay safety is exact field equality in [`classify_replay`].
pub fn payload_digest(p: &IntentPayload) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for field in [
        p.module.as_str(),
        p.symbol.as_str(),
        p.wallet.as_str(),
        p.side.as_str(),
        p.qty.as_str(),
    ] {
        hash = fnv1a_64(hash, &(field.len() as u64).to_le_bytes());
        hash = fnv1a_64(hash, field.as_bytes());
    }
    hash
}

fn fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn fnv1a_32(mut hash: u32, bytes: &[u8]) -> u32 {
    for b in bytes {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// The exact two strings hashed into the 64-bit advisory-lock pair
/// `(hashtext(first), hashtext(second))`.
pub fn tenant_lock_identity(
    prefix: &str,
    organization_id: &str,
    purpose: &str,
) -> (String, String) {
    (
        format!("{prefix}{organization_id}"),
        purpose.trim().to_ascii_lowercase(),
    )
}

/// Witness helper: the legacy single-32-bit-key space folded tenant and
/// purpose together. Kept for tests so the collision demonstration uses the
/// same truncation width as PostgreSQL's `hashtext`.
pub fn legacy_single_lock_key(prefix: &str, organization_id: &str, purpose: &str) -> u32 {
    let (first, second) = tenant_lock_identity(prefix, organization_id, purpose);
    fnv1a_32(0x811c_9dc5, format!("{first}:{second}").as_bytes())
}

/// Serialize insert and conflict inspection inside one transaction so a
/// concurrent attempt cannot race between the read and the insert.
pub const SQL_SELECT_INTENT_FOR_UPDATE: &str = "\
SELECT module, symbol, wallet, side, qty
  FROM execution_intents
 WHERE organization_id = $1 AND intent_id = $2
 FOR UPDATE";

pub const SQL_INSERT_INTENT: &str = "\
INSERT INTO execution_intents
       (organization_id, intent_id, module, symbol, wallet, side, qty)
VALUES ($1, $2, $3, $4, $5, $6, $7)";

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> IntentPayload {
        IntentPayload::new("copy", "SOL", "Wallet111", "buy", "1.25")
    }

    #[test]
    fn fresh_intent_is_admitted() {
        assert_eq!(admit_intent(None, &payload()), Ok(IntentAdmission::Insert));
        assert_eq!(
            classify_replay(&payload(), &payload()),
            ReplayOutcome::IdenticalReplay
        );
    }

    #[test]
    fn identical_replay_preserves_original_row() {
        assert_eq!(
            admit_intent(Some(&payload()), &payload()),
            Ok(IntentAdmission::AcceptIdempotentReplay)
        );
    }

    #[test]
    fn surrounding_whitespace_does_not_create_a_false_conflict() {
        let incoming = IntentPayload::new(" copy ", " SOL ", " Wallet111 ", " buy ", " 1.25 ");
        assert_eq!(
            admit_intent(Some(&payload()), &incoming),
            Ok(IntentAdmission::AcceptIdempotentReplay)
        );
        assert_eq!(payload_digest(&payload()), payload_digest(&incoming));
    }

    #[test]
    fn changing_each_economic_field_is_refused() {
        let base = payload();
        let cases = [
            ("copy2", "SOL", "Wallet111", "buy", "1.25", "module"),
            ("copy", "USDC", "Wallet111", "buy", "1.25", "symbol"),
            ("copy", "SOL", "Wallet222", "buy", "1.25", "wallet"),
            ("copy", "SOL", "Wallet111", "sell", "1.25", "side"),
            ("copy", "SOL", "Wallet111", "buy", "2.50", "qty"),
        ];
        for (module, symbol, wallet, side, qty, expected) in cases {
            let incoming = IntentPayload::new(module, symbol, wallet, side, qty);
            assert_eq!(
                classify_replay(&base, &incoming),
                ReplayOutcome::PayloadConflict
            );
            let err = admit_intent(Some(&base), &incoming)
                .expect_err("different economics under the same intent ID must be refused");
            assert_eq!(err.differing_fields, vec![expected]);
        }
    }

    #[test]
    fn wallet_and_symbol_case_are_not_silently_normalized() {
        let base = payload();
        for incoming in [
            IntentPayload::new("copy", "sol", "Wallet111", "buy", "1.25"),
            IntentPayload::new("copy", "SOL", "wallet111", "buy", "1.25"),
        ] {
            assert_eq!(
                classify_replay(&base, &incoming),
                ReplayOutcome::PayloadConflict,
                "a case difference in wallet/symbol is a different account or mint"
            );
        }
    }

    #[test]
    fn multi_field_conflict_reports_every_difference() {
        let incoming = IntentPayload::new("sniper", "USDC", "Wallet222", "sell", "9");
        let err = admit_intent(Some(&payload()), &incoming).unwrap_err();
        assert_eq!(
            err.differing_fields,
            vec!["module", "symbol", "wallet", "side", "qty"]
        );
    }

    #[test]
    fn digest_is_deterministic_and_separates_fields() {
        assert_eq!(payload_digest(&payload()), payload_digest(&payload()));
        assert_ne!(
            payload_digest(&payload()),
            payload_digest(&IntentPayload::new(
                "copy",
                "SOLWallet111buy",
                "1.25",
                "",
                ""
            ))
        );
    }

    #[test]
    fn advisory_lock_pair_separates_tenants_and_purposes() {
        let a = tenant_lock_identity("sniper-tenant-lock:", "org-A", "recon");
        let b = tenant_lock_identity("sniper-tenant-lock:", "org-B", "recon");
        let c = tenant_lock_identity("sniper-tenant-lock:", "org-A", "recovery-sweep");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(a.0, b.0, "first 32-bit key carries tenant identity");
        assert_eq!(b.1, a.1, "same purpose shares the second key");
        assert_ne!(a.1, c.1, "different purposes have different second keys");
    }

    #[test]
    fn purpose_normalization_prevents_forked_lock_keys() {
        assert_eq!(
            tenant_lock_identity("sniper-tenant-lock:", "org-A", " Recovery-Sweep "),
            tenant_lock_identity("sniper-tenant-lock:", "org-A", "recovery-sweep")
        );
    }

    #[test]
    fn real_32_bit_collision_witness_is_separated_by_the_64_bit_pair() {
        // Find two distinct (tenant, purpose) inputs that collide in a single
        // 32-bit key space. This is a REAL collision witness for the legacy
        // single-key form, not a synthetic constant.
        type LockProbe = (String, &'static str);
        let prefix = "sniper-tenant-lock:";
        let mut seen = std::collections::HashMap::<u32, LockProbe>::new();
        let mut witness: Option<(LockProbe, LockProbe)> = None;
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..300_000u32 {
            // Pseudo-random UUID-shaped tenant IDs, as PostgreSQL would see.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let org = format!("{:032x}", state);
            let h = legacy_single_lock_key(prefix, &org, "recovery-sweep");
            if let Some(prev) = seen.insert(h, (org.clone(), "recovery-sweep")) {
                if prev.0 != org {
                    witness = Some((prev, (org, "recovery-sweep")));
                    break;
                }
            }
        }
        let (left, right) = witness.expect("a 32-bit collision exists within 300k probes");
        assert_ne!(left.0, right.0);
        assert_eq!(
            legacy_single_lock_key(prefix, &left.0, left.1),
            legacy_single_lock_key(prefix, &right.0, right.1),
            "legacy single-key form collides"
        );
        assert_ne!(
            tenant_lock_identity(prefix, &left.0, left.1),
            tenant_lock_identity(prefix, &right.0, right.1),
            "64-bit pair keeps the two unrelated tenants distinct"
        );
    }

    #[test]
    fn sql_reads_for_update_and_inserts_without_ignoring_conflicts() {
        assert!(SQL_SELECT_INTENT_FOR_UPDATE.contains("FOR UPDATE"));
        assert!(SQL_INSERT_INTENT.starts_with("INSERT INTO execution_intents"));
        assert!(!SQL_INSERT_INTENT.contains("DO NOTHING"));
    }
}

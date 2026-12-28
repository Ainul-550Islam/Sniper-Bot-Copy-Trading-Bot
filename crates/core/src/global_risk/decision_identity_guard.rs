//! Injective, replica- and tenant-scoped global risk decision identity (#45).
//!
//! `decision_id` is the durable journal key for a portfolio-level risk
//! decision and the reservation id for the resulting entry lease. Two earlier
//! defects are closed here:
//!
//! 1. `v1` omitted the replica and organization, so two replicas deciding the
//!    same request at the same millisecond and local sequence produced ONE id
//!    and overwrote each other's journal row. `decision.rs` now uses `v3`
//!    and hashes the replica id, an explicit tenant-presence tag, and the
//!    organization alongside the request identity and timestamp/sequence.
//! 2. `v2` joined those fields with bare `|` separators. Because replica ids,
//!    wallets, strategies and asset labels are strings that may themselves
//!    contain `|`, two *different* identities serialized to the same byte
//!    stream (e.g. replica `"a|b"`, org `"c"` vs replica `"a"`, org `"b|c"`).
//!    A hash-input collision is a journal-key collision: one decision can
//!    overwrite another replica's or tenant's capacity record.
//!
//! This std-only guard owns the length-prefixed canonical encoding used by
//! production `decision_id`, proves it is injective (with a round-trip
//! decoder), and asserts the production source actually uses it.

use std::fmt;

/// Version tag baked into every decision id. `v3` switched from `|`-joined
/// fields to injective length-prefixed encoding; `v2` added the replica and
/// acting organization, `v1` had neither.
pub const DECISION_ID_VERSION: &str = "global-risk-decision-v3";

/// Prefix of the truncated SHA-256 hex digest.
pub const DECISION_ID_PREFIX: &str = "grd_";

/// Field count of the canonical decision identity input:
/// version, replica, org presence, org, module, venue, wallet, strategy,
/// asset, timestamp millis, local sequence.
pub const CANONICAL_FIELD_COUNT: usize = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionIdentityViolation {
    /// A required identity dimension (version/replica/org/...) is missing.
    MissingDimension(&'static str),
    /// The old `|`-joined encoding (or a non-injective variant) is in use.
    NonInjectiveEncoding,
    /// A caller claimed a v3 id while production still emits an older version.
    VersionMismatch,
    /// Decoded canonical fields do not round-trip to the original inputs.
    RoundTripFailed,
}

impl fmt::Display for DecisionIdentityViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDimension(name) => {
                write!(f, "decision id omits identity dimension {name}")
            }
            Self::NonInjectiveEncoding => f.write_str(
                "decision id fields must use length-prefixed encoding, not bare '|' concatenation",
            ),
            Self::VersionMismatch => {
                f.write_str("decision id version must be global-risk-decision-v3")
            }
            Self::RoundTripFailed => {
                f.write_str("canonical decision identity encoding failed to round-trip")
            }
        }
    }
}

impl std::error::Error for DecisionIdentityViolation {}

/// Append one length-prefixed field: `<byte_len>:<field>|`. Since the length
/// is decimal and followed by `:`, and the reader consumes exactly `byte_len`
/// UTF-8 bytes before requiring `|`, the encoding is injective for every
/// possible string — including embedded `|`, `:`, digits, newlines or Unicode.
pub fn push_canonical_field(out: &mut String, field: &str) {
    use std::fmt::Write as _;
    let _ = write!(out, "{}:{}|", field.len(), field);
}

/// Canonical, injective byte input hashed into a decision id.
pub fn canonical_decision_id_input(fields: &[&str]) -> String {
    let mut out = String::new();
    for field in fields {
        push_canonical_field(&mut out, field);
    }
    out
}

/// Decode a canonical input back into its fields; used by tests to prove the
/// encoding has no ambiguity.
pub fn decode_canonical_fields(input: &str) -> Result<Vec<String>, DecisionIdentityViolation> {
    let mut fields = Vec::new();
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let colon = bytes[pos..]
            .iter()
            .position(|b| *b == b':')
            .ok_or(DecisionIdentityViolation::RoundTripFailed)?
            + pos;
        let len_str = std::str::from_utf8(&bytes[pos..colon])
            .map_err(|_| DecisionIdentityViolation::RoundTripFailed)?;
        let len: usize = len_str
            .parse()
            .map_err(|_| DecisionIdentityViolation::RoundTripFailed)?;
        pos = colon + 1;
        let end = pos + len;
        if end >= bytes.len() || bytes[end] != b'|' {
            return Err(DecisionIdentityViolation::RoundTripFailed);
        }
        let value = std::str::from_utf8(&bytes[pos..end])
            .map_err(|_| DecisionIdentityViolation::RoundTripFailed)?;
        fields.push(value.to_string());
        pos = end + 1;
    }
    Ok(fields)
}

/// Legacy `|`-join used by v2 — public ONLY to demonstrate the collision in
/// tests; production `decision_id` never calls this.
pub fn legacy_joined_input(fields: &[&str]) -> String {
    fields.join("|")
}

/// Verify reversible identity encoding for adversarial field values.
pub fn verify_injective_encoding(fields: &[&str]) -> Result<(), DecisionIdentityViolation> {
    let encoded = canonical_decision_id_input(fields);
    let decoded = decode_canonical_fields(&encoded)?;
    let expected: Vec<String> = fields.iter().map(|s| (*s).to_string()).collect();
    if decoded != expected {
        return Err(DecisionIdentityViolation::RoundTripFailed);
    }
    Ok(())
}

/// Verify the production `decision.rs` hashes v3 length-prefixed input with
/// replica, tenant presence and organization, and no longer uses bare `|`
/// concatenation for identity fields.
pub fn verify_decision_source_contract(source: &str) -> Result<(), DecisionIdentityViolation> {
    for needle in [
        "global-risk-decision-v3",
        "canonical_decision_id_input",
        "org_present",
        "replica_id,",
        "DECISION_ID_VERSION,",
        "format!(\"grd_{}\"",
        "two_replicas_never_share_a_decision_id",
        "delimiter_in_identity_fields_cannot_collide",
    ] {
        if !source.contains(needle) {
            return Err(DecisionIdentityViolation::MissingDimension(needle));
        }
    }
    if source.contains("h.update(b\"|\")") || source.contains("h.update(replica_id.as_bytes())") {
        return Err(DecisionIdentityViolation::NonInjectiveEncoding);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_decision_source_is_injective_v3() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/global_risk/decision.rs"
        ))
        .expect("decision.rs readable");
        assert_eq!(verify_decision_source_contract(&src), Ok(()));
    }

    #[test]
    fn v2_delimiter_join_collided_but_v3_does_not() {
        assert_eq!(DECISION_ID_VERSION, "global-risk-decision-v3");
        // Exact v2-style collision on adjacent (wallet, strategy, asset) fields:
        // both identities joined to `w|s|MINT|SOL|A`.
        let a = [
            DECISION_ID_VERSION,
            "replica-a",
            "0",
            "",
            "sniper",
            "pump_fun",
            "w",
            "s|MINT|SOL",
            "A",
            "1760000000000",
            "1",
        ];
        let b = [
            DECISION_ID_VERSION,
            "replica-a",
            "0",
            "",
            "sniper",
            "pump_fun",
            "w|s",
            "MINT",
            "SOL|A",
            "1760000000000",
            "1",
        ];
        assert_eq!(a.len(), CANONICAL_FIELD_COUNT);
        assert_eq!(legacy_joined_input(&a), legacy_joined_input(&b));
        // Length-prefixed canonical input keeps them strictly distinct.
        assert_ne!(
            canonical_decision_id_input(&a),
            canonical_decision_id_input(&b)
        );
        assert_eq!(verify_injective_encoding(&a), Ok(()));
        assert_eq!(verify_injective_encoding(&b), Ok(()));
    }

    #[test]
    fn absent_vs_present_organization_never_collides() {
        let absent = [DECISION_ID_VERSION, "replica-a", "0", "", "sniper"];
        let present_dash = [DECISION_ID_VERSION, "replica-a", "1", "-", "sniper"];
        assert_ne!(
            canonical_decision_id_input(&absent),
            canonical_decision_id_input(&present_dash)
        );
        assert_eq!(verify_injective_encoding(&absent), Ok(()));
        assert_eq!(verify_injective_encoding(&present_dash), Ok(()));
    }

    #[test]
    fn adversarial_field_values_round_trip() {
        let fields = [
            DECISION_ID_VERSION,
            "rep|with:digits123|and|pipes",
            "1",
            "11111111-1111-1111-1111-111111111111",
            "copy:leader|alpha:1",
            "pump-fun|SOL",
            "10:|3:abc|",
            "DKT|💰|asset",
            "1760000000000",
            "7",
            "|",
        ];
        assert_eq!(fields.len(), CANONICAL_FIELD_COUNT);
        assert_eq!(verify_injective_encoding(&fields), Ok(()));
    }

    #[test]
    fn empty_fields_are_length_prefixed_and_distinct() {
        let a = ["", "x"];
        let b = ["x", ""];
        assert_ne!(
            canonical_decision_id_input(&a),
            canonical_decision_id_input(&b)
        );
        assert_eq!(verify_injective_encoding(&a), Ok(()));
        assert_eq!(verify_injective_encoding(&b), Ok(()));
    }

    #[test]
    fn legacy_source_is_refused() {
        let bad = "pub(crate) const DECISION_ID_VERSION: &str = \"global-risk-decision-v2\";\n\
                   h.update(b\"|\");\n\
                   h.update(replica_id.as_bytes());";
        assert_eq!(
            verify_decision_source_contract(bad),
            Err(DecisionIdentityViolation::MissingDimension(
                "global-risk-decision-v3"
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(DecisionIdentityViolation::NonInjectiveEncoding
            .to_string()
            .contains("length-prefixed"));
        assert!(DecisionIdentityViolation::MissingDimension("replica")
            .to_string()
            .contains("replica"));
    }
}

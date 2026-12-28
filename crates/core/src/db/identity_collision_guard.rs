//! Position identity and collision fence (#26).
//!
//! Previously independent `AppState` instances generated the same short
//! counter-based `position`/`trade` IDs, and `ON CONFLICT (id) DO UPDATE`
//! merged columns from two unrelated positions into one row. Producers now
//! allocate UUID-v4 identities via `AppState::next_persistent_id`, and this
//! module enforces the database-side invariant: an existing position row may
//! only be updated when its immutable identity dimensions agree with the
//! incoming row. Otherwise the conflict leg matches zero rows and the caller
//! fails closed with `Conflict("position_identity")` instead of combining
//! another position's economics into this one.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityCollisionViolation {
    BlankPrefix,
    InvalidPrefix,
    MissingIdentityPrefix,
    InvalidUuidV4,
    MissingFenceColumn(&'static str),
    UncheckedNullComparison(&'static str),
    UnconditionalNullMutation,
}

impl fmt::Display for IdentityCollisionViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BlankPrefix => write!(f, "persistent id prefix must not be blank"),
            Self::InvalidPrefix => write!(f, "persistent id prefix contains path/space characters"),
            Self::MissingIdentityPrefix => write!(f, "persistent id must start with \"<prefix>-\""),
            Self::InvalidUuidV4 => write!(f, "persistent id suffix must be a UUID-v4"),
            Self::MissingFenceColumn(col) => {
                write!(
                    f,
                    "position conflict fence must compare immutable column {col}"
                )
            }
            Self::UncheckedNullComparison(col) => {
                write!(
                    f,
                    "nullable fence column {col} must use IS NOT DISTINCT FROM"
                )
            }
            Self::UnconditionalNullMutation => {
                write!(
                    f,
                    "conflict leg must not unconditionally coalesce exit fields"
                )
            }
        }
    }
}

impl std::error::Error for IdentityCollisionViolation {}

pub const PERSISTED_PREFIXES: [&str; 2] = ["p", "t"];
pub const POSITION_IDENTITY_CONFLICT_LABEL: &str = "position_identity";

/// Immutable dimensions that identify which real-world position a row is.
/// Nullable columns are compared with `IS NOT DISTINCT FROM` so NULL vs NULL
/// agrees and NULL vs value refuses the write.
pub const NULLABLE_IDENTITY_COLUMNS: [&str; 4] =
    ["entry_signature", "copied_wallet", "market_id", "outcome"];
pub const REQUIRED_IDENTITY_COLUMNS: [&str; 4] = ["source", "venue", "mode", "symbol"];

pub const POSITION_IDENTITY_FENCE_SQL: &str = "\
                       AND positions.organization_id = $1
                       AND positions.source = EXCLUDED.source
                       AND positions.venue = EXCLUDED.venue
                       AND positions.mode = EXCLUDED.mode
                       AND positions.symbol = EXCLUDED.symbol
                       AND positions.entry_signature IS NOT DISTINCT FROM EXCLUDED.entry_signature
                       AND positions.copied_wallet IS NOT DISTINCT FROM EXCLUDED.copied_wallet
                       AND positions.market_id IS NOT DISTINCT FROM EXCLUDED.market_id
                       AND positions.outcome IS NOT DISTINCT FROM EXCLUDED.outcome";

/// Validate a generated persistent position/trade identity before persisting.
pub fn validate_persistent_id(id: &str, prefix: &str) -> Result<(), IdentityCollisionViolation> {
    if prefix.trim().is_empty() {
        return Err(IdentityCollisionViolation::BlankPrefix);
    }
    if prefix
        .chars()
        .any(|c| c.is_whitespace() || c == '-' || c == '/' || c == ':')
    {
        return Err(IdentityCollisionViolation::InvalidPrefix);
    }
    let expected = format!("{prefix}-");
    let Some(uuid) = id.strip_prefix(&expected) else {
        return Err(IdentityCollisionViolation::MissingIdentityPrefix);
    };
    let bytes = uuid.as_bytes();
    if bytes.len() != 36
        || bytes[8] != b'-'
        || bytes[13] != b'-'
        || bytes[18] != b'-'
        || bytes[23] != b'-'
    {
        return Err(IdentityCollisionViolation::InvalidUuidV4);
    }
    for (i, &b) in bytes.iter().enumerate() {
        if i == 8 || i == 13 || i == 18 || i == 23 {
            continue;
        }
        if !b.is_ascii_hexdigit() {
            return Err(IdentityCollisionViolation::InvalidUuidV4);
        }
    }
    if (bytes[14] as char).to_digit(16) != Some(4) {
        return Err(IdentityCollisionViolation::InvalidUuidV4);
    }
    let variant = (bytes[19] as char).to_digit(16).unwrap_or(0);
    if !(8..=11).contains(&variant) {
        return Err(IdentityCollisionViolation::InvalidUuidV4);
    }
    Ok(())
}

/// Fail-closed verification of a `ON CONFLICT (id) DO UPDATE` SQL string.
pub fn verify_identity_fence(sql: &str) -> Result<(), IdentityCollisionViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    if !compact.contains("ONCONFLICT(id)DOUPDATE") {
        return Err(IdentityCollisionViolation::MissingFenceColumn("id"));
    }
    let tenant_fenced = compact.contains("WHEREpositions.organization_id=$1")
        || compact.contains("ANDpositions.organization_id=$1");
    if !tenant_fenced {
        return Err(IdentityCollisionViolation::MissingFenceColumn(
            "organization_id",
        ));
    }
    let leg = compact.split("positions.organization_id=$1").nth(1).ok_or(
        IdentityCollisionViolation::MissingFenceColumn("organization_id"),
    )?;
    for col in REQUIRED_IDENTITY_COLUMNS {
        let needle = format!("positions.{col}=EXCLUDED.{col}");
        if !leg.contains(&needle) {
            return Err(IdentityCollisionViolation::MissingFenceColumn(col));
        }
    }
    for col in NULLABLE_IDENTITY_COLUMNS {
        let needle = format!("positions.{col}ISNOTDISTINCTFROMEXCLUDED.{col}");
        if !leg.contains(&needle) {
            if leg.contains(&format!("positions.{col}="))
                || leg.contains(&format!("positions.{col}=COALESCE("))
            {
                return Err(IdentityCollisionViolation::UncheckedNullComparison(col));
            }
            return Err(IdentityCollisionViolation::MissingFenceColumn(col));
        }
    }
    // Exit fields must never be silently merged from a colliding position.
    for col in ["exit_signature", "closed_at"] {
        let clause = format!("positions.{col}=COALESCE(EXCLUDED.{col},positions.{col})");
        if leg.contains(&clause) {
            return Err(IdentityCollisionViolation::UnconditionalNullMutation);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Accepted,
    IdentityCollision,
}

/// Interpret the row count of a fenced upsert. Zero rows is never success.
pub fn classify_fenced_upsert(rows_affected: u64) -> UpsertOutcome {
    if rows_affected == 1 {
        UpsertOutcome::Accepted
    } else {
        UpsertOutcome::IdentityCollision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced_sql() -> String {
        format!(
            "INSERT INTO positions (organization_id, id, source, venue, mode, status, symbol, qty, entry_signature, copied_wallet, market_id, outcome, exit_signature, closed_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status, qty = EXCLUDED.qty {POSITION_IDENTITY_FENCE_SQL}"
        )
    }

    #[test]
    fn uuid_v4_persistent_ids_pass() {
        for prefix in PERSISTED_PREFIXES {
            assert_eq!(
                validate_persistent_id(
                    &format!("{prefix}-550e8400-e29b-41d4-a716-446655440000"),
                    prefix
                ),
                Ok(())
            );
        }
    }

    #[test]
    fn counter_based_and_malformed_ids_fail_closed() {
        assert_eq!(
            validate_persistent_id("p-42", "p"),
            Err(IdentityCollisionViolation::InvalidUuidV4)
        );
        assert_eq!(
            validate_persistent_id("t-550e8400-e29b-41d4-a716-446655440000", "p"),
            Err(IdentityCollisionViolation::MissingIdentityPrefix)
        );
        assert_eq!(
            validate_persistent_id("p-550e8400-e29b-11d4-a716-446655440000", "p"),
            Err(IdentityCollisionViolation::InvalidUuidV4)
        );
        assert_eq!(
            validate_persistent_id("p-550e8400-e29b-41d4-0716-446655440000", "p"),
            Err(IdentityCollisionViolation::InvalidUuidV4)
        );
        assert_eq!(
            validate_persistent_id("p-", ""),
            Err(IdentityCollisionViolation::BlankPrefix)
        );
    }

    #[test]
    fn production_fence_passes() {
        assert_eq!(verify_identity_fence(&fenced_sql()), Ok(()));
    }

    #[test]
    fn missing_chain_of_custody_fails_closed() {
        let bad = fenced_sql().replace("AND positions.symbol = EXCLUDED.symbol", "");
        assert_eq!(
            verify_identity_fence(&bad),
            Err(IdentityCollisionViolation::MissingFenceColumn("symbol"))
        );
    }

    #[test]
    fn nullable_column_null_equality_fails_closed() {
        let bad = fenced_sql().replace(
            "IS NOT DISTINCT FROM EXCLUDED.market_id",
            "= EXCLUDED.market_id",
        );
        assert_eq!(
            verify_identity_fence(&bad),
            Err(IdentityCollisionViolation::UncheckedNullComparison(
                "market_id"
            ))
        );
    }

    #[test]
    fn coalesce_exit_merge_fails_closed() {
        let bad = fenced_sql().replace(
            "AND positions.outcome IS NOT DISTINCT FROM EXCLUDED.outcome",
            "AND positions.outcome IS NOT DISTINCT FROM EXCLUDED.outcome AND positions.exit_signature = COALESCE(EXCLUDED.exit_signature, positions.exit_signature)",
        );
        assert_eq!(
            verify_identity_fence(&bad),
            Err(IdentityCollisionViolation::UnconditionalNullMutation)
        );
    }

    #[test]
    fn zero_rows_is_never_success() {
        assert_eq!(classify_fenced_upsert(1), UpsertOutcome::Accepted);
        assert_eq!(classify_fenced_upsert(0), UpsertOutcome::IdentityCollision);
        assert_eq!(classify_fenced_upsert(2), UpsertOutcome::IdentityCollision);
    }
}

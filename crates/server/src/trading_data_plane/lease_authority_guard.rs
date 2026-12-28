//! Unexpired lease authority for scheduler state operations
//! (`docs/KNOWN-LIMITATIONS.md` #42).
//!
//! Checking `lease_owner` alone is not enough: a slow tick can finish AFTER
//! its lease lapsed and another replica re-claimed the row. Every state
//! transition that consumes a retry, marks an order triggered/expired, or
//! debits a DCA budget must require the SAME statement to prove
//! `lease_owner = <us> AND lease_expires_at IS NOT NULL AND lease_expires_at > now()`.
//!
//! Releasing one's OWN lease after expiry is intentionally allowed (the owner
//! column still proves it is ours and cannot clear a newer holder's lease),
//! but it is NOT a state transition and must not consume retries or money.

/// SQL fragment proving a lease is still unexpired (evaluated by PostgreSQL
/// `now()` in the SAME statement as the owner check).
pub const UNEXPIRED_LEASE_SQL: &str = "lease_expires_at IS NOT NULL AND lease_expires_at > now()";

/// Full owner + unexpired SQL predicate for state transitions at `$3`.
pub const OWNED_UNEXPIRED_SQL: &str =
    "lease_owner = $3 AND lease_expires_at IS NOT NULL AND lease_expires_at > now()";

/// Authority decision for a state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseAuthority {
    /// Owner matches and the lease is strictly in the future.
    Authorized,
    /// The row has no holder / expiry — nothing is leased.
    Released,
    /// Another replica owns the row (or no owner was supplied).
    OwnerMismatch,
    /// Owner matches but the lease has lapsed (or has no expiry).
    Expired,
}

impl LeaseAuthority {
    pub fn as_str(self) -> &'static str {
        match self {
            LeaseAuthority::Authorized => "authorized",
            LeaseAuthority::Released => "released",
            LeaseAuthority::OwnerMismatch => "owner_mismatch",
            LeaseAuthority::Expired => "expired",
        }
    }

    /// Only an authorized holder may perform a state transition.
    pub fn may_transition(self) -> bool {
        self == LeaseAuthority::Authorized
    }
}

/// Decide lease authority for one transition, fail-closed.
///
/// `now_ms` is the caller's clock for the in-memory decision; the SQL guard
/// uses PostgreSQL `now()` so the database, not a skewed application clock,
/// decides the actual write.
pub fn check_lease_authority(
    holder: Option<&str>,
    owner: Option<&str>,
    expires_at_ms: Option<i64>,
    now_ms: i64,
) -> LeaseAuthority {
    if holder.is_none() && expires_at_ms.is_none() {
        return LeaseAuthority::Released;
    }
    match (holder, owner) {
        (Some(h), Some(o)) if h == o => {}
        _ => return LeaseAuthority::OwnerMismatch,
    }
    match expires_at_ms {
        Some(exp) if now_ms < exp => LeaseAuthority::Authorized,
        _ => LeaseAuthority::Expired,
    }
}

/// Why a state-transition SQL statement failed the authority contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseViolation {
    /// The statement checked `lease_owner` but omitted the expiry guard.
    MissingExpiryCheck,
    /// The statement checked expiry but omitted the owner guard.
    MissingOwnerCheck,
}

impl LeaseViolation {
    pub fn as_str(self) -> &'static str {
        match self {
            LeaseViolation::MissingExpiryCheck => "missing_expiry_check",
            LeaseViolation::MissingOwnerCheck => "missing_owner_check",
        }
    }
}

/// Verify that a state-transition statement proves BOTH owner and unexpired
/// lease authority in the same SQL string.
pub fn verify_state_transition_sql(sql: &str) -> Result<(), LeaseViolation> {
    if !sql.contains("lease_owner") {
        return Err(LeaseViolation::MissingOwnerCheck);
    }
    if !sql.contains(UNEXPIRED_LEASE_SQL) {
        return Err(LeaseViolation::MissingExpiryCheck);
    }
    Ok(())
}

/// Verify a labelled list of state-transition statements.
pub fn verify_worker_sql<'a>(
    statements: &[(&'a str, &'a str)],
) -> Result<(), (&'a str, LeaseViolation)> {
    for (label, sql) in statements {
        verify_state_transition_sql(sql).map_err(|v| (*label, v))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unexpired_matching_owner_may_transition() {
        assert_eq!(
            check_lease_authority(Some("w1"), Some("w1"), Some(200), 199),
            LeaseAuthority::Authorized
        );
        assert!(check_lease_authority(Some("w1"), Some("w1"), Some(200), 199).may_transition());
    }

    #[test]
    fn an_expired_lease_is_refused_even_for_the_same_owner() {
        for exp in [None, Some(200)] {
            let now = 200;
            assert_eq!(
                check_lease_authority(Some("w1"), Some("w1"), exp, now),
                LeaseAuthority::Expired
            );
        }
        assert!(!check_lease_authority(Some("w1"), Some("w1"), Some(200), 200).may_transition());
    }

    #[test]
    fn a_different_or_missing_owner_is_refused() {
        assert_eq!(
            check_lease_authority(Some("w1"), Some("w2"), Some(999), 100),
            LeaseAuthority::OwnerMismatch
        );
        assert_eq!(
            check_lease_authority(Some("w1"), None, Some(999), 100),
            LeaseAuthority::OwnerMismatch
        );
    }

    #[test]
    fn a_released_row_is_distinguished_from_an_expired_one() {
        assert_eq!(
            check_lease_authority(None, Some("w1"), None, 100),
            LeaseAuthority::Released
        );
        assert_eq!(LeaseAuthority::Released.as_str(), "released");
        assert_eq!(LeaseAuthority::Expired.as_str(), "expired");
        assert_eq!(LeaseAuthority::OwnerMismatch.as_str(), "owner_mismatch");
        assert_eq!(LeaseAuthority::Authorized.as_str(), "authorized");
    }

    #[test]
    fn a_guarded_state_transition_passes() {
        let sql = format!(
            "UPDATE limit_orders SET attempts = attempts + 1 \
             WHERE id = $1 AND lease_owner = $3 AND status = 'active' AND {UNEXPIRED_LEASE_SQL}"
        );
        assert_eq!(verify_state_transition_sql(&sql), Ok(()));
        assert_eq!(verify_worker_sql(&[("mark_failed", sql.as_str())]), Ok(()));
    }

    #[test]
    fn an_owner_only_transition_fails_closed() {
        let sql = "UPDATE limit_orders SET attempts = attempts + 1 WHERE lease_owner = $3";
        assert_eq!(
            verify_state_transition_sql(sql),
            Err(LeaseViolation::MissingExpiryCheck)
        );
        assert_eq!(
            verify_worker_sql(&[("stale", sql)]),
            Err(("stale", LeaseViolation::MissingExpiryCheck))
        );
        assert_eq!(
            LeaseViolation::MissingExpiryCheck.as_str(),
            "missing_expiry_check"
        );
        assert_eq!(
            LeaseViolation::MissingOwnerCheck.as_str(),
            "missing_owner_check"
        );
    }

    #[test]
    fn an_expiry_only_statement_fails_closed() {
        let sql = format!("UPDATE t SET x = 1 WHERE {UNEXPIRED_LEASE_SQL}");
        assert_eq!(
            verify_state_transition_sql(&sql),
            Err(LeaseViolation::MissingOwnerCheck)
        );
    }
}

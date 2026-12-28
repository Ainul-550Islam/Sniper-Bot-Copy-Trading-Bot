//! Durable pre-broadcast reservation invariants (#24).
//!
//! A logical trade must be claimed atomically before any broadcast, and only
//! the current leased owner (proven by `owner_id` + `claim_epoch`) may extend,
//! complete or abandon the reservation. A lost claim (`fresh == false`) is
//! never success: the caller must stop rather than broadcast a second time.
//! Legacy counter-based `intent-N` ids are also identified so mixed-version
//! rolling deployments cannot silently reuse an old process-local identity.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationFenceViolation {
    BlankTradeKey,
    BlankOwner,
    InvalidEpoch,
    LostClaim,
    UnsafeClaimSql,
    UnsafeHeartbeatSql,
    LegacyIntentIdentity,
}

impl fmt::Display for ReservationFenceViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::BlankTradeKey => "reservation trade_key must not be blank",
            Self::BlankOwner => "reservation owner_id must not be blank",
            Self::InvalidEpoch => "reservation claim_epoch must be positive",
            Self::LostClaim => "broadcast reservation was lost to another owner",
            Self::UnsafeClaimSql => {
                "reservation claim must be atomic ON CONFLICT DO NOTHING with epoch-bumped takeover of expired/abandoned rows only"
            }
            Self::UnsafeHeartbeatSql => {
                "heartbeat must be fenced by owner_id, claim_epoch and status = 'reserved'"
            }
            Self::LegacyIntentIdentity => "legacy counter-based intent id is not collision-safe",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ReservationFenceViolation {}

pub const RESERVATION_STATUSES: [&str; 3] = ["reserved", "linked", "abandoned"];
pub const RESERVATION_FENCE_METRIC: &str = "bot_broadcast_reservation_fence_refusals_total";

/// Validate an input before attempting the atomic claim.
pub fn validate_reservation_inputs(
    trade_key: &str,
    owner: &str,
    epoch: i64,
) -> Result<(), ReservationFenceViolation> {
    if trade_key.trim().is_empty() {
        return Err(ReservationFenceViolation::BlankTradeKey);
    }
    if owner.trim().is_empty() {
        return Err(ReservationFenceViolation::BlankOwner);
    }
    if epoch <= 0 {
        return Err(ReservationFenceViolation::InvalidEpoch);
    }
    Ok(())
}

/// Classify the database's claim verdict. `fresh == false` is always a stop
/// signal, never permission to broadcast.
pub fn classify_claim_verdict(
    trade_key: &str,
    owner: &str,
    epoch: i64,
    fresh: bool,
) -> Result<(), ReservationFenceViolation> {
    validate_reservation_inputs(trade_key, owner, epoch)?;
    if !fresh {
        return Err(ReservationFenceViolation::LostClaim);
    }
    Ok(())
}

pub fn verify_reserve_sql(sql: &str) -> Result<(), ReservationFenceViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    for needle in [
        "ONCONFLICT(organization_id,trade_key)DO NOTHING",
        "claim_epoch=claim_epoch+1",
        "takeover_count=takeover_count+1",
        "NOTEXISTS(SELECT1FROMinserted)",
        "status='abandoned'",
        "status='reserved'ANDlease_until<now()",
    ] {
        let c: String = needle.chars().filter(|ch| !ch.is_whitespace()).collect();
        if !compact.contains(&c) {
            return Err(ReservationFenceViolation::UnsafeClaimSql);
        }
    }
    Ok(())
}

pub fn verify_fenced_update_sql(sql: &str) -> Result<(), ReservationFenceViolation> {
    let compact: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    for needle in [
        "organization_id=$1ANDtrade_key=$2",
        "owner_id=$3",
        "claim_epoch=",
        "status='reserved'",
    ] {
        let c: String = needle.chars().filter(|ch| !ch.is_whitespace()).collect();
        if !compact.contains(&c) {
            return Err(ReservationFenceViolation::UnsafeHeartbeatSql);
        }
    }
    Ok(())
}

/// Detect legacy `intent-N` counter ids from older replicas.
pub fn is_legacy_counter_intent_id(id: &str) -> bool {
    let Some(suffix) = id.strip_prefix("intent-") else {
        return false;
    };
    !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESERVE_SQL: &str = "WITH inserted AS (INSERT INTO intent_broadcast_reservations (organization_id, trade_key, intent_id, module, symbol, side, owner_id, lease_until) VALUES ($1,$2,$3,$4,$5,$6,$7, now() + make_interval(secs => $8)) ON CONFLICT (organization_id, trade_key) DO NOTHING RETURNING owner_id, claim_epoch, true AS fresh), taken AS (UPDATE intent_broadcast_reservations SET owner_id = $7, claim_epoch = claim_epoch + 1, takeover_count = takeover_count + 1, intent_id = $3, lease_until = now() + make_interval(secs => $8), status = 'reserved', signature = NULL, updated_at = now() WHERE organization_id = $1 AND trade_key = $2 AND NOT EXISTS (SELECT 1 FROM inserted) AND (status = 'abandoned' OR (status = 'reserved' AND lease_until < now())) RETURNING owner_id, claim_epoch, true AS fresh) SELECT * FROM inserted UNION ALL SELECT * FROM taken";

    #[test]
    fn fresh_claim_passes() {
        assert_eq!(
            classify_claim_verdict("copy:org:sig", "replica-1", 1, true),
            Ok(())
        );
    }

    #[test]
    fn lost_claim_or_invalid_input_fails_closed() {
        assert_eq!(
            classify_claim_verdict("copy:org:sig", "replica-1", 1, false),
            Err(ReservationFenceViolation::LostClaim)
        );
        assert_eq!(
            classify_claim_verdict("  ", "replica-1", 1, true),
            Err(ReservationFenceViolation::BlankTradeKey)
        );
        assert_eq!(
            classify_claim_verdict("k", " ", 1, true),
            Err(ReservationFenceViolation::BlankOwner)
        );
        assert_eq!(
            classify_claim_verdict("k", "replica-1", 0, true),
            Err(ReservationFenceViolation::InvalidEpoch)
        );
    }

    #[test]
    fn production_reserve_sql_passes() {
        assert_eq!(verify_reserve_sql(RESERVE_SQL), Ok(()));
    }

    #[test]
    fn takeover_without_epoch_bump_fails_closed() {
        let bad = RESERVE_SQL.replace("claim_epoch = claim_epoch + 1", "claim_epoch = claim_epoch");
        assert_eq!(
            verify_reserve_sql(&bad),
            Err(ReservationFenceViolation::UnsafeClaimSql)
        );
    }

    #[test]
    fn takeover_of_linked_trade_fails_closed() {
        let bad = RESERVE_SQL.replace("status = 'abandoned'", "status = 'linked'");
        assert_eq!(
            verify_reserve_sql(&bad),
            Err(ReservationFenceViolation::UnsafeClaimSql)
        );
    }

    #[test]
    fn fenced_heartbeat_sql_passes() {
        let sql = "UPDATE intent_broadcast_reservations SET lease_until = now() + make_interval(secs => $4), updated_at = now() WHERE organization_id = $1 AND trade_key = $2 AND owner_id = $3 AND claim_epoch = $5 AND status = 'reserved' RETURNING claim_epoch";
        assert_eq!(verify_fenced_update_sql(sql), Ok(()));
    }

    #[test]
    fn unfenced_heartbeat_fails_closed() {
        let sql = "UPDATE intent_broadcast_reservations SET lease_until = now() WHERE organization_id = $1 AND trade_key = $2";
        assert_eq!(
            verify_fenced_update_sql(sql),
            Err(ReservationFenceViolation::UnsafeHeartbeatSql)
        );
    }

    #[test]
    fn legacy_intent_ids_are_detected() {
        assert!(is_legacy_counter_intent_id("intent-42"));
        assert!(!is_legacy_counter_intent_id(
            "p-550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!is_legacy_counter_intent_id("intent-abc"));
    }
}

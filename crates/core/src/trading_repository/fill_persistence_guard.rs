//! Durable failure gate for fill persistence
//! (`docs/KNOWN-LIMITATIONS.md` #27/#29).
//!
//! `PersistencePump::on_fill` used to log OMS create/transition, transaction
//! claim and reconciliation-enqueue errors and continue. A lost fill claim or
//! missing reconciliation enqueue leaves an exposure with no durable trail —
//! the detection was not durable recovery. This `std`-only module classifies
//! those failures so they are parked in the dead-letter journal instead of
//! disappearing into a log line.
//!
//! Parking is an operator-visible artefact, NOT automatic replay: duplicate
//! broadcasts and ambiguous sends must never be auto-resubmitted from a dead
//! letter.

/// Where a money-relevant persistence chain failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillPersistenceStage {
    TradeAppend,
    PositionPersist,
    ClosedPositionPersist,
    OmsCreate,
    OmsTransition,
    TransactionClaim,
    ReconEnqueue,
    OrderSentTransactionClaim,
    OrderSentReconEnqueue,
    LedgerRestoreReconEnqueue,
}

impl FillPersistenceStage {
    pub fn as_str(self) -> &'static str {
        match self {
            FillPersistenceStage::TradeAppend => "trade_append_failed",
            FillPersistenceStage::PositionPersist => "position_persist_failed",
            FillPersistenceStage::ClosedPositionPersist => "closed_position_persist_failed",
            FillPersistenceStage::OmsCreate => "oms_create_failed",
            FillPersistenceStage::OmsTransition => "oms_transition_failed",
            FillPersistenceStage::TransactionClaim => "transaction_claim_failed",
            FillPersistenceStage::ReconEnqueue => "recon_enqueue_failed",
            FillPersistenceStage::OrderSentTransactionClaim => {
                "order_sent_transaction_claim_failed"
            }
            FillPersistenceStage::OrderSentReconEnqueue => "order_sent_recon_enqueue_failed",
            FillPersistenceStage::LedgerRestoreReconEnqueue => {
                "ledger_restore_recon_enqueue_failed"
            }
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "trade_append_failed" => Some(FillPersistenceStage::TradeAppend),
            "position_persist_failed" => Some(FillPersistenceStage::PositionPersist),
            "closed_position_persist_failed" => Some(FillPersistenceStage::ClosedPositionPersist),
            "oms_create_failed" => Some(FillPersistenceStage::OmsCreate),
            "oms_transition_failed" => Some(FillPersistenceStage::OmsTransition),
            "transaction_claim_failed" => Some(FillPersistenceStage::TransactionClaim),
            "recon_enqueue_failed" => Some(FillPersistenceStage::ReconEnqueue),
            "order_sent_transaction_claim_failed" => {
                Some(FillPersistenceStage::OrderSentTransactionClaim)
            }
            "order_sent_recon_enqueue_failed" => Some(FillPersistenceStage::OrderSentReconEnqueue),
            "ledger_restore_recon_enqueue_failed" => {
                Some(FillPersistenceStage::LedgerRestoreReconEnqueue)
            }
            _ => None,
        }
    }
}

/// What the caller must do with a failed fill persistence step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillPersistenceDisposition {
    /// Park the failure in the dead-letter journal; never auto-replay.
    ParkDeadLetter,
}

/// Full context of one parked money-relevant persistence failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillPersistenceFailure {
    pub stage: FillPersistenceStage,
    pub trade_id: String,
    pub signature: Option<String>,
    pub order_id: Option<String>,
    /// Set for `PositionPersist` / `ClosedPositionPersist`, empty otherwise.
    pub position_id: Option<String>,
    /// Set for `LedgerRestoreReconEnqueue`, empty otherwise.
    pub intent_id: Option<String>,
    pub error: String,
}

impl FillPersistenceFailure {
    /// Stable key/value fields for the dead-letter payload. Never invents an
    /// id when the event lacked one.
    pub fn payload_fields(&self) -> Vec<(&'static str, String)> {
        vec![
            ("stage", self.stage.as_str().to_string()),
            ("trade_id", self.trade_id.clone()),
            ("signature", self.signature.clone().unwrap_or_default()),
            ("order_id", self.order_id.clone().unwrap_or_default()),
            ("position_id", self.position_id.clone().unwrap_or_default()),
            ("intent_id", self.intent_id.clone().unwrap_or_default()),
        ]
    }

    /// The dead-letter journal name for this class of failure.
    pub fn dead_letter_journal(&self) -> &'static str {
        "fill_persistence"
    }

    /// The dead-letter reason tag.
    pub fn dead_letter_reason(&self) -> &'static str {
        self.stage.as_str()
    }
}

/// Every money-relevant fill persistence failure must be parked. This is
/// deliberately total (no "ignore this error" branch) so a new stage cannot
/// silently become a log-only gap.
pub fn classify_fill_persistence_failure(
    _stage: FillPersistenceStage,
    _error: &str,
) -> FillPersistenceDisposition {
    FillPersistenceDisposition::ParkDeadLetter
}

/// True when a given bounded-attempt counter should be recorded rather than
/// retried automatically. Fill persistence errors are parked immediately:
/// replaying a fill can duplicate economics or re-enqueue ambiguous sends.
pub fn should_auto_replay(_attempt: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stage_has_a_stable_parseable_label() {
        let stages = [
            FillPersistenceStage::TradeAppend,
            FillPersistenceStage::PositionPersist,
            FillPersistenceStage::ClosedPositionPersist,
            FillPersistenceStage::OmsCreate,
            FillPersistenceStage::OmsTransition,
            FillPersistenceStage::TransactionClaim,
            FillPersistenceStage::ReconEnqueue,
            FillPersistenceStage::OrderSentTransactionClaim,
            FillPersistenceStage::OrderSentReconEnqueue,
            FillPersistenceStage::LedgerRestoreReconEnqueue,
        ];
        for s in stages {
            assert_eq!(FillPersistenceStage::parse(s.as_str()), Some(s));
        }
        assert_eq!(FillPersistenceStage::parse("unknown"), None);
        assert_eq!(FillPersistenceStage::parse(""), None);
    }

    #[test]
    fn every_failure_is_parked_never_auto_replayed() {
        for s in [
            FillPersistenceStage::TradeAppend,
            FillPersistenceStage::PositionPersist,
            FillPersistenceStage::ClosedPositionPersist,
            FillPersistenceStage::OmsCreate,
            FillPersistenceStage::OmsTransition,
            FillPersistenceStage::TransactionClaim,
            FillPersistenceStage::ReconEnqueue,
            FillPersistenceStage::OrderSentTransactionClaim,
            FillPersistenceStage::OrderSentReconEnqueue,
            FillPersistenceStage::LedgerRestoreReconEnqueue,
        ] {
            assert_eq!(
                classify_fill_persistence_failure(s, "db unavailable"),
                FillPersistenceDisposition::ParkDeadLetter
            );
            assert_eq!(
                classify_fill_persistence_failure(s, ""),
                FillPersistenceDisposition::ParkDeadLetter
            );
        }
        for attempt in 0..10 {
            assert!(!should_auto_replay(attempt));
        }
    }

    #[test]
    fn payload_fields_preserve_known_identity_without_fabricating_missing_ids() {
        let f = FillPersistenceFailure {
            stage: FillPersistenceStage::ReconEnqueue,
            trade_id: "t-1".into(),
            signature: Some("sig-1".into()),
            order_id: None,
            position_id: None,
            intent_id: None,
            error: "timeout".into(),
        };
        assert_eq!(f.dead_letter_journal(), "fill_persistence");
        assert_eq!(f.dead_letter_reason(), "recon_enqueue_failed");
        let fields = f.payload_fields();
        assert_eq!(fields[0], ("stage", "recon_enqueue_failed".to_string()));
        assert_eq!(fields[1], ("trade_id", "t-1".to_string()));
        assert_eq!(fields[2], ("signature", "sig-1".to_string()));
        assert_eq!(fields[3], ("order_id", String::new()));
        assert_eq!(fields[4], ("position_id", String::new()));
        assert_eq!(fields[5], ("intent_id", String::new()));
    }

    #[test]
    fn missing_signature_and_order_id_stay_empty() {
        let f = FillPersistenceFailure {
            stage: FillPersistenceStage::TransactionClaim,
            trade_id: "t-2".into(),
            signature: None,
            order_id: None,
            position_id: None,
            intent_id: None,
            error: "deadlock".into(),
        };
        let fields = f.payload_fields();
        assert_eq!(fields.len(), 6);
        assert_eq!(fields[2].1, "");
        assert_eq!(fields[3].1, "");
        assert_eq!(f.dead_letter_reason(), "transaction_claim_failed");
    }

    #[test]
    fn position_and_ledger_restore_failures_keep_their_own_identity() {
        let pos = FillPersistenceFailure {
            stage: FillPersistenceStage::ClosedPositionPersist,
            trade_id: String::new(),
            signature: None,
            order_id: None,
            position_id: Some("pos-7".into()),
            intent_id: None,
            error: "pool closed".into(),
        };
        let fields = pos.payload_fields();
        assert_eq!(fields[1], ("trade_id", String::new()));
        assert_eq!(fields[4], ("position_id", "pos-7".to_string()));
        assert_eq!(pos.dead_letter_reason(), "closed_position_persist_failed");
        assert_eq!(
            classify_fill_persistence_failure(pos.stage, &pos.error),
            FillPersistenceDisposition::ParkDeadLetter
        );

        let restore = FillPersistenceFailure {
            stage: FillPersistenceStage::LedgerRestoreReconEnqueue,
            trade_id: String::new(),
            signature: Some("sig-9".into()),
            order_id: None,
            position_id: None,
            intent_id: Some("int_abc".into()),
            error: "recon unavailable".into(),
        };
        let fields = restore.payload_fields();
        assert_eq!(fields[2], ("signature", "sig-9".to_string()));
        assert_eq!(fields[5], ("intent_id", "int_abc".to_string()));
        assert_eq!(
            restore.dead_letter_reason(),
            "ledger_restore_recon_enqueue_failed"
        );
    }
}

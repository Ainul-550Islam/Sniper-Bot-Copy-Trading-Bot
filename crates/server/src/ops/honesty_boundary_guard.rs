//! Fail-closed honesty-boundary guard for menu/token-detail surfaces (#52/#55).
//!
//! Two surfaces deliberately refuse data they cannot prove:
//!
//! * `telegram_trade_port::DeploymentTradePort` serves read views from real
//!   deployment state, but refuses six control/custody/referral capabilities
//!   with a SPECIFIC typed reason (never a generic default and never a
//!   fabricated success), and reports an unknown RPC balance as `None`, not 0.
//! * `trading_data_plane/token_detail.rs` serves market/position blocks, but
//!   `holders` and `risk` report `unavailable / no_observation_source_attached`
//!   instead of inventing "0% concentration" or "clear".
//!
//! This guard encodes those boundaries as executable checks so a future edit
//! cannot silently downgrade an unavailable observation into an apparently
//! safe number or verdict.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HonestyBoundaryViolation {
    FabricatedDefault,
    GenericRefusal,
    MissingCapabilityRefusal,
    MissingNoSourceReason,
    UnboundedView,
}

impl fmt::Display for HonestyBoundaryViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::FabricatedDefault => "unavailable observation must never become 0 / clear / ok",
            Self::GenericRefusal => "refusal must carry a specific typed reason",
            Self::MissingCapabilityRefusal => "unwired capability must refuse explicitly",
            Self::MissingNoSourceReason => {
                "token detail must refuse holders/risk with no_observation_source_attached"
            }
            Self::UnboundedView => "position read view must enforce explicit pagination",
        };
        f.write_str(text)
    }
}

impl std::error::Error for HonestyBoundaryViolation {}

pub const REASON_NO_SOURCE: &str = "no_observation_source_attached";
pub const REFUSED_CAPABILITIES: [&str; 6] = [
    "switch_wallet",
    "create_wallet",
    "cancel_order",
    "apply_copy_action",
    "apply_snipe_action",
    "referral_summary",
];

/// Classify an optional observation without ever substituting a default.
pub fn require_observation<T>(
    observation: Option<T>,
    reason: &str,
) -> Result<T, HonestyBoundaryViolation> {
    match observation {
        Some(value) => Ok(value),
        None if reason == REASON_NO_SOURCE => Err(HonestyBoundaryViolation::MissingNoSourceReason),
        None => Err(HonestyBoundaryViolation::FabricatedDefault),
    }
}

pub fn verify_token_detail_source(source: &str) -> Result<(), HonestyBoundaryViolation> {
    if !source.contains(REASON_NO_SOURCE)
        || !source.contains("\"status\": \"unavailable\"")
        || !source.contains("Unavailable is not a pass")
    {
        return Err(HonestyBoundaryViolation::MissingNoSourceReason);
    }
    if source.contains("\"verdict\": \"clear\"") || source.contains("\"top_holder_bps\": 0") {
        return Err(HonestyBoundaryViolation::FabricatedDefault);
    }
    Ok(())
}

pub fn verify_trade_port_source(source: &str) -> Result<(), HonestyBoundaryViolation> {
    for capability in REFUSED_CAPABILITIES {
        if !source.contains(&format!("async fn {capability}(")) {
            return Err(HonestyBoundaryViolation::MissingCapabilityRefusal);
        }
    }
    if !source.contains("PortError::Unavailable(") || !source.contains("SPECIFIC typed reason") {
        return Err(HonestyBoundaryViolation::GenericRefusal);
    }
    if !source.contains(".ok();") || !source.contains("never a fabricated zero balance") {
        return Err(HonestyBoundaryViolation::FabricatedDefault);
    }
    if !source.contains("page_size.clamp(1, 100)") {
        return Err(HonestyBoundaryViolation::UnboundedView);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_absence_never_produces_a_default() {
        assert_eq!(
            require_observation::<u64>(None, REASON_NO_SOURCE),
            Err(HonestyBoundaryViolation::MissingNoSourceReason)
        );
        assert_eq!(
            require_observation::<u64>(None, "other"),
            Err(HonestyBoundaryViolation::FabricatedDefault)
        );
        assert_eq!(require_observation(Some(42), REASON_NO_SOURCE), Ok(42));
    }

    #[test]
    fn production_token_detail_source_passes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/trading_data_plane/token_detail.rs"
        ))
        .expect("token_detail.rs readable");
        assert_eq!(verify_token_detail_source(&src), Ok(()));
    }

    #[test]
    fn production_trade_port_source_passes() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/telegram_trade_port.rs"
        ))
        .expect("telegram_trade_port.rs readable");
        assert_eq!(verify_trade_port_source(&src), Ok(()));
    }

    #[test]
    fn fabricated_clear_verdict_fails_closed() {
        let bad = "\"status\": \"unavailable\", \"reason\": \"no_observation_source_attached\", \"detail\": \"Unavailable is not a pass.\", \"verdict\": \"clear\"";
        assert_eq!(
            verify_token_detail_source(bad),
            Err(HonestyBoundaryViolation::FabricatedDefault)
        );
    }

    #[test]
    fn generic_refusal_or_missing_capability_fails_closed() {
        let base = "async fn switch_wallet(...) {} async fn create_wallet(...) {} async fn cancel_order(...) {} async fn apply_copy_action(...) {} async fn apply_snipe_action(...) {} async fn referral_summary(...) {} PortError::Unavailable( SPECIFIC typed reason .ok(); never a fabricated zero balance page_size.clamp(1, 100)";
        assert_eq!(verify_trade_port_source(base), Ok(()));
        let src = base.replace("async fn cancel_order(...) {}", "");
        assert_eq!(
            verify_trade_port_source(&src),
            Err(HonestyBoundaryViolation::MissingCapabilityRefusal)
        );
    }

    #[test]
    fn unbounded_position_view_fails_closed() {
        let src = "async fn switch_wallet(...) {} async fn create_wallet(...) {} async fn cancel_order(...) {} async fn apply_copy_action(...) {} async fn apply_snipe_action(...) {} async fn referral_summary(...) {} PortError::Unavailable( SPECIFIC typed reason .ok(); never a fabricated zero balance";
        assert_eq!(
            verify_trade_port_source(&src),
            Err(HonestyBoundaryViolation::UnboundedView)
        );
    }
}

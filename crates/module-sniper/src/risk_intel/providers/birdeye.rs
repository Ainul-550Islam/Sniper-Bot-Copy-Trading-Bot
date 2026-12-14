//! Birdeye token-security parser (Solana branch) — verified against the
//! official docs.
//!
//! Source of truth:
//! `https://data.birdeye.so/docs/data-api/security/get-defi-token-security`,
//! read 2026-11-26. Endpoint used: `GET /defi/token_security?address={mint}`
//! with headers `X-API-KEY` (required, from the configured env var) and
//! `x-chain: solana`. Response envelope: `{ data: {...}, success: true }`.
//!
//! Verified Solana fields used for gating (all booleans with self-evident
//! capability semantics):
//!
//! * `freezeable` — a freeze authority can freeze holder accounts (honeypot
//!   vector);
//! * `nonTransferable` — the token cannot be transferred at all;
//! * `transferFeeEnable` — a transfer fee is configured (fee-rug vector);
//! * `mutableMetadata` — metadata can still be rewritten.
//!
//! FAIL-CLOSED discipline: the official Solana example shows many fields as
//! `null` (e.g. the wsOL sample). `null` is UNKNOWN, never `false` — a missing
//! or null gating field errors instead of passing clean. `risk_score` and
//! `top10HolderPercent` are reported in the detail string but NEVER gate:
//! their scales/thresholds are provider policy, not a verified verdict, and
//! concentration is already gated on-chain by `gates.rs`. The EVM-only
//! fields (`honeypot`, tax) do not exist on the Solana branch; an EVM-shaped
//! payload is rejected as chain drift.

use serde_json::Value;

use bot_core::error::{BotError, BotResult};

use super::super::external::ExternalSignal;

/// (response field, flag label) for the four verified capability booleans.
const BOOL_FLAGS: [(&str, &str); 4] = [
    ("freezeable", "freezeable"),
    ("nonTransferable", "non_transferable"),
    ("transferFeeEnable", "transfer_fee_enabled"),
    ("mutableMetadata", "mutable_metadata"),
];

/// Parse a Solana-branch `token_security` envelope.
pub fn parse_token_security(value: &Value) -> BotResult<ExternalSignal> {
    let success = value
        .get("success")
        .and_then(Value::as_bool)
        .ok_or_else(|| BotError::encoding("birdeye: missing success flag (layout drift)"))?;
    if !success {
        return Err(BotError::http("birdeye: success=false"));
    }
    let data = value
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| BotError::encoding("birdeye: missing data object (layout drift)"))?;
    if data.contains_key("honeypot") {
        return Err(BotError::encoding(
            "birdeye: EVM-shaped payload on the solana chain (chain drift)",
        ));
    }

    let mut flags: Vec<String> = Vec::new();
    for (field, label) in BOOL_FLAGS {
        match data.get(field) {
            Some(Value::Bool(true)) => flags.push(label.to_string()),
            Some(Value::Bool(false)) => {}
            _ => {
                return Err(BotError::encoding(format!(
                    "birdeye: {field} missing/null (unknown ⇒ fail closed)"
                )))
            }
        }
    }

    // Detail-only context. These NEVER gate (undocumented thresholds); they
    // are included when present and numeric so an operator can review them.
    let mut context: Vec<String> = Vec::new();
    if let Some(score) = data.get("risk_score").and_then(Value::as_f64) {
        context.push(format!("risk_score={score:.3}"));
    }
    if let Some(top10) = data.get("top10HolderPercent").and_then(Value::as_f64) {
        context.push(format!("top10HolderPercent={top10:.3}"));
    }

    let flagged = !flags.is_empty();
    let mut detail = if flagged {
        format!("active risk flags: {}", flags.join(", "))
    } else {
        "no freeze/transfer-fee/non-transferable/mutable-metadata flags".to_string()
    };
    if !context.is_empty() {
        detail.push_str(&format!(" (context: {})", context.join(", ")));
    }
    Ok(ExternalSignal {
        flagged,
        source: "birdeye".to_string(),
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A clean Solana-branch payload per the verified example shape.
    fn clean_data() -> Value {
        json!({
            "creatorAddress": "Creator111111111111111111111111111111111111",
            "ownerAddress": null,
            "mutableMetadata": false,
            "freezeable": false,
            "freezeAuthority": null,
            "transferFeeEnable": false,
            "transferFeeData": null,
            "isToken2022": false,
            "nonTransferable": false,
            "top10HolderPercent": 0.21,
            "top10UserPercent": 0.18,
            "risk_score": 0.12,
            "jupStrictList": true,
            "liquidity": {"exit_liquidity": 1000.0, "current": 1200.0}
        })
    }

    fn wrap(data: Value) -> Value {
        json!({"data": data, "success": true})
    }

    #[test]
    fn a_clean_solana_payload_passes() {
        let signal = parse_token_security(&wrap(clean_data())).unwrap();
        assert!(!signal.flagged);
        assert_eq!(signal.source, "birdeye");
        assert!(signal.detail.contains("risk_score=0.120"));
    }

    #[test]
    fn each_capability_boolean_flags() {
        for (field, label) in BOOL_FLAGS {
            let mut data = clean_data();
            data[field] = json!(true);
            let signal = parse_token_security(&wrap(data)).unwrap();
            assert!(signal.flagged, "{field}=true must flag");
            assert!(signal.detail.contains(label));
        }
    }

    #[test]
    fn null_and_missing_gating_fields_are_unknown_not_false() {
        for (field, _) in BOOL_FLAGS {
            let mut data = clean_data();
            data[field] = json!(null);
            assert!(
                parse_token_security(&wrap(data)).is_err(),
                "{field}=null must error, never pass clean"
            );
            let mut data = clean_data();
            data.as_object_mut().unwrap().remove(field);
            assert!(parse_token_security(&wrap(data)).is_err());
        }
    }

    #[test]
    fn a_high_risk_score_alone_does_not_gate() {
        // Thresholds are undocumented provider policy; concentration is
        // gated on-chain elsewhere. Only capability booleans flag.
        let mut data = clean_data();
        data["risk_score"] = json!(0.99);
        data["top10HolderPercent"] = json!(0.95);
        let signal = parse_token_security(&wrap(data)).unwrap();
        assert!(!signal.flagged);
        assert!(signal.detail.contains("risk_score=0.990"));
    }

    #[test]
    fn envelope_failures_and_chain_drift_error() {
        assert!(parse_token_security(&json!({"data": clean_data(), "success": false})).is_err());
        assert!(parse_token_security(&json!({"data": clean_data()})).is_err());
        assert!(parse_token_security(&json!({"success": true})).is_err());
        let mut data = clean_data();
        data["honeypot"] = json!(false); // EVM-only field ⇒ wrong branch
        assert!(parse_token_security(&wrap(data)).is_err());
    }
}

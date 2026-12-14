//! GoPlus Solana token-security parser — verified against the official docs.
//!
//! Source of truth: `https://docs.gopluslabs.io/reference/solanatokensecurityusingget`
//! ("Token Security API for Solana (Beta)"), read 2026-11-26.
//!
//! Endpoint used: `GET /api/v1/solana/token_security?contract_addresses={mint}`
//! (one mint per request). Response: `{ code: int (1 = success), message,
//! result: map<mint, token> }`. Verified per-token fields used here:
//!
//! * authority objects `{ status: "1" = active / "0" = inactive, authority:
//!   [...] }` for `mintable`, `closable`, `balance_mutable_authority`,
//!   `metadata_mutable`, `transfer_fee_upgradable`, `transfer_hook_upgradable`,
//!   `default_account_state_upgradable`;
//! * `transfer_hook: [...]` (non-empty = a hook is installed);
//! * `default_account_state`: "0" uninitialized / "1" initialized / "2" frozen;
//! * `none_transferable`: "1" / "0".
//!
//! FAIL-CLOSED discipline: every field above is REQUIRED in the response.
//! The official schema does not say which fields may be omitted for a plain
//! SPL token, so a missing field is UNKNOWN, not "safe" — the parser errors
//! and the gate's `fail_closed` policy refuses the entry. An empty `result`
//! (the API knows nothing about the mint) is likewise an error, never a clean
//! verdict. Record a fixture before enabling this provider in production.

use serde_json::Value;

use bot_core::error::{BotError, BotResult};

use super::super::external::ExternalSignal;

/// The seven verified authority-status fields. An ACTIVE ("1") status on any
/// of them is a concrete rug vector (mint more supply, close accounts, mutate
/// balances/metadata, upgrade fees/hooks/account-state rules).
const AUTHORITY_FIELDS: [&str; 7] = [
    "mintable",
    "closable",
    "balance_mutable_authority",
    "metadata_mutable",
    "transfer_fee_upgradable",
    "transfer_hook_upgradable",
    "default_account_state_upgradable",
];

/// Parse a single-mint `token_security` response.
pub fn parse_token_security(value: &Value) -> BotResult<ExternalSignal> {
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| BotError::encoding("goplus: missing integer code (layout drift)"))?;
    if code != 1 {
        return Err(BotError::http(format!("goplus: response code {code}")));
    }
    let result = value
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| BotError::encoding("goplus: missing result object (layout drift)"))?;
    if result.is_empty() {
        return Err(BotError::encoding(
            "goplus: no security data for the requested mint (unknown ⇒ fail closed)",
        ));
    }
    if result.len() != 1 {
        return Err(BotError::encoding(
            "goplus: expected exactly one token entry for a single-mint request",
        ));
    }
    let token = result
        .values()
        .next()
        .ok_or_else(|| BotError::encoding("goplus: empty result"))?;

    let mut flags: Vec<String> = Vec::new();
    for field in AUTHORITY_FIELDS {
        let entry = token.get(field).ok_or_else(|| {
            BotError::encoding(format!("goplus: missing {field} (unknown ⇒ fail closed)"))
        })?;
        let status = entry.get("status").and_then(Value::as_str).ok_or_else(|| {
            BotError::encoding(format!("goplus: {field}.status missing (layout drift)"))
        })?;
        match status {
            "1" => flags.push(field.to_string()),
            "0" => {}
            other => {
                return Err(BotError::encoding(format!(
                    "goplus: {field}.status '{other}' outside the verified vocabulary"
                )))
            }
        }
    }
    let hooks = token
        .get("transfer_hook")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            BotError::encoding("goplus: missing transfer_hook (unknown ⇒ fail closed)")
        })?;
    if !hooks.is_empty() {
        flags.push("transfer_hook".to_string());
    }
    let account_state = token
        .get("default_account_state")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BotError::encoding("goplus: missing default_account_state (unknown ⇒ fail closed)")
        })?;
    match account_state {
        "0" | "1" => {}
        "2" => flags.push("default_account_state_frozen".to_string()),
        other => {
            return Err(BotError::encoding(format!(
                "goplus: default_account_state '{other}' outside the verified vocabulary"
            )))
        }
    }
    let none_transferable = token
        .get("none_transferable")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BotError::encoding("goplus: missing none_transferable (unknown ⇒ fail closed)")
        })?;
    match none_transferable {
        "0" => {}
        "1" => flags.push("none_transferable".to_string()),
        other => {
            return Err(BotError::encoding(format!(
                "goplus: none_transferable '{other}' outside the verified vocabulary"
            )))
        }
    }

    let flagged = !flags.is_empty();
    let detail = if flagged {
        format!("active risk flags: {}", flags.join(", "))
    } else {
        "no active authority/hook/transfer flags".to_string()
    };
    Ok(ExternalSignal {
        flagged,
        source: "goplus".to_string(),
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn authority(status: &str) -> Value {
        json!({"status": status, "authority": []})
    }

    /// A clean token per the verified schema: every authority inactive, no
    /// hook, initialized account state, transferable.
    fn clean_token() -> Value {
        json!({
            "mintable": authority("0"),
            "closable": authority("0"),
            "balance_mutable_authority": authority("0"),
            "metadata_mutable": authority("0"),
            "transfer_fee_upgradable": authority("0"),
            "transfer_hook_upgradable": authority("0"),
            "default_account_state_upgradable": authority("0"),
            "transfer_hook": [],
            "default_account_state": "1",
            "none_transferable": "0",
            "metadata": {"name": "Test", "symbol": "TST"},
            "trusted_token": 0
        })
    }

    fn wrap(token: Value) -> Value {
        json!({"code": 1, "message": "OK", "result": {"MintAddress111111111111111111111111111111111": token}})
    }

    #[test]
    fn a_fully_inactive_token_is_clean() {
        let signal = parse_token_security(&wrap(clean_token())).unwrap();
        assert!(!signal.flagged);
        assert_eq!(signal.source, "goplus");
    }

    #[test]
    fn each_active_authority_flags() {
        for field in AUTHORITY_FIELDS {
            let mut token = clean_token();
            token[field] = authority("1");
            let signal = parse_token_security(&wrap(token)).unwrap();
            assert!(signal.flagged, "{field} active must flag");
            assert!(signal.detail.contains(field));
        }
    }

    #[test]
    fn hook_frozen_state_and_non_transferable_flag() {
        let mut token = clean_token();
        token["transfer_hook"] = json!([{"address": "Hook111", "malicious_address": 0}]);
        assert!(parse_token_security(&wrap(token)).unwrap().flagged);
        let mut token = clean_token();
        token["default_account_state"] = json!("2");
        assert!(parse_token_security(&wrap(token)).unwrap().flagged);
        let mut token = clean_token();
        token["none_transferable"] = json!("1");
        assert!(parse_token_security(&wrap(token)).unwrap().flagged);
    }

    #[test]
    fn a_non_success_code_is_a_failure() {
        let mut body = wrap(clean_token());
        body["code"] = json!(0);
        assert!(parse_token_security(&body).is_err());
        assert!(parse_token_security(&json!({"message": "OK"})).is_err());
    }

    #[test]
    fn unknown_mint_and_multi_entry_results_are_failures() {
        assert!(parse_token_security(&json!({"code": 1, "result": {}})).is_err());
        let body = json!({"code": 1, "result": {"a": clean_token(), "b": clean_token()}});
        assert!(parse_token_security(&body).is_err());
    }

    #[test]
    fn a_missing_field_is_unknown_not_safe() {
        for field in AUTHORITY_FIELDS {
            let mut token = clean_token();
            token.as_object_mut().unwrap().remove(field);
            assert!(
                parse_token_security(&wrap(token)).is_err(),
                "missing {field} must error, never pass clean"
            );
        }
        for field in [
            "transfer_hook",
            "default_account_state",
            "none_transferable",
        ] {
            let mut token = clean_token();
            token.as_object_mut().unwrap().remove(field);
            assert!(parse_token_security(&wrap(token)).is_err());
        }
    }

    #[test]
    fn status_values_outside_the_verified_vocabulary_error() {
        let mut token = clean_token();
        token["mintable"] = authority("2");
        assert!(parse_token_security(&wrap(token)).is_err());
        let mut token = clean_token();
        token["default_account_state"] = json!("9");
        assert!(parse_token_security(&wrap(token)).is_err());
    }
}

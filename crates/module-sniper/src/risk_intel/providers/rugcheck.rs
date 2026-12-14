//! RugCheck provider parser — verified against the official swagger.
//!
//! Source of truth: `https://api.rugcheck.xyz/swagger/doc.json` (swagger 2.0,
//! host `api.rugcheck.xyz`), read 2026-11-26.
//!
//! Endpoint used: `GET /v1/tokens/{mint}/report/summary` →
//! `dto.TokenCheckSummary { error: string, lpLockedPct: number, mint: string,
//! risks: [Risk], score: int, score_normalised: int, tokenProgram: string,
//! tokenType: string }`, with `rugcheck_api.Risk { name, level, value,
//! description, score }`. The read endpoint needs no auth; 404 = token not
//! found, 429 = rate limited (the client's breaker handles both as failures).
//!
//! SEMANTICS DISCIPLINE: the swagger documents the FIELDS but not the score
//! scale or the `level` vocabulary. Rather than invent a threshold, this
//! parser is fail-closed: ANY entry in `risks` flags the token; an empty
//! `risks` array is the only clean verdict. `score` / `score_normalised` are
//! deliberately NOT used for gating — their meaning is undocumented. If an
//! operator records fixtures that pin down the semantics, a stricter parser
//! can replace this one behind the same injected-parser interface.

use serde_json::Value;

use bot_core::error::{BotError, BotResult};

use super::super::external::ExternalSignal;

/// Parse a `dto.TokenCheckSummary` body. Missing/mistyped `risks` is layout
/// drift ⇒ Err (never a fabricated clean verdict). A non-empty `error`
/// string is the provider reporting its own failure ⇒ Err.
pub fn parse_summary(value: &Value) -> BotResult<ExternalSignal> {
    let obj = value
        .as_object()
        .ok_or_else(|| BotError::encoding("rugcheck: summary is not a JSON object"))?;
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        if !err.trim().is_empty() {
            return Err(BotError::http(format!("rugcheck: provider error: {err}")));
        }
    }
    let risks = obj
        .get("risks")
        .and_then(Value::as_array)
        .ok_or_else(|| BotError::encoding("rugcheck: missing risks array (layout drift)"))?;
    let mut parts: Vec<String> = Vec::with_capacity(risks.len());
    for risk in risks {
        let name = risk
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| BotError::encoding("rugcheck: risk entry without name"))?;
        let level = risk
            .get("level")
            .and_then(Value::as_str)
            .ok_or_else(|| BotError::encoding("rugcheck: risk entry without level"))?;
        parts.push(format!("{name}({level})"));
    }
    let flagged = !risks.is_empty();
    let detail = if flagged {
        format!("risks reported: {}", parts.join(", "))
    } else {
        "no risks reported".to_string()
    };
    Ok(ExternalSignal {
        flagged,
        source: "rugcheck".to_string(),
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Shape per dto.TokenCheckSummary in the official swagger.
    fn summary(risks: Value) -> Value {
        json!({
            "error": "",
            "lpLockedPct": 0.0,
            "risks": risks,
            "score": 1200,
            "score_normalised": 42,
            "tokenProgram": "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            "tokenType": ""
        })
    }

    #[test]
    fn an_empty_risks_array_is_the_only_clean_verdict() {
        let signal = parse_summary(&summary(json!([]))).unwrap();
        assert!(!signal.flagged);
        assert_eq!(signal.source, "rugcheck");
    }

    #[test]
    fn any_reported_risk_flags_fail_closed() {
        // The level vocabulary is undocumented, so even a "warn" flags.
        let signal = parse_summary(&summary(json!([
            {"name": "Low Liquidity", "level": "warn", "value": "", "description": "", "score": 100}
        ])))
        .unwrap();
        assert!(signal.flagged);
        assert!(signal.detail.contains("Low Liquidity(warn)"));
    }

    #[test]
    fn a_provider_error_string_is_a_failure_not_a_verdict() {
        let mut body = summary(json!([]));
        body["error"] = json!("token not found");
        assert!(parse_summary(&body).is_err());
    }

    #[test]
    fn missing_or_mistyped_risks_is_layout_drift() {
        assert!(parse_summary(&json!({})).is_err());
        assert!(parse_summary(&json!({"risks": "none"})).is_err());
        assert!(parse_summary(&json!([])).is_err());
        // A risk entry missing its verified fields is drift, not a clean pass.
        assert!(parse_summary(&summary(json!([{"name": "x"}]))).is_err());
        assert!(parse_summary(&summary(json!([{"level": "warn"}]))).is_err());
    }

    #[test]
    fn score_fields_are_ignored_for_gating() {
        // A high undocumented score with no risks does not flag; a low one
        // with risks does. Gating never reads the score.
        let mut body = summary(json!([]));
        body["score_normalised"] = json!(99);
        assert!(!parse_summary(&body).unwrap().flagged);
        let mut body = summary(json!([
            {"name": "Freeze Authority still enabled", "level": "danger", "value": "", "description": "", "score": 500}
        ]));
        body["score_normalised"] = json!(1);
        assert!(parse_summary(&body).unwrap().flagged);
    }
}

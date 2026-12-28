//! Provenance- and freshness-checked Telegram gate display (#50).
//!
//! `PanelGates::verdict()` used to display `GateVerdict::Clear` from any
//! non-empty list of `passed: true` checks, even when the caller supplied no
//! observation source, no timestamp, or a stale/future timestamp. A "clear"
//! line in a trading panel is a money-safety statement: showing it without
//! provenance and a freshness bound fabricates authorization-looking
//! evidence.
//!
//! This std-only guard pins the display policy used by `push_gates`:
//!
//! * a failed check always displays `Blocked` (conservative, never `Clear`);
//! * `Clear` is allowed ONLY with non-empty checks, a non-blank `source`, and
//!   an `as_of_ms` within `[now_ms - max_age_ms, now_ms]`;
//! * every other shape displays `Unknown` ("we do not know"), never `Clear`;
//! * `StatePanelSource::gates` still returns `Ok(None)` because no verified
//!   persisted gate-observation source exists.

use std::fmt;

/// Observations supplied by the caller for one gate summary.
#[derive(Debug, Clone, Copy)]
pub struct GateObservation<'a> {
    /// One `passed` flag per supplied check.
    pub checks: &'a [bool],
    /// Provenance label (engine/policy that made the observation).
    pub source: Option<&'a str>,
    /// Unix ms of the observation.
    pub as_of_ms: Option<i64>,
}

/// What the panel is allowed to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDisplay {
    Clear,
    Blocked,
    Unknown,
}

/// Why an observation cannot substantiate `Clear`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvenanceFailure {
    NoChecks,
    MissingSource,
    MissingTimestamp,
    FutureTimestamp,
    StaleTimestamp,
    InvalidBounds,
}

impl fmt::Display for ProvenanceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::NoChecks => "no gate checks were observed",
            Self::MissingSource => "gate observation has no provenance source",
            Self::MissingTimestamp => "gate observation has no as_of_ms timestamp",
            Self::FutureTimestamp => "gate observation is dated in the future",
            Self::StaleTimestamp => "gate observation is older than the freshness bound",
            Self::InvalidBounds => "gate freshness bound or clock is invalid",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ProvenanceFailure {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateHonestyViolation {
    /// A `Clear` display was produced without valid provenance and freshness.
    FabricatedClear,
    /// A source contract needle is missing from production code.
    MissingContract(&'static str),
}

impl fmt::Display for GateHonestyViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FabricatedClear => {
                f.write_str("gate Clear display requires source provenance and fresh as_of_ms")
            }
            Self::MissingContract(needle) => {
                write!(f, "gate honesty source contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for GateHonestyViolation {}

/// Verify the observation carries provenance and a fresh, non-future clock.
pub fn verify_provenance(
    obs: GateObservation<'_>,
    now_ms: i64,
    max_age_ms: i64,
) -> Result<(), ProvenanceFailure> {
    if obs.checks.is_empty() {
        return Err(ProvenanceFailure::NoChecks);
    }
    if now_ms <= 0 || max_age_ms < 0 {
        return Err(ProvenanceFailure::InvalidBounds);
    }
    if obs.source.map(str::trim).unwrap_or("").is_empty() {
        return Err(ProvenanceFailure::MissingSource);
    }
    let Some(as_of) = obs.as_of_ms else {
        return Err(ProvenanceFailure::MissingTimestamp);
    };
    if as_of <= 0 {
        return Err(ProvenanceFailure::MissingTimestamp);
    }
    if as_of > now_ms {
        return Err(ProvenanceFailure::FutureTimestamp);
    }
    if now_ms.saturating_sub(as_of) > max_age_ms {
        return Err(ProvenanceFailure::StaleTimestamp);
    }
    Ok(())
}

/// The only honest display for the observation. A failed check blocks; a
/// passed observation without verified provenance and freshness is `Unknown`.
pub fn allowed_display(obs: GateObservation<'_>, now_ms: i64, max_age_ms: i64) -> GateDisplay {
    if obs.checks.iter().any(|passed| !passed) {
        return GateDisplay::Blocked;
    }
    match verify_provenance(obs, now_ms, max_age_ms) {
        Ok(()) => GateDisplay::Clear,
        Err(_) => GateDisplay::Unknown,
    }
}

/// Fail-closed assertion that a produced display never claims `Clear` without
/// valid provenance and freshness.
pub fn verify_display_is_honest(
    display: GateDisplay,
    obs: GateObservation<'_>,
    now_ms: i64,
    max_age_ms: i64,
) -> Result<(), GateHonestyViolation> {
    if display == GateDisplay::Clear && verify_provenance(obs, now_ms, max_age_ms).is_err() {
        return Err(GateHonestyViolation::FabricatedClear);
    }
    Ok(())
}

/// Verify `token_card.rs` routes display through `verified_verdict` and
/// preserves the "unknown" and "not an authorization" notices.
pub fn verify_token_card_source(source: &str) -> Result<(), GateHonestyViolation> {
    for needle in [
        "pub fn verified_verdict(&self, now_ms: i64, max_age_ms: i64) -> GateVerdict",
        "g.verified_verdict(now_ms, max_age_ms)",
        "pub fn render_token_card_at(",
        "\"panel.gates_unknown\"",
        "\"panel.gates_note\"",
    ] {
        if !source.contains(needle) {
            return Err(GateHonestyViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// Verify `panel/mod.rs` supplies a real clock and TTL to the renderer.
pub fn verify_panel_compose_source(source: &str) -> Result<(), GateHonestyViolation> {
    for needle in ["render_token_card_at(", "req.now,", "req.ttl_secs"] {
        if !source.contains(needle) {
            return Err(GateHonestyViolation::MissingContract(needle));
        }
    }
    Ok(())
}

/// Verify the server panel source keeps the honest `Ok(None)` gate boundary.
pub fn verify_server_gate_source(source: &str) -> Result<(), GateHonestyViolation> {
    for needle in [
        "async fn gates(",
        "Ok(None)",
        "no verified persisted source",
    ] {
        if !source.contains(needle) {
            return Err(GateHonestyViolation::MissingContract(needle));
        }
    }
    if source.contains("PanelGates {") {
        return Err(GateHonestyViolation::FabricatedClear);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000_000;
    const MAX_AGE: i64 = 120_000;

    fn passing() -> GateObservation<'static> {
        GateObservation {
            checks: &[true, true],
            source: Some("risk-engine"),
            as_of_ms: Some(NOW - 1_000),
        }
    }

    #[test]
    fn production_token_card_source_is_provenance_checked() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/panel/token_card.rs"
        ))
        .expect("token_card.rs readable");
        assert_eq!(verify_token_card_source(&src), Ok(()));
    }

    #[test]
    fn production_compose_source_passes_clock_and_ttl() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/panel/mod.rs"))
            .expect("panel/mod.rs readable");
        assert_eq!(verify_panel_compose_source(&src), Ok(()));
    }

    #[test]
    fn production_server_gate_source_keeps_unknown_boundary() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../server/src/telegram_panel_source.rs"
        ))
        .expect("telegram_panel_source.rs readable");
        assert_eq!(verify_server_gate_source(&src), Ok(()));
    }

    #[test]
    fn verified_passing_observation_may_display_clear() {
        let obs = passing();
        assert_eq!(verify_provenance(obs, NOW, MAX_AGE), Ok(()));
        assert_eq!(allowed_display(obs, NOW, MAX_AGE), GateDisplay::Clear);
        assert_eq!(
            verify_display_is_honest(GateDisplay::Clear, obs, NOW, MAX_AGE),
            Ok(())
        );
    }

    #[test]
    fn missing_provenance_or_timestamp_never_displays_clear() {
        let mut no_source = passing();
        no_source.source = Some("  ");
        assert_eq!(
            verify_provenance(no_source, NOW, MAX_AGE),
            Err(ProvenanceFailure::MissingSource)
        );
        assert_eq!(
            allowed_display(no_source, NOW, MAX_AGE),
            GateDisplay::Unknown
        );
        assert_eq!(
            verify_display_is_honest(GateDisplay::Clear, no_source, NOW, MAX_AGE),
            Err(GateHonestyViolation::FabricatedClear)
        );

        let mut no_ts = passing();
        no_ts.as_of_ms = None;
        assert_eq!(
            verify_provenance(no_ts, NOW, MAX_AGE),
            Err(ProvenanceFailure::MissingTimestamp)
        );
        assert_eq!(allowed_display(no_ts, NOW, MAX_AGE), GateDisplay::Unknown);
    }

    #[test]
    fn stale_future_and_empty_observations_never_display_clear() {
        let mut stale = passing();
        stale.as_of_ms = Some(NOW - MAX_AGE - 1);
        assert_eq!(
            verify_provenance(stale, NOW, MAX_AGE),
            Err(ProvenanceFailure::StaleTimestamp)
        );
        assert_eq!(allowed_display(stale, NOW, MAX_AGE), GateDisplay::Unknown);

        let mut future = passing();
        future.as_of_ms = Some(NOW + 1);
        assert_eq!(
            verify_provenance(future, NOW, MAX_AGE),
            Err(ProvenanceFailure::FutureTimestamp)
        );
        assert_eq!(allowed_display(future, NOW, MAX_AGE), GateDisplay::Unknown);

        let mut empty = passing();
        empty.checks = &[];
        assert_eq!(
            verify_provenance(empty, NOW, MAX_AGE),
            Err(ProvenanceFailure::NoChecks)
        );
        assert_eq!(allowed_display(empty, NOW, MAX_AGE), GateDisplay::Unknown);
    }

    #[test]
    fn a_failed_check_blocks_even_without_provenance() {
        let obs = GateObservation {
            checks: &[true, false],
            source: None,
            as_of_ms: None,
        };
        assert_eq!(allowed_display(obs, NOW, MAX_AGE), GateDisplay::Blocked);
        assert_eq!(
            verify_display_is_honest(GateDisplay::Blocked, obs, NOW, MAX_AGE),
            Ok(())
        );
    }

    #[test]
    fn invalid_bounds_are_refused() {
        assert_eq!(
            verify_provenance(passing(), NOW, -1),
            Err(ProvenanceFailure::InvalidBounds)
        );
        assert_eq!(
            verify_provenance(passing(), 0, MAX_AGE),
            Err(ProvenanceFailure::InvalidBounds)
        );
    }

    #[test]
    fn fabricated_server_gate_source_fails_closed() {
        let bad = "async fn gates(&self, _mint: &str, _now_ms: i64) -> Result<Option<PanelGates>, PanelDataError> { Ok(Some(PanelGates { checks: vec![GateCheck { label: \"honeypot\".into(), passed: true }], source: None, as_of_ms: None })) }";
        assert_eq!(
            verify_server_gate_source(bad),
            Err(GateHonestyViolation::MissingContract("Ok(None)"))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(GateHonestyViolation::FabricatedClear
            .to_string()
            .contains("provenance"));
        assert!(ProvenanceFailure::StaleTimestamp
            .to_string()
            .contains("freshness"));
    }
}

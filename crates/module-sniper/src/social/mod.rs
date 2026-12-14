//! Social signal intake (`[sniper.social]`) — candidates, never authority.
//!
//! A contract address mentioned on X or in a Telegram channel is a LEAD.
//! This module turns recorded posts into [`SocialSignal`] candidates; every
//! candidate still passes the full sniper pipeline (gates, risk engine,
//! execution guards) before anything trades. `require_all_gates = false` is
//! refused by config validation, and intake re-checks it defensively.
//!
//! Source discipline (the `layout_verified` pattern):
//! * a source must be enabled, named (`x_feed` / `telegram_channels`), have a
//!   non-empty target, and declare `layout_verified = true` — an unverified
//!   feed shape is REFUSED, never guessed;
//! * there is no built-in endpoint and no live fetch in this module: intake
//!   consumes recorded [`SocialPost`] payloads (fixtures or a future verified
//!   adapter). Wiring a live X/Telegram adapter requires reading that
//!   platform's CURRENT API docs and recording a fixture first;
//! * a post older than `max_post_age_secs` is stale and yields nothing —
//!   an old mention is not a fresh signal;
//! * every refusal is reported with a reason, never a silent skip.

pub mod extract;

use bot_core::config::{SocialSignalConfig, SocialSourceConfig};
use chrono::{DateTime, Duration, Utc};
use solana_sdk::pubkey::Pubkey;

pub use extract::{extract_mints, plausible_mint, MAX_CANDIDATES_PER_POST};

/// The closed source-kind vocabulary.
pub const SOURCE_KINDS: [&str; 2] = ["x_feed", "telegram_channels"];

/// One recorded social post, as a verified adapter (or fixture) delivers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocialPost {
    pub text: String,
    pub posted_at: DateTime<Utc>,
}

/// One extracted candidate. Carries its provenance so a downstream gate can
/// report WHERE the lead came from; it carries no authority to trade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocialSignal {
    pub mint: Pubkey,
    /// `x_feed` or `telegram_channels`.
    pub source_kind: String,
    /// The configured endpoint / channel handle the post came from.
    pub target: String,
    pub posted_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
}

/// Why a source or post was refused. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRefusal {
    /// Social intake or this source is disabled.
    Disabled,
    /// The source kind is outside the closed vocabulary.
    UnknownKind,
    /// The source has no endpoint / channel handle.
    EmptyTarget,
    /// The feed's payload shape was not verified (`layout_verified = false`).
    LayoutUnverified,
    /// `require_all_gates` was turned off — never allowed.
    GatesBypassRequested,
    /// The post is older than `max_post_age_secs`.
    StalePost,
}

impl SourceRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceRefusal::Disabled => "disabled",
            SourceRefusal::UnknownKind => "unknown_kind",
            SourceRefusal::EmptyTarget => "empty_target",
            SourceRefusal::LayoutUnverified => "layout_unverified",
            SourceRefusal::GatesBypassRequested => "gates_bypass_requested",
            SourceRefusal::StalePost => "stale_post",
        }
    }
}

/// The outcome of feeding one source's posts through intake.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntakeReport {
    pub signals: Vec<SocialSignal>,
    /// Source-level refusal (the whole source was refused), if any.
    pub source_refusal: Option<SourceRefusal>,
    /// Posts dropped as stale (counted, not silent).
    pub stale_posts: usize,
    /// Posts that parsed but mentioned no plausible mint.
    pub empty_posts: usize,
}

/// Check a source's configuration gate. `Ok(())` means intake may parse its
/// posts; `Err(reason)` is the explicit refusal.
pub fn source_gate(
    cfg: &SocialSignalConfig,
    source: &SocialSourceConfig,
) -> Result<(), SourceRefusal> {
    if !cfg.enabled || !source.enabled {
        return Err(SourceRefusal::Disabled);
    }
    if !cfg.require_all_gates {
        return Err(SourceRefusal::GatesBypassRequested);
    }
    if !SOURCE_KINDS.contains(&source.kind.trim()) {
        return Err(SourceRefusal::UnknownKind);
    }
    if source.target.trim().is_empty() {
        return Err(SourceRefusal::EmptyTarget);
    }
    if !source.layout_verified {
        return Err(SourceRefusal::LayoutUnverified);
    }
    Ok(())
}

/// Feed one source's recorded posts through intake at `now`.
///
/// A refused source yields an empty report carrying the refusal reason.
/// Fresh posts yield one signal per distinct plausible mint (bounded by
/// [`MAX_CANDIDATES_PER_POST`]); stale and empty posts are counted.
pub fn intake(
    cfg: &SocialSignalConfig,
    source: &SocialSourceConfig,
    posts: &[SocialPost],
    now: DateTime<Utc>,
) -> IntakeReport {
    let mut report = IntakeReport::default();
    if let Err(reason) = source_gate(cfg, source) {
        report.source_refusal = Some(reason);
        return report;
    }
    let max_age = Duration::seconds(cfg.max_post_age_secs as i64);
    for post in posts {
        // A post from the future is not fresh evidence either.
        if post.posted_at > now || now.signed_duration_since(post.posted_at) > max_age {
            report.stale_posts += 1;
            continue;
        }
        let mints = extract_mints(&post.text);
        if mints.is_empty() {
            report.empty_posts += 1;
            continue;
        }
        for mint in mints {
            report.signals.push(SocialSignal {
                mint,
                source_kind: source.kind.trim().to_string(),
                target: source.target.trim().to_string(),
                posted_at: post.posted_at,
                observed_at: now,
            });
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SocialSignalConfig {
        SocialSignalConfig {
            enabled: true,
            max_post_age_secs: 120,
            require_all_gates: true,
            ..SocialSignalConfig::default()
        }
    }

    fn source() -> SocialSourceConfig {
        SocialSourceConfig {
            kind: "telegram_channels".into(),
            enabled: true,
            target: "@some_channel".into(),
            credential_env: String::new(),
            layout_verified: true,
            poll_interval_secs: 15,
        }
    }

    fn addr(n: u8) -> String {
        Pubkey::new_from_array([n; 32]).to_string()
    }

    fn post(text: String, age_secs: i64) -> SocialPost {
        SocialPost {
            text,
            posted_at: Utc::now() - Duration::seconds(age_secs),
        }
    }

    #[test]
    fn a_verified_source_yields_candidates_with_provenance() {
        let now = Utc::now();
        let posts = vec![post(format!("CA {}", addr(4)), 10)];
        let report = intake(&cfg(), &source(), &posts, now);
        assert_eq!(report.source_refusal, None);
        assert_eq!(report.signals.len(), 1);
        assert_eq!(report.signals[0].mint.to_string(), addr(4));
        assert_eq!(report.signals[0].source_kind, "telegram_channels");
        assert_eq!(report.signals[0].target, "@some_channel");
    }

    #[test]
    fn an_unverified_layout_is_refused_not_guessed() {
        let mut s = source();
        s.layout_verified = false;
        let report = intake(
            &cfg(),
            &s,
            &[post(format!("CA {}", addr(4)), 1)],
            Utc::now(),
        );
        assert_eq!(report.source_refusal, Some(SourceRefusal::LayoutUnverified));
        assert!(report.signals.is_empty());
    }

    #[test]
    fn every_source_gate_is_explicit() {
        let now = Utc::now();
        let mut c = cfg();
        c.enabled = false;
        assert_eq!(source_gate(&c, &source()), Err(SourceRefusal::Disabled));
        c = cfg();
        let mut s = source();
        s.enabled = false;
        assert_eq!(source_gate(&c, &s), Err(SourceRefusal::Disabled));
        s = source();
        s.kind = "discord".into();
        assert_eq!(source_gate(&c, &s), Err(SourceRefusal::UnknownKind));
        s = source();
        s.target = "  ".into();
        assert_eq!(source_gate(&c, &s), Err(SourceRefusal::EmptyTarget));
        c.require_all_gates = false;
        assert_eq!(
            source_gate(&c, &source()),
            Err(SourceRefusal::GatesBypassRequested)
        );
        let _ = now;
    }

    #[test]
    fn stale_and_future_posts_are_counted_not_signals() {
        let now = Utc::now();
        let posts = vec![
            post(format!("CA {}", addr(4)), 300), // too old
            SocialPost {
                text: format!("CA {}", addr(5)),
                posted_at: now + Duration::seconds(30),
            },
        ];
        let report = intake(&cfg(), &source(), &posts, now);
        assert_eq!(report.stale_posts, 2);
        assert!(report.signals.is_empty());
    }

    #[test]
    fn a_post_without_a_plausible_mint_is_empty_not_an_error() {
        let report = intake(
            &cfg(),
            &source(),
            &[post("gm ser, no ca".into(), 5)],
            Utc::now(),
        );
        assert_eq!(report.empty_posts, 1);
        assert!(report.signals.is_empty());
        assert_eq!(report.source_refusal, None);
    }

    #[test]
    fn x_feed_is_a_valid_kind_and_signals_stay_bounded() {
        let mut s = source();
        s.kind = "x_feed".into();
        s.target = "https://x.com/i/lists/123".into();
        let mut text = String::new();
        for i in 0..(MAX_CANDIDATES_PER_POST + 3) {
            text.push_str(&addr(i as u8 + 2));
            text.push(' ');
        }
        let report = intake(&cfg(), &s, &[post(text, 5)], Utc::now());
        assert_eq!(report.signals.len(), MAX_CANDIDATES_PER_POST);
        assert!(report.signals.iter().all(|sig| sig.source_kind == "x_feed"));
    }
}

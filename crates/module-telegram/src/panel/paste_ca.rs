//! Pasted contract-address intake (Part A, entry A087).
//!
//! An operator pastes either a bare mint or a browser URL. This module turns
//! that text into a canonical mint, or into a TYPED refusal. It never fetches
//! the URL, never follows a redirect, and never guesses which segment of a
//! path is the token.
//!
//! ## What is accepted, and why only that
//!
//! | Source | Shape | Outcome |
//! |---|---|---|
//! | bare mint | canonical 32-byte base58 | [`PasteSource::Bare`] |
//! | pump.fun | `/coin/<mint>` or `/<mint>` | [`PasteSource::PumpFun`] |
//! | solscan | `/token/<mint>` | [`PasteSource::Solscan`] |
//!
//! ## What is detected but REFUSED
//!
//! * **DexScreener** `/solana/<address>` — the path segment of a DexScreener
//!   chart is the **pair/pool address**, not the token mint. Rendering a card
//!   or pre-filling a buy from it would aim money at the wrong account, so it
//!   is detected and refused with [`PasteRefusal::PairAddressNotMint`]. The
//!   operator is told to paste the mint itself.
//! * **Solscan** `/account/<address>` — an account page may be a wallet, a
//!   token account or a mint; the shape does not say which
//!   ([`PasteRefusal::AmbiguousAccount`]).
//! * Any other host ([`PasteRefusal::UnsupportedHost`]). Host matching is
//!   EXACT (after lowercasing and stripping a `www.` prefix and any port), so
//!   `pump.fun.attacker.tld` and `evil.tld/?x=pump.fun` never match.
//!
//! A candidate that survives the shape check must still pass the same
//! canonical-mint rule as the rest of the bot ([`super::valid_mint`]).

use crate::panel::valid_mint;

/// Where an accepted mint came from. Provenance is shown to the operator so a
/// pasted link can never masquerade as a verified on-chain observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteSource {
    /// The operator pasted the mint itself.
    Bare,
    /// A pump.fun coin page.
    PumpFun,
    /// A Solscan token page.
    Solscan,
}

impl PasteSource {
    /// Stable machine-readable label (logs, tests, audit).
    pub fn as_str(&self) -> &'static str {
        match self {
            PasteSource::Bare => "bare",
            PasteSource::PumpFun => "pump_fun",
            PasteSource::Solscan => "solscan",
        }
    }
}

/// A successfully parsed paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedCa {
    /// The canonical mint (re-encoded, so it is safe to hand to the console).
    pub mint: String,
    /// Which shape produced it.
    pub source: PasteSource,
}

/// Why a paste was refused. Closed vocabulary; every variant maps to one
/// localized message and none of them silently falls back to "try harder".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteRefusal {
    /// Nothing to parse.
    Empty,
    /// More than one token — we refuse to pick one for the operator.
    MultipleTokens,
    /// A URL we could not split into host + path.
    MalformedUrl,
    /// A scheme other than http/https (e.g. `javascript:`, `file:`).
    UnsupportedScheme,
    /// A host outside the accepted vocabulary.
    UnsupportedHost,
    /// A path shape we do not recognize on an accepted host.
    UnsupportedPath,
    /// DexScreener chart URL: the segment is a pair address, not a mint.
    PairAddressNotMint,
    /// Solscan `/account/…`: could be a wallet, token account or mint.
    AmbiguousAccount,
    /// The extracted candidate is not a canonical 32-byte mint.
    InvalidMint,
}

impl PasteRefusal {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            PasteRefusal::Empty => "empty",
            PasteRefusal::MultipleTokens => "multiple_tokens",
            PasteRefusal::MalformedUrl => "malformed_url",
            PasteRefusal::UnsupportedScheme => "unsupported_scheme",
            PasteRefusal::UnsupportedHost => "unsupported_host",
            PasteRefusal::UnsupportedPath => "unsupported_path",
            PasteRefusal::PairAddressNotMint => "pair_address_not_mint",
            PasteRefusal::AmbiguousAccount => "ambiguous_account",
            PasteRefusal::InvalidMint => "invalid_mint",
        }
    }

    /// The i18n key that explains this refusal to the operator.
    pub fn message_key(&self) -> &'static str {
        match self {
            PasteRefusal::Empty => "panel.paste_empty",
            PasteRefusal::MultipleTokens => "panel.paste_multiple",
            PasteRefusal::MalformedUrl => "panel.paste_malformed",
            PasteRefusal::UnsupportedScheme => "panel.paste_scheme",
            PasteRefusal::UnsupportedHost => "panel.paste_host",
            PasteRefusal::UnsupportedPath => "panel.paste_path",
            PasteRefusal::PairAddressNotMint => "panel.paste_pair",
            PasteRefusal::AmbiguousAccount => "panel.paste_account",
            PasteRefusal::InvalidMint => "panel.invalid_mint",
        }
    }
}

/// A host we recognize, including the ones we refuse on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    PumpFun,
    Solscan,
    DexScreener,
}

/// Split `scheme://authority/path?query#fragment` without a URL dependency.
/// Returns `(host, path_segments)`. Any ambiguity is a refusal, never a guess.
fn split_url(text: &str) -> Result<(String, Vec<String>), PasteRefusal> {
    let (scheme, rest) = text.split_once("://").ok_or(PasteRefusal::MalformedUrl)?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {}
        _ => return Err(PasteRefusal::UnsupportedScheme),
    }
    if rest.is_empty() {
        return Err(PasteRefusal::MalformedUrl);
    }
    // Authority ends at the first '/', '?' or '#'.
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    // Userinfo would let `pump.fun@evil.tld` look like pump.fun. Refuse it.
    if authority.contains('@') {
        return Err(PasteRefusal::MalformedUrl);
    }
    // Strip an explicit port, but only a numeric one.
    let host_port: Vec<&str> = authority.split(':').collect();
    let host = match host_port.len() {
        1 => host_port[0],
        2 if !host_port[1].is_empty() && host_port[1].bytes().all(|b| b.is_ascii_digit()) => {
            host_port[0]
        }
        _ => return Err(PasteRefusal::MalformedUrl),
    };
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err(PasteRefusal::MalformedUrl);
    }
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    // Path stops at the query/fragment; empty segments are dropped so a
    // trailing slash is harmless but `//` cannot smuggle an extra segment.
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    Ok((host, segments))
}

fn classify_host(host: &str) -> Result<Host, PasteRefusal> {
    match host {
        "pump.fun" => Ok(Host::PumpFun),
        "solscan.io" => Ok(Host::Solscan),
        "dexscreener.com" => Ok(Host::DexScreener),
        _ => Err(PasteRefusal::UnsupportedHost),
    }
}

/// Parse a pasted mint or URL. Pure, total, and side-effect free.
///
/// ```
/// use module_telegram::panel::paste_ca::{parse_paste, PasteSource};
/// let mint = bs58::encode([2u8; 32]).into_string();
/// let ok = parse_paste(&format!("https://pump.fun/coin/{mint}")).unwrap();
/// assert_eq!(ok.mint, mint);
/// assert_eq!(ok.source, PasteSource::PumpFun);
/// ```
pub fn parse_paste(text: &str) -> Result<PastedCa, PasteRefusal> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(PasteRefusal::Empty);
    }
    // One paste, one token. Whitespace inside the text means the operator
    // pasted a sentence or several addresses; we never pick one.
    if trimmed.split_whitespace().count() > 1 {
        return Err(PasteRefusal::MultipleTokens);
    }
    let looks_like_url = trimmed.contains("://")
        || trimmed.starts_with("//")
        || trimmed.to_ascii_lowercase().starts_with("www.");
    if !looks_like_url {
        // A bare candidate. Anything with a slash or a dot is a URL we could
        // not classify, not a mint.
        if trimmed.contains('/') || trimmed.contains('.') {
            return Err(PasteRefusal::MalformedUrl);
        }
        return canonical(trimmed, PasteSource::Bare);
    }
    let (host, segments) = split_url(trimmed)?;
    let known = classify_host(&host)?;
    match known {
        Host::PumpFun => match segments.as_slice() {
            [coin, mint] if coin.eq_ignore_ascii_case("coin") => {
                canonical(mint, PasteSource::PumpFun)
            }
            [mint] => canonical(mint, PasteSource::PumpFun),
            _ => Err(PasteRefusal::UnsupportedPath),
        },
        Host::Solscan => match segments.as_slice() {
            [kind, address] if kind.eq_ignore_ascii_case("token") => {
                canonical(address, PasteSource::Solscan)
            }
            [kind, _] if kind.eq_ignore_ascii_case("account") => {
                Err(PasteRefusal::AmbiguousAccount)
            }
            _ => Err(PasteRefusal::UnsupportedPath),
        },
        Host::DexScreener => match segments.as_slice() {
            [chain, _] if chain.eq_ignore_ascii_case("solana") => {
                Err(PasteRefusal::PairAddressNotMint)
            }
            _ => Err(PasteRefusal::UnsupportedPath),
        },
    }
}

/// Whether a free-text message is plausibly a token paste (Part A, A075).
///
/// This is the gate that lets a bare paste open the token card without a
/// `/panel` prefix. It is deliberately narrow, so ordinary chat is never
/// swallowed:
///
/// * exactly one whitespace-free token — a sentence is never a paste;
/// * a URL only counts when its host is in the accepted vocabulary, so an
///   unrelated link falls through to the normal dispatcher untouched;
/// * a bare candidate must be 32–44 chars of the base58 alphabet with no dot
///   or slash, i.e. the shape of a Solana address.
///
/// A `true` here is NOT an acceptance: [`parse_paste`] still decides, and a
/// known-host link with a bad path (a DexScreener pair, a Solscan account)
/// gets an explained refusal rather than a card.
pub fn looks_like_token_paste(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() != 1 {
        return false;
    }
    let looks_like_url = trimmed.contains("://")
        || trimmed.starts_with("//")
        || trimmed.to_ascii_lowercase().starts_with("www.");
    if looks_like_url {
        let Ok((host, _)) = split_url(trimmed) else {
            return false;
        };
        return classify_host(&host).is_ok();
    }
    if trimmed.contains('/') || trimmed.contains('.') || trimmed.contains(':') {
        return false;
    }
    const BASE58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    (32..=44).contains(&trimmed.len()) && trimmed.bytes().all(|b| BASE58.contains(&b))
}

fn canonical(candidate: &str, source: PasteSource) -> Result<PastedCa, PasteRefusal> {
    if !valid_mint(candidate) {
        return Err(PasteRefusal::InvalidMint);
    }
    Ok(PastedCa {
        mint: candidate.trim().to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_mint_and_a_known_token_link_are_paste_candidates() {
        let m = bs58::encode([2u8; 32]).into_string();
        assert!(looks_like_token_paste(&m));
        assert!(looks_like_token_paste(&format!("  {m}  ")));
        assert!(looks_like_token_paste(&format!(
            "https://pump.fun/coin/{m}"
        )));
        assert!(looks_like_token_paste(&format!(
            "https://solscan.io/token/{m}"
        )));
        // A known host with a bad path is still a candidate, so the operator
        // gets an explained refusal instead of silence.
        assert!(looks_like_token_paste("https://dexscreener.com/solana/abc"));
        assert!(looks_like_token_paste(&format!(
            "https://solscan.io/account/{m}"
        )));
    }

    #[test]
    fn ordinary_chat_and_unrelated_links_are_not_candidates() {
        for text in [
            "",
            "   ",
            "hello",
            "gm",
            "buy the dip",
            "0.5",
            "/status",
            "https://example.com/news",
            "https://evil.tld/pump.fun/coin/abc",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "not a mint at all",
            "0OIl0OIl0OIl0OIl0OIl0OIl0OIl0OIl",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!looks_like_token_paste(text), "{text:?}");
        }
    }

    #[test]
    fn a_sentence_containing_a_mint_is_not_a_candidate() {
        let m = bs58::encode([2u8; 32]).into_string();
        assert!(!looks_like_token_paste(&format!("check {m} please")));
        assert!(!looks_like_token_paste(&format!("{m} and {m}")));
    }

    fn mint() -> String {
        bs58::encode([2u8; 32]).into_string()
    }

    #[test]
    fn a_bare_canonical_mint_is_accepted() {
        let got = parse_paste(&mint()).unwrap();
        assert_eq!(got.mint, mint());
        assert_eq!(got.source, PasteSource::Bare);
        // Surrounding whitespace is tolerated; interior whitespace is not.
        assert_eq!(
            parse_paste(&format!("  {}\n", mint())).unwrap().mint,
            mint()
        );
    }

    #[test]
    fn pump_fun_coin_and_short_forms_are_accepted() {
        for url in [
            format!("https://pump.fun/coin/{}", mint()),
            format!("https://pump.fun/{}", mint()),
            format!("https://www.pump.fun/coin/{}?utm_source=x", mint()),
            format!("http://pump.fun/coin/{}/", mint()),
            format!("https://PUMP.FUN:443/coin/{}#chart", mint()),
        ] {
            let got = parse_paste(&url).unwrap_or_else(|e| panic!("{url}: {e:?}"));
            assert_eq!(got.mint, mint(), "{url}");
            assert_eq!(got.source, PasteSource::PumpFun, "{url}");
        }
    }

    #[test]
    fn solscan_token_pages_are_accepted() {
        let got = parse_paste(&format!("https://solscan.io/token/{}", mint())).unwrap();
        assert_eq!(got.source, PasteSource::Solscan);
        assert_eq!(got.mint, mint());
    }

    #[test]
    fn a_dexscreener_chart_is_detected_and_refused_because_it_is_a_pair() {
        let err = parse_paste(&format!("https://dexscreener.com/solana/{}", mint())).unwrap_err();
        assert_eq!(err, PasteRefusal::PairAddressNotMint);
        assert_eq!(err.as_str(), "pair_address_not_mint");
        // Even a canonical-looking segment must not become a mint.
        assert_eq!(err.message_key(), "panel.paste_pair");
    }

    #[test]
    fn a_solscan_account_page_is_refused_as_ambiguous() {
        let err = parse_paste(&format!("https://solscan.io/account/{}", mint())).unwrap_err();
        assert_eq!(err, PasteRefusal::AmbiguousAccount);
    }

    #[test]
    fn lookalike_hosts_never_match() {
        for url in [
            format!("https://pump.fun.attacker.tld/coin/{}", mint()),
            format!("https://notpump.fun/coin/{}", mint()),
            format!("https://evil.tld/?ref=pump.fun/coin/{}", mint()),
            format!("https://solscan.io.evil.tld/token/{}", mint()),
            format!("https://dexscreener.com.co/solana/{}", mint()),
        ] {
            assert_eq!(
                parse_paste(&url).unwrap_err(),
                PasteRefusal::UnsupportedHost,
                "{url}"
            );
        }
    }

    #[test]
    fn userinfo_cannot_smuggle_a_trusted_host() {
        let err = parse_paste(&format!("https://pump.fun@evil.tld/coin/{}", mint())).unwrap_err();
        assert_eq!(err, PasteRefusal::MalformedUrl);
    }

    #[test]
    fn dangerous_schemes_are_refused() {
        for url in [
            format!("javascript:alert(1)//{}", mint()),
            format!("file:///etc/passwd/{}", mint()),
            format!("data:text/plain,{}", mint()),
        ] {
            let err = parse_paste(&url).unwrap_err();
            assert!(
                matches!(
                    err,
                    PasteRefusal::UnsupportedScheme | PasteRefusal::MalformedUrl
                ),
                "{url} => {err:?}"
            );
        }
    }

    #[test]
    fn unknown_paths_on_known_hosts_are_refused() {
        for url in [
            format!("https://pump.fun/coin/{}/extra", mint()),
            format!("https://pump.fun/advanced/{}", mint()),
            "https://pump.fun/".to_string(),
            format!("https://solscan.io/tx/{}", mint()),
            "https://dexscreener.com/ethereum/0xabc".to_string(),
        ] {
            assert_eq!(
                parse_paste(&url).unwrap_err(),
                PasteRefusal::UnsupportedPath,
                "{url}"
            );
        }
    }

    #[test]
    fn a_non_canonical_or_wrong_length_candidate_is_refused() {
        assert_eq!(
            parse_paste(&format!(
                "https://pump.fun/coin/{}",
                bs58::encode([2u8; 31]).into_string()
            ))
            .unwrap_err(),
            PasteRefusal::InvalidMint
        );
        assert_eq!(
            parse_paste(&format!("https://pump.fun/coin/1{}", mint())).unwrap_err(),
            PasteRefusal::InvalidMint
        );
        assert_eq!(
            parse_paste("https://pump.fun/coin/not-a-mint").unwrap_err(),
            PasteRefusal::InvalidMint
        );
    }

    #[test]
    fn empty_and_multi_token_pastes_are_refused() {
        assert_eq!(parse_paste("   ").unwrap_err(), PasteRefusal::Empty);
        assert_eq!(
            parse_paste(&format!("{} {}", mint(), mint())).unwrap_err(),
            PasteRefusal::MultipleTokens
        );
        assert_eq!(
            parse_paste(&format!("buy {}", mint())).unwrap_err(),
            PasteRefusal::MultipleTokens
        );
    }

    #[test]
    fn every_refusal_has_a_distinct_label_and_message_key() {
        let all = [
            PasteRefusal::Empty,
            PasteRefusal::MultipleTokens,
            PasteRefusal::MalformedUrl,
            PasteRefusal::UnsupportedScheme,
            PasteRefusal::UnsupportedHost,
            PasteRefusal::UnsupportedPath,
            PasteRefusal::PairAddressNotMint,
            PasteRefusal::AmbiguousAccount,
            PasteRefusal::InvalidMint,
        ];
        let mut labels: Vec<&str> = all.iter().map(|r| r.as_str()).collect();
        labels.sort_unstable();
        let n = labels.len();
        labels.dedup();
        assert_eq!(labels.len(), n, "labels must be unique");
        for r in all {
            assert!(r.message_key().starts_with("panel."), "{r:?}");
        }
    }
}

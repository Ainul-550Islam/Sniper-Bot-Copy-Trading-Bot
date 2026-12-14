//! Contract-address extraction from social text — CANDIDATES only.
//!
//! A mint mentioned in a post is a lead, never authority to trade. Every
//! extracted address still passes the full sniper pipeline (gates, risk
//! engine, execution guards) before anything moves; this module's only job is
//! to find well-formed Solana addresses in text and refuse the rest.
//!
//! Rules:
//! * a candidate must parse as a 32-byte base58 public key;
//! * obvious non-mints (the system program, all-zero / all-one keys) are
//!   dropped — they are never token mints;
//! * duplicates collapse to one candidate (first occurrence order kept);
//! * extraction is bounded so a huge post cannot produce unbounded work;
//! * nothing here verifies the account IS a mint — that needs chain state,
//!   which the pipeline's gates already check. Extraction proposes; the
//!   chain disposes.

use solana_sdk::pubkey::Pubkey;
use std::str::FromStr;

/// Most candidates one post may yield. A post mentioning more addresses than
/// this is spam, not a signal.
pub const MAX_CANDIDATES_PER_POST: usize = 8;

/// Longest base58 token examined. A Solana address is 32..=44 base58 chars;
/// anything longer is not one and is skipped without parsing.
const MAX_TOKEN_LEN: usize = 44;
/// Shortest plausible address token (32-byte keys encode to >= 32 chars).
const MIN_TOKEN_LEN: usize = 32;

/// Is this parsed key a plausible token-mint candidate?
///
/// Rejects the system program and the degenerate all-zero / all-ones keys.
/// This is a cheap filter, NOT proof of mint-ness — the pipeline's token-state
/// gates remain the authority. Other uniform-byte keys are left alone: they
/// are unusual but not provably non-mints, and guessing would drop real leads.
pub fn plausible_mint(key: &Pubkey) -> bool {
    if *key == solana_sdk::system_program::id() {
        return false;
    }
    let bytes = key.to_bytes();
    if bytes.iter().all(|b| *b == 0) || bytes.iter().all(|b| *b == 0xFF) {
        return false;
    }
    true
}

/// Extract distinct, plausible mint candidates from free text, in first
/// occurrence order, capped at [`MAX_CANDIDATES_PER_POST`].
pub fn extract_mints(text: &str) -> Vec<Pubkey> {
    let mut out: Vec<Pubkey> = Vec::new();
    for token in text.split(|c: char| !(c.is_ascii_alphanumeric())) {
        if token.len() < MIN_TOKEN_LEN || token.len() > MAX_TOKEN_LEN {
            continue;
        }
        let Ok(key) = Pubkey::from_str(token) else {
            continue;
        };
        if !plausible_mint(&key) || out.contains(&key) {
            continue;
        }
        out.push(key);
        if out.len() >= MAX_CANDIDATES_PER_POST {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u8) -> String {
        Pubkey::new_from_array([n; 32]).to_string()
    }

    #[test]
    fn extracts_addresses_from_prose_and_punctuation() {
        let a = addr(3);
        let b = addr(7);
        let text = format!("aping {a} soon!! CA: {b} 🚀 (dyor)");
        let found = extract_mints(&text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].to_string(), a);
        assert_eq!(found[1].to_string(), b);
    }

    #[test]
    fn duplicates_collapse_and_order_is_first_occurrence() {
        let a = addr(3);
        let text = format!("{a} {a} {} {a}", addr(7));
        let found = extract_mints(&text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].to_string(), a);
    }

    #[test]
    fn invalid_and_degenerate_keys_are_dropped() {
        let sys = solana_sdk::system_program::id().to_string();
        let zeros = Pubkey::new_from_array([0; 32]).to_string();
        let ones = Pubkey::new_from_array([0xFF; 32]).to_string();
        let text = format!("{sys} {zeros} {ones} notbase58!!0OIl {} ", addr(5));
        let found = extract_mints(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].to_string(), addr(5));
    }

    #[test]
    fn short_and_long_tokens_are_never_parsed() {
        let text = format!("{} {} {}", "a".repeat(31), "b".repeat(45), addr(9));
        let found = extract_mints(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].to_string(), addr(9));
    }

    #[test]
    fn the_candidate_cap_is_explicit() {
        let mut text = String::new();
        for i in 0..(MAX_CANDIDATES_PER_POST + 4) {
            text.push_str(&addr(i as u8 + 2));
            text.push(' ');
        }
        let found = extract_mints(&text);
        assert_eq!(found.len(), MAX_CANDIDATES_PER_POST);
    }

    #[test]
    fn empty_and_addressless_text_yield_nothing() {
        assert!(extract_mints("").is_empty());
        assert!(extract_mints("gm ser, no ca here").is_empty());
    }

    #[test]
    fn plausible_mint_rejects_system_and_uniform_keys() {
        assert!(!plausible_mint(&solana_sdk::system_program::id()));
        assert!(!plausible_mint(&Pubkey::new_from_array([0; 32])));
        assert!(!plausible_mint(&Pubkey::new_from_array([255; 32])));
        assert!(plausible_mint(&Pubkey::new_from_array([42; 32])));
    }
}

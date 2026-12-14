//! Signed UX callback payloads (Part A batch 7) — menus, settings and panel
//! navigation buttons.
//!
//! Trade confirmations already have their own signed protocol
//! (`crate::callbacks`, prefixes `sc`/`sx`). This is the SEPARATE `ux`
//! namespace for non-money navigation. It adds two things the trade protocol
//! does not need: a TIME-TO-LIVE (a stale menu button must not act forever)
//! and a per-user rate limit (a tap storm must not hammer the settings store).
//!
//! ```text
//! ux:v1:<code>:<issued_unix_secs>:<sig>
//! sig = hex(HMAC-SHA256(secret, "ux:v1:<code>:<issued>"))[..16 bytes]
//! ```
//!
//! * the secret is the SAME env secret as the trade protocol
//!   (`TELEGRAM_TRADE_SECRET`), so a multi-replica deployment shares one
//!   secret; the distinct `ux` prefix means a trade payload can never verify
//!   as a UX payload or vice versa;
//! * total length is 52 chars — under Telegram's 64-byte `callback_data` cap;
//! * verification is fail-closed and ordered: shape → version → signature →
//!   freshness. A forged payload never reaches the TTL check;
//! * `callback_rate_limit_per_min = 0` refuses ALL taps (fail-closed).

use std::collections::HashMap;
use std::sync::Mutex;

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::callbacks::TRADE_SECRET_ENV;

type HmacSha256 = Hmac<Sha256>;

/// Callback protocol version.
const VERSION: &str = "v1";
/// UX namespace prefix.
const PREFIX: &str = "ux";
/// Allowed clock skew (seconds) for a payload issued "in the future".
const FUTURE_SKEW_SECS: i64 = 60;

/// A navigation action a UX button can request. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UxAction {
    /// Open the main menu.
    MainMenu,
    /// Open the settings menu.
    SettingsMenu,
    /// Switch language to English.
    LangEn,
    /// Switch language to Bengali.
    LangBn,
    /// Toggle alerts.
    ToggleAlerts,
    /// Toggle the compact panel.
    ToggleCompact,
    /// Show help.
    Help,
    /// Panel preset: buy 0.1 SOL (resolves to console command text).
    BuyTenth,
    /// Panel preset: buy 0.5 SOL.
    BuyHalf,
    /// Panel preset: buy 1 SOL.
    BuyOne,
    /// Panel: custom buy amount (shows the console usage).
    BuyCustom,
    /// Panel preset: sell 25% of the position.
    SellQuarter,
    /// Panel preset: sell 50% of the position.
    SellHalf,
    /// Panel preset: sell 100% of the position.
    SellAll,
    /// Panel: custom sell fraction (shows the console usage).
    SellCustom,
    /// Open the wallets menu.
    WalletsMenu,
    /// Open the positions menu.
    PositionsMenu,
    /// Open the limit/DCA orders menu.
    OrdersMenu,
    /// Open the copy-trading menu.
    CopyMenu,
    /// Open the auto-snipe menu.
    SnipeMenu,
    /// Open the referral menu.
    ReferralMenu,
    /// Select wallet row 0 from the remembered list.
    Wallet0,
    /// Select wallet row 1 from the remembered list.
    Wallet1,
    /// Select wallet row 2 from the remembered list.
    Wallet2,
    /// Select wallet row 3 from the remembered list.
    Wallet3,
    /// Select wallet row 4 from the remembered list.
    Wallet4,
    /// Select wallet row 5 from the remembered list.
    Wallet5,
    /// Select wallet row 6 from the remembered list.
    Wallet6,
    /// Select wallet row 7 from the remembered list.
    Wallet7,
    /// Select wallet row 8 from the remembered list.
    Wallet8,
    /// Select wallet row 9 from the remembered list.
    Wallet9,
    /// Ask custody to create a wallet.
    WalletCreate,
    /// Show the next positions page.
    PositionsNext,
    /// Show the previous positions page.
    PositionsPrev,
    /// Open position row 0 from the remembered page.
    Position0,
    /// Open position row 1 from the remembered page.
    Position1,
    /// Open position row 2 from the remembered page.
    Position2,
    /// Open position row 3 from the remembered page.
    Position3,
    /// Open position row 4 from the remembered page.
    Position4,
    /// Open position row 5 from the remembered page.
    Position5,
    /// Open position row 6 from the remembered page.
    Position6,
    /// Open position row 7 from the remembered page.
    Position7,
    /// Open position row 8 from the remembered page.
    Position8,
    /// Open position row 9 from the remembered page.
    Position9,
    /// Show every resting order.
    OrdersAll,
    /// Show only limit orders.
    OrdersLimit,
    /// Show only DCA schedules.
    OrdersDca,
    /// Open order row 0 from the remembered list.
    Order0,
    /// Open order row 1 from the remembered list.
    Order1,
    /// Open order row 2 from the remembered list.
    Order2,
    /// Open order row 3 from the remembered list.
    Order3,
    /// Open order row 4 from the remembered list.
    Order4,
    /// Open order row 5 from the remembered list.
    Order5,
    /// Open order row 6 from the remembered list.
    Order6,
    /// Open order row 7 from the remembered list.
    Order7,
    /// Open order row 8 from the remembered list.
    Order8,
    /// Open order row 9 from the remembered list.
    Order9,
    /// Ask to cancel the selected order (asks for confirmation).
    OrderCancelAsk,
    /// Pause copy mirroring (asks for confirmation).
    CopyPause,
    /// Resume copy mirroring (asks for confirmation).
    CopyResume,
    /// Open followed-leader row 0 from the remembered list.
    CopyLeader0,
    /// Open followed-leader row 1 from the remembered list.
    CopyLeader1,
    /// Open followed-leader row 2 from the remembered list.
    CopyLeader2,
    /// Open followed-leader row 3 from the remembered list.
    CopyLeader3,
    /// Open followed-leader row 4 from the remembered list.
    CopyLeader4,
    /// Open followed-leader row 5 from the remembered list.
    CopyLeader5,
    /// Open followed-leader row 6 from the remembered list.
    CopyLeader6,
    /// Open followed-leader row 7 from the remembered list.
    CopyLeader7,
    /// Open followed-leader row 8 from the remembered list.
    CopyLeader8,
    /// Open followed-leader row 9 from the remembered list.
    CopyLeader9,
    /// Ask to stop following the selected leader (asks for confirmation).
    CopyUnfollowAsk,
    /// Mirror the selected leader at 10% sizing (asks for confirmation).
    CopySize10,
    /// Mirror the selected leader at 25% sizing (asks for confirmation).
    CopySize25,
    /// Mirror the selected leader at 50% sizing (asks for confirmation).
    CopySize50,
    /// Mirror the selected leader at 100% sizing (asks for confirmation).
    CopySize100,
    /// Turn auto-sniping on (asks for confirmation).
    SnipeEnable,
    /// Turn auto-sniping off (asks for confirmation).
    SnipeDisable,
    /// Toggle filter row 0 from the remembered list (asks for confirmation).
    SnipeFilter0,
    /// Toggle filter row 1 from the remembered list (asks for confirmation).
    SnipeFilter1,
    /// Toggle filter row 2 from the remembered list (asks for confirmation).
    SnipeFilter2,
    /// Toggle filter row 3 from the remembered list (asks for confirmation).
    SnipeFilter3,
    /// Toggle filter row 4 from the remembered list (asks for confirmation).
    SnipeFilter4,
    /// Toggle filter row 5 from the remembered list (asks for confirmation).
    SnipeFilter5,
    /// Toggle filter row 6 from the remembered list (asks for confirmation).
    SnipeFilter6,
    /// Toggle filter row 7 from the remembered list (asks for confirmation).
    SnipeFilter7,
    /// Toggle filter row 8 from the remembered list (asks for confirmation).
    SnipeFilter8,
    /// Toggle filter row 9 from the remembered list (asks for confirmation).
    SnipeFilter9,
    /// Re-read the referral summary.
    ReferralRefresh,
    /// Confirm the pending menu change.
    MenuConfirm,
    /// Discard the pending menu change.
    MenuAbort,
}

impl UxAction {
    /// Two-character wire code.
    pub fn code(&self) -> &'static str {
        match self {
            UxAction::MainMenu => "mm",
            UxAction::SettingsMenu => "sm",
            UxAction::LangEn => "le",
            UxAction::LangBn => "lb",
            UxAction::ToggleAlerts => "ta",
            UxAction::ToggleCompact => "tc",
            UxAction::Help => "hp",
            UxAction::BuyTenth => "b1",
            UxAction::BuyHalf => "b5",
            UxAction::BuyOne => "b0",
            UxAction::BuyCustom => "bz",
            UxAction::SellQuarter => "s2",
            UxAction::SellHalf => "s5",
            UxAction::SellAll => "sf",
            UxAction::SellCustom => "sz",
            UxAction::WalletsMenu => "wm",
            UxAction::PositionsMenu => "pm",
            UxAction::OrdersMenu => "om",
            UxAction::CopyMenu => "cm",
            UxAction::SnipeMenu => "nm",
            UxAction::ReferralMenu => "rm",
            UxAction::Wallet0 => "w0",
            UxAction::Wallet1 => "w1",
            UxAction::Wallet2 => "w2",
            UxAction::Wallet3 => "w3",
            UxAction::Wallet4 => "w4",
            UxAction::Wallet5 => "w5",
            UxAction::Wallet6 => "w6",
            UxAction::Wallet7 => "w7",
            UxAction::Wallet8 => "w8",
            UxAction::Wallet9 => "w9",
            UxAction::WalletCreate => "wc",
            UxAction::PositionsNext => "pn",
            UxAction::PositionsPrev => "pp",
            UxAction::Position0 => "q0",
            UxAction::Position1 => "q1",
            UxAction::Position2 => "q2",
            UxAction::Position3 => "q3",
            UxAction::Position4 => "q4",
            UxAction::Position5 => "q5",
            UxAction::Position6 => "q6",
            UxAction::Position7 => "q7",
            UxAction::Position8 => "q8",
            UxAction::Position9 => "q9",
            UxAction::OrdersAll => "oa",
            UxAction::OrdersLimit => "ol",
            UxAction::OrdersDca => "od",
            UxAction::Order0 => "o0",
            UxAction::Order1 => "o1",
            UxAction::Order2 => "o2",
            UxAction::Order3 => "o3",
            UxAction::Order4 => "o4",
            UxAction::Order5 => "o5",
            UxAction::Order6 => "o6",
            UxAction::Order7 => "o7",
            UxAction::Order8 => "o8",
            UxAction::Order9 => "o9",
            UxAction::OrderCancelAsk => "ox",
            UxAction::CopyPause => "cp",
            UxAction::CopyResume => "cr",
            UxAction::CopyLeader0 => "l0",
            UxAction::CopyLeader1 => "l1",
            UxAction::CopyLeader2 => "l2",
            UxAction::CopyLeader3 => "l3",
            UxAction::CopyLeader4 => "l4",
            UxAction::CopyLeader5 => "l5",
            UxAction::CopyLeader6 => "l6",
            UxAction::CopyLeader7 => "l7",
            UxAction::CopyLeader8 => "l8",
            UxAction::CopyLeader9 => "l9",
            UxAction::CopyUnfollowAsk => "cu",
            UxAction::CopySize10 => "z1",
            UxAction::CopySize25 => "z2",
            UxAction::CopySize50 => "z5",
            UxAction::CopySize100 => "za",
            UxAction::SnipeEnable => "ne",
            UxAction::SnipeDisable => "nd",
            UxAction::SnipeFilter0 => "f0",
            UxAction::SnipeFilter1 => "f1",
            UxAction::SnipeFilter2 => "f2",
            UxAction::SnipeFilter3 => "f3",
            UxAction::SnipeFilter4 => "f4",
            UxAction::SnipeFilter5 => "f5",
            UxAction::SnipeFilter6 => "f6",
            UxAction::SnipeFilter7 => "f7",
            UxAction::SnipeFilter8 => "f8",
            UxAction::SnipeFilter9 => "f9",
            UxAction::ReferralRefresh => "rr",
            UxAction::MenuConfirm => "ay",
            UxAction::MenuAbort => "an",
        }
    }

    /// Parse a wire code. Unknown codes are `None`.
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "mm" => Some(UxAction::MainMenu),
            "sm" => Some(UxAction::SettingsMenu),
            "le" => Some(UxAction::LangEn),
            "lb" => Some(UxAction::LangBn),
            "ta" => Some(UxAction::ToggleAlerts),
            "tc" => Some(UxAction::ToggleCompact),
            "hp" => Some(UxAction::Help),
            "b1" => Some(UxAction::BuyTenth),
            "b5" => Some(UxAction::BuyHalf),
            "b0" => Some(UxAction::BuyOne),
            "bz" => Some(UxAction::BuyCustom),
            "s2" => Some(UxAction::SellQuarter),
            "s5" => Some(UxAction::SellHalf),
            "sf" => Some(UxAction::SellAll),
            "sz" => Some(UxAction::SellCustom),
            "wm" => Some(UxAction::WalletsMenu),
            "pm" => Some(UxAction::PositionsMenu),
            "om" => Some(UxAction::OrdersMenu),
            "cm" => Some(UxAction::CopyMenu),
            "nm" => Some(UxAction::SnipeMenu),
            "rm" => Some(UxAction::ReferralMenu),
            "w0" => Some(UxAction::Wallet0),
            "w1" => Some(UxAction::Wallet1),
            "w2" => Some(UxAction::Wallet2),
            "w3" => Some(UxAction::Wallet3),
            "w4" => Some(UxAction::Wallet4),
            "w5" => Some(UxAction::Wallet5),
            "w6" => Some(UxAction::Wallet6),
            "w7" => Some(UxAction::Wallet7),
            "w8" => Some(UxAction::Wallet8),
            "w9" => Some(UxAction::Wallet9),
            "wc" => Some(UxAction::WalletCreate),
            "pn" => Some(UxAction::PositionsNext),
            "pp" => Some(UxAction::PositionsPrev),
            "q0" => Some(UxAction::Position0),
            "q1" => Some(UxAction::Position1),
            "q2" => Some(UxAction::Position2),
            "q3" => Some(UxAction::Position3),
            "q4" => Some(UxAction::Position4),
            "q5" => Some(UxAction::Position5),
            "q6" => Some(UxAction::Position6),
            "q7" => Some(UxAction::Position7),
            "q8" => Some(UxAction::Position8),
            "q9" => Some(UxAction::Position9),
            "oa" => Some(UxAction::OrdersAll),
            "ol" => Some(UxAction::OrdersLimit),
            "od" => Some(UxAction::OrdersDca),
            "o0" => Some(UxAction::Order0),
            "o1" => Some(UxAction::Order1),
            "o2" => Some(UxAction::Order2),
            "o3" => Some(UxAction::Order3),
            "o4" => Some(UxAction::Order4),
            "o5" => Some(UxAction::Order5),
            "o6" => Some(UxAction::Order6),
            "o7" => Some(UxAction::Order7),
            "o8" => Some(UxAction::Order8),
            "o9" => Some(UxAction::Order9),
            "ox" => Some(UxAction::OrderCancelAsk),
            "cp" => Some(UxAction::CopyPause),
            "cr" => Some(UxAction::CopyResume),
            "l0" => Some(UxAction::CopyLeader0),
            "l1" => Some(UxAction::CopyLeader1),
            "l2" => Some(UxAction::CopyLeader2),
            "l3" => Some(UxAction::CopyLeader3),
            "l4" => Some(UxAction::CopyLeader4),
            "l5" => Some(UxAction::CopyLeader5),
            "l6" => Some(UxAction::CopyLeader6),
            "l7" => Some(UxAction::CopyLeader7),
            "l8" => Some(UxAction::CopyLeader8),
            "l9" => Some(UxAction::CopyLeader9),
            "cu" => Some(UxAction::CopyUnfollowAsk),
            "z1" => Some(UxAction::CopySize10),
            "z2" => Some(UxAction::CopySize25),
            "z5" => Some(UxAction::CopySize50),
            "za" => Some(UxAction::CopySize100),
            "ne" => Some(UxAction::SnipeEnable),
            "nd" => Some(UxAction::SnipeDisable),
            "f0" => Some(UxAction::SnipeFilter0),
            "f1" => Some(UxAction::SnipeFilter1),
            "f2" => Some(UxAction::SnipeFilter2),
            "f3" => Some(UxAction::SnipeFilter3),
            "f4" => Some(UxAction::SnipeFilter4),
            "f5" => Some(UxAction::SnipeFilter5),
            "f6" => Some(UxAction::SnipeFilter6),
            "f7" => Some(UxAction::SnipeFilter7),
            "f8" => Some(UxAction::SnipeFilter8),
            "f9" => Some(UxAction::SnipeFilter9),
            "rr" => Some(UxAction::ReferralRefresh),
            "ay" => Some(UxAction::MenuConfirm),
            "an" => Some(UxAction::MenuAbort),
            _ => None,
        }
    }
}

/// Why a UX callback was rejected. Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UxDeny {
    /// Not a UX payload (another bot's keyboard, or a trade confirmation).
    NotOurs,
    /// Unknown protocol version.
    BadVersion,
    /// Structurally malformed.
    Malformed,
    /// Signature mismatch — forged or corrupted.
    BadSignature,
    /// The payload's TTL elapsed.
    Expired,
    /// The payload claims a future issue time beyond the allowed skew.
    Future,
}

impl UxDeny {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            UxDeny::NotOurs => "not_ours",
            UxDeny::BadVersion => "bad_version",
            UxDeny::Malformed => "malformed",
            UxDeny::BadSignature => "bad_signature",
            UxDeny::Expired => "expired",
            UxDeny::Future => "future",
        }
    }
}

/// A verified UX tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UxTap {
    /// The action requested.
    pub action: UxAction,
    /// When the button was issued (unix seconds).
    pub issued: i64,
}

/// The UX callback signer/verifier.
#[derive(Clone)]
pub struct UxSigner {
    secret: [u8; 32],
}

impl UxSigner {
    /// Load the shared secret from `TELEGRAM_TRADE_SECRET` (hex, 32 bytes).
    /// Unset/blank → a random per-process secret. Invalid hex fails closed
    /// (same discipline as the trade protocol).
    pub fn from_env_or_random() -> Result<Self, String> {
        match std::env::var(TRADE_SECRET_ENV) {
            Ok(raw) if !raw.trim().is_empty() => {
                let bytes = hex::decode(raw.trim())
                    .map_err(|e| format!("telegram trade secret is not hex: {e}"))?;
                if bytes.len() != 32 {
                    return Err(format!(
                        "telegram trade secret must be 32 bytes (64 hex chars), got {}",
                        bytes.len()
                    ));
                }
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&bytes);
                Ok(UxSigner { secret: arr })
            }
            _ => Ok(UxSigner::random()),
        }
    }

    /// A random per-process secret.
    pub fn random() -> Self {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        UxSigner { secret: rng.gen() }
    }

    /// Build from raw bytes (server wiring shares one secret across replicas).
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        UxSigner { secret: bytes }
    }

    fn sign(&self, body: &str) -> String {
        let mut mac =
            HmacSha256::new_from_slice(&self.secret).expect("hmac accepts any key length");
        mac.update(body.as_bytes());
        let full = mac.finalize().into_bytes();
        hex::encode(&full[..16])
    }

    /// Encode the `callback_data` for one button issued at `issued` (unix secs).
    pub fn encode(&self, action: UxAction, issued: i64) -> String {
        let body = format!("{PREFIX}:{VERSION}:{}:{issued}", action.code());
        let sig = self.sign(&body);
        format!("{body}:{sig}")
    }

    /// Verify and decode a UX payload at `now` (unix secs) with `ttl_secs`.
    /// Order: shape → version → signature → freshness. Anything not signed by
    /// this secret fails with a typed deny.
    pub fn verify(&self, data: &str, now: i64, ttl_secs: u64) -> Result<UxTap, UxDeny> {
        let parts: Vec<&str> = data.split(':').collect();
        if parts.len() != 5 {
            return Err(if !parts.is_empty() && parts[0] == PREFIX {
                UxDeny::Malformed
            } else {
                UxDeny::NotOurs
            });
        }
        let (prefix, version, code, issued, sig) =
            (parts[0], parts[1], parts[2], parts[3], parts[4]);
        if prefix != PREFIX {
            return Err(UxDeny::NotOurs);
        }
        if version != VERSION {
            return Err(UxDeny::BadVersion);
        }
        let action = UxAction::from_code(code).ok_or(UxDeny::Malformed)?;
        let issued: i64 = issued.parse().map_err(|_| UxDeny::Malformed)?;
        if sig.len() != 32 || !sig.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(UxDeny::Malformed);
        }
        let body = format!("{prefix}:{version}:{code}:{issued}");
        let expected = self.sign(&body);
        let ok = expected
            .bytes()
            .zip(sig.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
        if !ok {
            return Err(UxDeny::BadSignature);
        }
        // Freshness only after the signature is proven.
        if issued > now + FUTURE_SKEW_SECS {
            return Err(UxDeny::Future);
        }
        if now.saturating_sub(issued) > ttl_secs as i64 {
            return Err(UxDeny::Expired);
        }
        Ok(UxTap { action, issued })
    }
}

/// Per-user fixed-window rate limiter (taps per minute).
///
/// `per_min = 0` refuses every tap (fail-closed). The window is the unix
/// minute; a new minute resets the counter. Memory is bounded by the number
/// of distinct users who tap.
pub struct CallbackRateLimiter {
    per_min: u32,
    windows: Mutex<HashMap<i64, (i64, u32)>>,
}

impl CallbackRateLimiter {
    /// Build with a per-minute cap (`0` = refuse all).
    pub fn new(per_min: u32) -> Self {
        CallbackRateLimiter {
            per_min,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// May this user tap now? Records the tap when allowed.
    pub fn allow(&self, user_id: i64, now_unix: i64) -> bool {
        if self.per_min == 0 {
            return false;
        }
        let minute = now_unix.div_euclid(60);
        let mut windows = self.windows.lock().expect("rate limiter mutex");
        let entry = windows.entry(user_id).or_insert((minute, 0));
        if entry.0 != minute {
            *entry = (minute, 0);
        }
        if entry.1 >= self.per_min {
            return false;
        }
        entry.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> UxSigner {
        UxSigner::from_bytes([7u8; 32])
    }

    #[test]
    fn payload_round_trips_and_fits_the_cap() {
        let s = signer();
        let data = s.encode(UxAction::SettingsMenu, 1_700_000_000);
        assert!(data.len() <= 64, "callback_data cap: {}", data.len());
        assert_eq!(data.len(), 52);
        let tap = s.verify(&data, 1_700_000_010, 300).unwrap();
        assert_eq!(tap.action, UxAction::SettingsMenu);
        assert_eq!(tap.issued, 1_700_000_000);
    }

    #[test]
    fn every_action_round_trips() {
        let s = signer();
        for action in [
            UxAction::MainMenu,
            UxAction::SettingsMenu,
            UxAction::LangEn,
            UxAction::LangBn,
            UxAction::ToggleAlerts,
            UxAction::ToggleCompact,
            UxAction::Help,
            UxAction::BuyTenth,
            UxAction::BuyHalf,
            UxAction::BuyOne,
            UxAction::BuyCustom,
            UxAction::SellQuarter,
            UxAction::SellHalf,
            UxAction::SellAll,
            UxAction::SellCustom,
            UxAction::WalletsMenu,
            UxAction::PositionsMenu,
            UxAction::OrdersMenu,
            UxAction::CopyMenu,
            UxAction::SnipeMenu,
            UxAction::ReferralMenu,
            UxAction::Wallet0,
            UxAction::Wallet1,
            UxAction::Wallet2,
            UxAction::Wallet3,
            UxAction::Wallet4,
            UxAction::Wallet5,
            UxAction::Wallet6,
            UxAction::Wallet7,
            UxAction::Wallet8,
            UxAction::Wallet9,
            UxAction::WalletCreate,
            UxAction::PositionsNext,
            UxAction::PositionsPrev,
            UxAction::Position0,
            UxAction::Position1,
            UxAction::Position2,
            UxAction::Position3,
            UxAction::Position4,
            UxAction::Position5,
            UxAction::Position6,
            UxAction::Position7,
            UxAction::Position8,
            UxAction::Position9,
            UxAction::OrdersAll,
            UxAction::OrdersLimit,
            UxAction::OrdersDca,
            UxAction::Order0,
            UxAction::Order1,
            UxAction::Order2,
            UxAction::Order3,
            UxAction::Order4,
            UxAction::Order5,
            UxAction::Order6,
            UxAction::Order7,
            UxAction::Order8,
            UxAction::Order9,
            UxAction::OrderCancelAsk,
            UxAction::CopyPause,
            UxAction::CopyResume,
            UxAction::CopyLeader0,
            UxAction::CopyLeader1,
            UxAction::CopyLeader2,
            UxAction::CopyLeader3,
            UxAction::CopyLeader4,
            UxAction::CopyLeader5,
            UxAction::CopyLeader6,
            UxAction::CopyLeader7,
            UxAction::CopyLeader8,
            UxAction::CopyLeader9,
            UxAction::CopyUnfollowAsk,
            UxAction::CopySize10,
            UxAction::CopySize25,
            UxAction::CopySize50,
            UxAction::CopySize100,
            UxAction::SnipeEnable,
            UxAction::SnipeDisable,
            UxAction::SnipeFilter0,
            UxAction::SnipeFilter1,
            UxAction::SnipeFilter2,
            UxAction::SnipeFilter3,
            UxAction::SnipeFilter4,
            UxAction::SnipeFilter5,
            UxAction::SnipeFilter6,
            UxAction::SnipeFilter7,
            UxAction::SnipeFilter8,
            UxAction::SnipeFilter9,
            UxAction::ReferralRefresh,
            UxAction::MenuConfirm,
            UxAction::MenuAbort,
        ] {
            let data = s.encode(action, 1_700_000_000);
            assert_eq!(s.verify(&data, 1_700_000_000, 300).unwrap().action, action);
            assert_eq!(UxAction::from_code(action.code()), Some(action));
        }
        assert_eq!(UxAction::from_code("zz"), None);
    }

    #[test]
    fn expired_and_future_payloads_are_refused() {
        let s = signer();
        let data = s.encode(UxAction::MainMenu, 1_700_000_000);
        // Within TTL.
        assert!(s.verify(&data, 1_700_000_299, 300).is_ok());
        // Past TTL.
        assert_eq!(
            s.verify(&data, 1_700_000_301, 300).unwrap_err(),
            UxDeny::Expired
        );
        // Far future issue time.
        let future = s.encode(UxAction::MainMenu, 1_700_000_000);
        assert_eq!(
            s.verify(&future, 1_699_999_000, 300).unwrap_err(),
            UxDeny::Future
        );
        // Small skew is tolerated.
        assert!(s.verify(&data, 1_699_999_950, 300).is_ok());
    }

    #[test]
    fn tampered_and_foreign_payloads_fail_closed() {
        let s = signer();
        let data = s.encode(UxAction::LangBn, 1_700_000_000);
        // Flip the action code (still valid shape) → signature mismatch.
        let forged = data.replacen(":lb:", ":le:", 1);
        assert_eq!(
            s.verify(&forged, 1_700_000_000, 300).unwrap_err(),
            UxDeny::BadSignature
        );
        // A trade confirmation is not a UX payload.
        assert_eq!(
            s.verify(
                "sc:v1:0123456789abcdef:00000000000000000000000000000000",
                1_700_000_000,
                300
            )
            .unwrap_err(),
            UxDeny::NotOurs
        );
        assert_eq!(
            s.verify("menu:open:42", 1_700_000_000, 300).unwrap_err(),
            UxDeny::NotOurs
        );
        // Right prefix, wrong shape.
        assert_eq!(
            s.verify("ux:only:two", 1_700_000_000, 300).unwrap_err(),
            UxDeny::Malformed
        );
        // Wrong version.
        assert_eq!(
            s.verify(
                "ux:v9:mm:1700000000:00000000000000000000000000000000",
                1_700_000_000,
                300
            )
            .unwrap_err(),
            UxDeny::BadVersion
        );
        // Unknown code.
        assert_eq!(
            s.verify(
                "ux:v1:zz:1700000000:00000000000000000000000000000000",
                1_700_000_000,
                300
            )
            .unwrap_err(),
            UxDeny::Malformed
        );
    }

    #[test]
    fn a_different_secret_never_verifies() {
        let a = signer();
        let b = UxSigner::from_bytes([9u8; 32]);
        let data = a.encode(UxAction::Help, 1_700_000_000);
        assert_eq!(
            b.verify(&data, 1_700_000_000, 300).unwrap_err(),
            UxDeny::BadSignature
        );
    }

    #[test]
    fn rate_limiter_caps_per_minute_and_resets() {
        let limiter = CallbackRateLimiter::new(2);
        assert!(limiter.allow(1, 1_700_000_000));
        assert!(limiter.allow(1, 1_700_000_010));
        assert!(!limiter.allow(1, 1_700_000_020)); // third tap in the minute
                                                   // A different user has their own budget.
        assert!(limiter.allow(2, 1_700_000_020));
        // Next minute resets.
        assert!(limiter.allow(1, 1_700_000_060));
    }

    #[test]
    fn zero_rate_limit_refuses_every_tap() {
        let limiter = CallbackRateLimiter::new(0);
        assert!(!limiter.allow(1, 1_700_000_000));
        assert!(!limiter.allow(1, 1_700_000_001));
    }
}

//! Crypto (on-chain) SaaS settlement domain (Part A batch 9).
//!
//! This is a SEPARATE domain from the fiat [`super::provider::PaymentGateway`]:
//! on-chain settlement is "watch for a transfer carrying a unique reference,
//! credit only at the required confirmation depth", not a card checkout. It
//! shares the `crypto` provider label (migration 0086 widened the DB CHECK)
//! but keeps its own state machine, adapter trait and registry.
//!
//! Honesty rules (mirroring migration 0086):
//! * amounts are INTEGER raw base units; the fiat→asset quote uses a FROZEN
//!   `rate_micros` with recorded provenance, never a live re-price;
//! * `detected` is NOT `confirmed`: credit requires `confirmations >=
//!   required`, an exact `amount_received_raw == amount_raw`, and a chain
//!   `tx_signature`;
//! * an underpayment is never credited; an overpayment is flagged for manual
//!   review (refund the excess), never auto-credited;
//! * an expired invoice is terminal — a late payment is not auto-credited;
//! * only `solana` has a verified adapter; an unverified chain/asset/config is
//!   refused, never guessed.
//!
//! Live chain polling is owner-only and NOT wired here: observations arrive
//! through an authenticated intake and are applied by the pure state machine
//! below. Nothing in this module fabricates a chain read.

use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::config::CryptoBillingConfig;

/// Settlement chains with a verified adapter. Closed vocabulary (0086 CHECK).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CryptoChain {
    /// Solana — the only verified adapter.
    Solana,
}

impl CryptoChain {
    /// Stable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            CryptoChain::Solana => "solana",
        }
    }

    /// Parse a chain code; anything else is `None` (refused, never guessed).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "solana" => Some(CryptoChain::Solana),
            _ => None,
        }
    }
}

/// Settlement assets (0086 CHECK). Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoAsset {
    /// Native SOL.
    Sol,
    /// USDC SPL token.
    Usdc,
}

impl CryptoAsset {
    /// Stable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            CryptoAsset::Sol => "SOL",
            CryptoAsset::Usdc => "USDC",
        }
    }

    /// Parse an asset code; anything else is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "SOL" => Some(CryptoAsset::Sol),
            "USDC" => Some(CryptoAsset::Usdc),
            _ => None,
        }
    }
}

/// Invoice settlement status (0086 CHECK). Closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoInvoiceStatus {
    /// Created, no payment observed yet.
    AwaitingPayment,
    /// A matching payment was seen but is below the confirmation depth.
    Detected,
    /// Credited: exact amount, required depth, named chain transaction.
    Confirmed,
    /// Received less than invoiced — never auto-credited.
    Underpaid,
    /// Received more than invoiced — manual review (refund the excess).
    Overpaid,
    /// Lifetime elapsed before confirmation — terminal.
    Expired,
    /// Canceled by an operator — terminal.
    Canceled,
}

impl CryptoInvoiceStatus {
    /// Stable code (matches the 0086 CHECK).
    pub fn as_str(&self) -> &'static str {
        match self {
            CryptoInvoiceStatus::AwaitingPayment => "awaiting_payment",
            CryptoInvoiceStatus::Detected => "detected",
            CryptoInvoiceStatus::Confirmed => "confirmed",
            CryptoInvoiceStatus::Underpaid => "underpaid",
            CryptoInvoiceStatus::Overpaid => "overpaid",
            CryptoInvoiceStatus::Expired => "expired",
            CryptoInvoiceStatus::Canceled => "canceled",
        }
    }

    /// Parse a status code; anything else is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "awaiting_payment" => Some(CryptoInvoiceStatus::AwaitingPayment),
            "detected" => Some(CryptoInvoiceStatus::Detected),
            "confirmed" => Some(CryptoInvoiceStatus::Confirmed),
            "underpaid" => Some(CryptoInvoiceStatus::Underpaid),
            "overpaid" => Some(CryptoInvoiceStatus::Overpaid),
            "expired" => Some(CryptoInvoiceStatus::Expired),
            "canceled" => Some(CryptoInvoiceStatus::Canceled),
            _ => None,
        }
    }

    /// Terminal states accept no further observation.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            CryptoInvoiceStatus::Confirmed
                | CryptoInvoiceStatus::Expired
                | CryptoInvoiceStatus::Canceled
        )
    }
}

/// Why a crypto settlement operation was refused. Closed vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// The quote rate is zero/absent — an unpriced invoice cannot settle.
    InvalidRate,
    /// Decimals outside 0..=18.
    InvalidDecimals,
    /// The computed raw amount overflows u64.
    Overflow,
    /// The computed raw amount is zero (0086 requires amount_raw > 0).
    ZeroAmount,
    /// The observation is malformed (e.g. empty transaction signature).
    InvalidObservation,
    /// The invoice is already in a terminal state.
    AlreadySettled,
    /// The adapter config is unverified/incomplete — refused, never guessed.
    UnverifiedAdapter(String),
    /// Crypto settlement is not enabled/configured.
    NotConfigured,
}

impl CryptoError {
    /// Stable machine-readable label.
    pub fn as_str(&self) -> &'static str {
        match self {
            CryptoError::InvalidRate => "invalid_rate",
            CryptoError::InvalidDecimals => "invalid_decimals",
            CryptoError::Overflow => "overflow",
            CryptoError::ZeroAmount => "zero_amount",
            CryptoError::InvalidObservation => "invalid_observation",
            CryptoError::AlreadySettled => "already_settled",
            CryptoError::UnverifiedAdapter(_) => "unverified_adapter",
            CryptoError::NotConfigured => "not_configured",
        }
    }
}

/// Scale of `rate_micros`: fiat cents per WHOLE asset, ×1_000_000.
///
/// Example: 1 USDC = 100 cents ⇒ `rate_micros = 100_000_000`; 1 SOL = 15000
/// cents ($150) ⇒ `rate_micros = 15_000_000_000`. The convention is fixed here
/// and the `rate_source` records where the frozen quote came from.
pub const RATE_MICROS_SCALE: u128 = 1_000_000;

/// Convert a fiat amount (cents) to asset raw base units at a frozen rate.
///
/// `amount_raw = ceil(amount_cents × RATE_MICROS_SCALE × 10^decimals /
/// rate_micros)`. Rounded UP to the next base unit so rounding never
/// under-charges the platform. Refuses a zero rate, bad decimals, overflow,
/// or a zero result.
pub fn quote_amount_raw(
    amount_cents: u64,
    rate_micros: u64,
    decimals: u8,
) -> Result<u64, CryptoError> {
    if rate_micros == 0 {
        return Err(CryptoError::InvalidRate);
    }
    if decimals > 18 {
        return Err(CryptoError::InvalidDecimals);
    }
    let pow = 10u128.pow(u32::from(decimals));
    let numerator = u128::from(amount_cents)
        .checked_mul(RATE_MICROS_SCALE)
        .and_then(|n| n.checked_mul(pow))
        .ok_or(CryptoError::Overflow)?;
    let raw = numerator.div_ceil(u128::from(rate_micros));
    if raw == 0 {
        return Err(CryptoError::ZeroAmount);
    }
    u64::try_from(raw).map_err(|_| CryptoError::Overflow)
}

/// A frozen quote for one invoice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CryptoQuote {
    /// Exact expected transfer in raw base units.
    pub amount_raw: u64,
    /// Frozen rate (fiat cents per whole asset ×1e6).
    pub rate_micros: u64,
    /// Provenance of the frozen rate (never empty).
    pub rate_source: String,
    /// Asset decimals.
    pub decimals: u8,
}

/// One observed chain payment carrying the invoice reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainObservation {
    /// Chain transaction signature (globally unique when present).
    pub tx_signature: String,
    /// Raw base units observed arriving at `pay_to` with the reference.
    pub amount_received_raw: u64,
    /// Confirmation depth observed.
    pub confirmations: u32,
    /// When the payment was observed.
    pub observed_at: DateTime<Utc>,
}

/// The outcome of applying an observation (or expiry) to an invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettlementOutcome {
    /// Payment seen, below confirmation depth.
    Detected,
    /// Credited (exact amount + depth + signature).
    Confirmed,
    /// Underpaid — not credited.
    Underpaid,
    /// Overpaid — manual review, not credited.
    Overpaid,
    /// Lifetime elapsed — terminal.
    Expired,
}

impl SettlementOutcome {
    /// Stable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            SettlementOutcome::Detected => "detected",
            SettlementOutcome::Confirmed => "confirmed",
            SettlementOutcome::Underpaid => "underpaid",
            SettlementOutcome::Overpaid => "overpaid",
            SettlementOutcome::Expired => "expired",
        }
    }
}

/// The settlement state of one crypto invoice (the 0086 mutable shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CryptoInvoice {
    /// Unique payer reference (memo). Globally unique per 0086.
    pub reference: String,
    /// Exact expected transfer in raw base units (> 0).
    pub amount_raw: u64,
    /// Confirmations required before credit (>= 1).
    pub required_confirmations: u32,
    /// Current status.
    pub status: CryptoInvoiceStatus,
    /// Raw units observed so far.
    pub amount_received_raw: u64,
    /// Confirmation depth observed so far.
    pub observed_confirmations: u32,
    /// Chain transaction that settled (when observed).
    pub tx_signature: Option<String>,
    /// Lifetime end.
    pub expires_at: DateTime<Utc>,
    /// First detection time.
    pub detected_at: Option<DateTime<Utc>>,
    /// Credit time.
    pub confirmed_at: Option<DateTime<Utc>>,
}

impl CryptoInvoice {
    /// A fresh awaiting-payment invoice.
    pub fn new(
        reference: impl Into<String>,
        amount_raw: u64,
        required_confirmations: u32,
        expires_at: DateTime<Utc>,
    ) -> Result<Self, CryptoError> {
        let reference = reference.into();
        if reference.trim().is_empty() || amount_raw == 0 || required_confirmations == 0 {
            return Err(CryptoError::InvalidObservation);
        }
        Ok(CryptoInvoice {
            reference,
            amount_raw,
            required_confirmations,
            status: CryptoInvoiceStatus::AwaitingPayment,
            amount_received_raw: 0,
            observed_confirmations: 0,
            tx_signature: None,
            expires_at,
            detected_at: None,
            confirmed_at: None,
        })
    }

    /// Apply one chain observation at `now`. Pure; never fabricates a read.
    ///
    /// Terminal states refuse further observation. An observation at/after
    /// expiry expires the invoice (a late payment is not auto-credited).
    /// Below depth ⇒ Detected. At depth: exact ⇒ Confirmed, short ⇒ Underpaid,
    /// excess ⇒ Overpaid (review).
    pub fn apply_observation(
        &mut self,
        obs: &ChainObservation,
        now: DateTime<Utc>,
    ) -> Result<SettlementOutcome, CryptoError> {
        if self.status.is_terminal() {
            return Err(CryptoError::AlreadySettled);
        }
        if now >= self.expires_at {
            self.status = CryptoInvoiceStatus::Expired;
            return Ok(SettlementOutcome::Expired);
        }
        if obs.tx_signature.trim().is_empty() {
            return Err(CryptoError::InvalidObservation);
        }
        self.tx_signature = Some(obs.tx_signature.clone());
        self.amount_received_raw = obs.amount_received_raw;
        self.observed_confirmations = obs.confirmations;
        if self.detected_at.is_none() {
            self.detected_at = Some(obs.observed_at);
        }
        if obs.confirmations < self.required_confirmations {
            self.status = CryptoInvoiceStatus::Detected;
            return Ok(SettlementOutcome::Detected);
        }
        match obs.amount_received_raw.cmp(&self.amount_raw) {
            std::cmp::Ordering::Less => {
                self.status = CryptoInvoiceStatus::Underpaid;
                Ok(SettlementOutcome::Underpaid)
            }
            std::cmp::Ordering::Greater => {
                self.status = CryptoInvoiceStatus::Overpaid;
                Ok(SettlementOutcome::Overpaid)
            }
            std::cmp::Ordering::Equal => {
                self.status = CryptoInvoiceStatus::Confirmed;
                self.confirmed_at = Some(now);
                Ok(SettlementOutcome::Confirmed)
            }
        }
    }

    /// Expire the invoice if its lifetime elapsed and it is not terminal.
    pub fn expire(&mut self, now: DateTime<Utc>) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        if now >= self.expires_at {
            self.status = CryptoInvoiceStatus::Expired;
            true
        } else {
            false
        }
    }

    /// Cancel the invoice (operator action). Terminal states are unchanged.
    pub fn cancel(&mut self) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.status = CryptoInvoiceStatus::Canceled;
        true
    }
}

/// A verified settlement adapter: identity + frozen quoting. Live chain
/// polling is a separate owner-only concern; observations are applied by the
/// pure [`CryptoInvoice`] state machine, not fabricated here.
pub trait CryptoSettlementAdapter: Send + Sync {
    /// The settlement chain.
    fn chain(&self) -> CryptoChain;
    /// The settlement asset.
    fn asset(&self) -> CryptoAsset;
    /// Receiving address (base58).
    fn pay_to(&self) -> &str;
    /// SPL mint for the asset (explicit, never derived from a symbol).
    fn asset_mint(&self) -> &str;
    /// Asset decimals.
    fn decimals(&self) -> u8;
    /// Confirmations required before credit.
    fn required_confirmations(&self) -> u32;
    /// Quote fiat cents → raw units at a frozen rate with provenance.
    fn quote(
        &self,
        amount_cents: u64,
        rate_micros: u64,
        rate_source: &str,
    ) -> Result<CryptoQuote, CryptoError>;
}

/// The Solana settlement adapter (the only verified chain).
#[derive(Debug, Clone)]
pub struct SolanaSettlementAdapter {
    asset: CryptoAsset,
    pay_to: String,
    asset_mint: String,
    decimals: u8,
    required_confirmations: u32,
}

impl SolanaSettlementAdapter {
    /// Build from config, refusing any unverified/incomplete field. Mirrors
    /// the config validation; an enabled-but-bad config is a typed refusal.
    pub fn from_config(cfg: &CryptoBillingConfig) -> Result<Self, CryptoError> {
        if !cfg.enabled {
            return Err(CryptoError::NotConfigured);
        }
        let chain = CryptoChain::parse(&cfg.chain)
            .ok_or_else(|| CryptoError::UnverifiedAdapter("chain must be solana".into()))?;
        if chain != CryptoChain::Solana {
            return Err(CryptoError::UnverifiedAdapter(
                "only solana is verified".into(),
            ));
        }
        let asset = CryptoAsset::parse(&cfg.asset)
            .ok_or_else(|| CryptoError::UnverifiedAdapter("asset must be SOL or USDC".into()))?;
        if cfg.pay_to.trim().is_empty()
            || bs58::decode(cfg.pay_to.trim())
                .into_vec()
                .map(|b| b.len())
                .unwrap_or(0)
                != 32
        {
            return Err(CryptoError::UnverifiedAdapter(
                "pay_to must be a 32-byte base58 address".into(),
            ));
        }
        if cfg.asset_mint.trim().is_empty() {
            return Err(CryptoError::UnverifiedAdapter(
                "asset_mint must be set explicitly".into(),
            ));
        }
        if cfg.rate_source.trim().is_empty() {
            return Err(CryptoError::UnverifiedAdapter(
                "rate_source must be set".into(),
            ));
        }
        if cfg.decimals > 18 {
            return Err(CryptoError::InvalidDecimals);
        }
        if cfg.required_confirmations == 0 {
            return Err(CryptoError::UnverifiedAdapter(
                "required_confirmations must be >= 1".into(),
            ));
        }
        Ok(SolanaSettlementAdapter {
            asset,
            pay_to: cfg.pay_to.trim().to_string(),
            asset_mint: cfg.asset_mint.trim().to_string(),
            decimals: cfg.decimals,
            required_confirmations: cfg.required_confirmations,
        })
    }
}

impl CryptoSettlementAdapter for SolanaSettlementAdapter {
    fn chain(&self) -> CryptoChain {
        CryptoChain::Solana
    }
    fn asset(&self) -> CryptoAsset {
        self.asset
    }
    fn pay_to(&self) -> &str {
        &self.pay_to
    }
    fn asset_mint(&self) -> &str {
        &self.asset_mint
    }
    fn decimals(&self) -> u8 {
        self.decimals
    }
    fn required_confirmations(&self) -> u32 {
        self.required_confirmations
    }
    fn quote(
        &self,
        amount_cents: u64,
        rate_micros: u64,
        rate_source: &str,
    ) -> Result<CryptoQuote, CryptoError> {
        if rate_source.trim().is_empty() {
            return Err(CryptoError::InvalidRate);
        }
        let amount_raw = quote_amount_raw(amount_cents, rate_micros, self.decimals)?;
        Ok(CryptoQuote {
            amount_raw,
            rate_micros,
            rate_source: rate_source.to_string(),
            decimals: self.decimals,
        })
    }
}

/// Registry of verified settlement adapters, keyed by chain. Only `solana`
/// can ever be registered in this build; an unknown chain is absent, never
/// guessed.
#[derive(Default)]
pub struct CryptoAdapterRegistry {
    adapters: HashMap<CryptoChain, std::sync::Arc<dyn CryptoSettlementAdapter>>,
}

impl CryptoAdapterRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from config: register the Solana adapter when enabled+verified.
    /// A disabled config yields an empty registry (crypto settlement off).
    pub fn from_config(cfg: &CryptoBillingConfig) -> Result<Self, CryptoError> {
        let mut registry = Self::new();
        if !cfg.enabled {
            return Ok(registry);
        }
        let adapter = SolanaSettlementAdapter::from_config(cfg)?;
        registry.register(std::sync::Arc::new(adapter));
        Ok(registry)
    }

    /// Register an adapter (replaces any prior adapter for its chain).
    pub fn register(&mut self, adapter: std::sync::Arc<dyn CryptoSettlementAdapter>) {
        self.adapters.insert(adapter.chain(), adapter);
    }

    /// Look up the verified adapter for a chain.
    pub fn get(&self, chain: CryptoChain) -> Option<std::sync::Arc<dyn CryptoSettlementAdapter>> {
        self.adapters.get(&chain).cloned()
    }

    /// Whether any adapter is registered.
    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn cfg() -> CryptoBillingConfig {
        CryptoBillingConfig {
            enabled: true,
            chain: "solana".into(),
            asset: "USDC".into(),
            pay_to: bs58::encode([3u8; 32]).into_string(),
            asset_mint: bs58::encode([7u8; 32]).into_string(),
            decimals: 6,
            required_confirmations: 2,
            invoice_ttl_secs: 3_600,
            rate_source: "fixture:usdc=1.00".into(),
            live_env: "LIVE_BILLING".into(),
        }
    }

    fn t0() -> DateTime<Utc> {
        Utc::now()
    }

    #[test]
    fn vocabularies_round_trip_and_are_closed() {
        assert_eq!(CryptoChain::parse("solana"), Some(CryptoChain::Solana));
        assert_eq!(CryptoChain::parse("ethereum"), None);
        assert_eq!(CryptoAsset::parse("usdc"), Some(CryptoAsset::Usdc));
        assert_eq!(CryptoAsset::parse("BTC"), None);
        for s in [
            "awaiting_payment",
            "detected",
            "confirmed",
            "underpaid",
            "overpaid",
            "expired",
            "canceled",
        ] {
            assert_eq!(CryptoInvoiceStatus::parse(s).unwrap().as_str(), s);
        }
        assert_eq!(CryptoInvoiceStatus::parse("paid"), None);
        assert!(CryptoInvoiceStatus::Confirmed.is_terminal());
        assert!(!CryptoInvoiceStatus::Detected.is_terminal());
    }

    #[test]
    fn quote_math_is_integer_and_rounds_up() {
        // 1 USDC (6 decimals) at 100 cents/USDC: $1.00 → 1_000_000 raw.
        assert_eq!(quote_amount_raw(100, 100_000_000, 6).unwrap(), 1_000_000);
        // $1.50 → 1_500_000.
        assert_eq!(quote_amount_raw(150, 100_000_000, 6).unwrap(), 1_500_000);
        // 1 SOL (9 decimals) at 15000 cents/SOL: $150 → 1e9 lamports.
        assert_eq!(
            quote_amount_raw(15_000, 15_000_000_000, 9).unwrap(),
            1_000_000_000
        );
        // Rounding up: a tiny amount still yields >= 1 base unit.
        assert_eq!(quote_amount_raw(1, 100_000_000, 6).unwrap(), 10_000);
    }

    #[test]
    fn quote_refuses_bad_inputs() {
        assert_eq!(
            quote_amount_raw(100, 0, 6).unwrap_err(),
            CryptoError::InvalidRate
        );
        assert_eq!(
            quote_amount_raw(100, 100_000_000, 19).unwrap_err(),
            CryptoError::InvalidDecimals
        );
        assert_eq!(
            quote_amount_raw(0, 100_000_000, 6).unwrap_err(),
            CryptoError::ZeroAmount
        );
        assert_eq!(
            quote_amount_raw(u64::MAX, 1, 18).unwrap_err(),
            CryptoError::Overflow
        );
    }

    #[test]
    fn detection_then_confirmation_at_depth() {
        let mut inv =
            CryptoInvoice::new("ref-1", 1_000_000, 2, t0() + Duration::seconds(3600)).unwrap();
        let now = t0();
        let obs = ChainObservation {
            tx_signature: "sig1".into(),
            amount_received_raw: 1_000_000,
            confirmations: 1,
            observed_at: now,
        };
        assert_eq!(
            inv.apply_observation(&obs, now).unwrap(),
            SettlementOutcome::Detected
        );
        assert_eq!(inv.status, CryptoInvoiceStatus::Detected);
        assert!(inv.confirmed_at.is_none());
        // Reach depth with exact amount → confirmed.
        let obs2 = ChainObservation {
            confirmations: 2,
            ..obs.clone()
        };
        assert_eq!(
            inv.apply_observation(&obs2, now).unwrap(),
            SettlementOutcome::Confirmed
        );
        assert_eq!(inv.status, CryptoInvoiceStatus::Confirmed);
        assert!(inv.confirmed_at.is_some());
        assert_eq!(inv.tx_signature.as_deref(), Some("sig1"));
    }

    #[test]
    fn underpaid_and_overpaid_are_never_auto_credited() {
        let now = t0();
        let mut short =
            CryptoInvoice::new("ref-s", 1_000_000, 1, now + Duration::seconds(3600)).unwrap();
        let obs = ChainObservation {
            tx_signature: "s".into(),
            amount_received_raw: 999_999,
            confirmations: 5,
            observed_at: now,
        };
        assert_eq!(
            short.apply_observation(&obs, now).unwrap(),
            SettlementOutcome::Underpaid
        );
        assert_eq!(short.status, CryptoInvoiceStatus::Underpaid);
        assert!(short.confirmed_at.is_none());

        let mut over =
            CryptoInvoice::new("ref-o", 1_000_000, 1, now + Duration::seconds(3600)).unwrap();
        let obs = ChainObservation {
            tx_signature: "o".into(),
            amount_received_raw: 1_000_001,
            confirmations: 5,
            observed_at: now,
        };
        assert_eq!(
            over.apply_observation(&obs, now).unwrap(),
            SettlementOutcome::Overpaid
        );
        assert_eq!(over.status, CryptoInvoiceStatus::Overpaid);
        assert!(over.confirmed_at.is_none());
    }

    #[test]
    fn expiry_is_terminal_and_blocks_late_credit() {
        let now = t0();
        let mut inv =
            CryptoInvoice::new("ref-e", 1_000_000, 1, now + Duration::seconds(10)).unwrap();
        let late = now + Duration::seconds(20);
        let obs = ChainObservation {
            tx_signature: "late".into(),
            amount_received_raw: 1_000_000,
            confirmations: 5,
            observed_at: late,
        };
        assert_eq!(
            inv.apply_observation(&obs, late).unwrap(),
            SettlementOutcome::Expired
        );
        assert_eq!(inv.status, CryptoInvoiceStatus::Expired);
        // A further observation on a terminal invoice is refused.
        assert_eq!(
            inv.apply_observation(&obs, late).unwrap_err(),
            CryptoError::AlreadySettled
        );
    }

    #[test]
    fn confirmed_invoice_refuses_further_observation() {
        let now = t0();
        let mut inv =
            CryptoInvoice::new("ref-c", 1_000_000, 1, now + Duration::seconds(3600)).unwrap();
        let obs = ChainObservation {
            tx_signature: "c".into(),
            amount_received_raw: 1_000_000,
            confirmations: 1,
            observed_at: now,
        };
        inv.apply_observation(&obs, now).unwrap();
        assert_eq!(
            inv.apply_observation(&obs, now).unwrap_err(),
            CryptoError::AlreadySettled
        );
    }

    #[test]
    fn an_empty_signature_is_refused() {
        let now = t0();
        let mut inv =
            CryptoInvoice::new("ref-x", 1_000_000, 1, now + Duration::seconds(3600)).unwrap();
        let obs = ChainObservation {
            tx_signature: "  ".into(),
            amount_received_raw: 1_000_000,
            confirmations: 1,
            observed_at: now,
        };
        assert_eq!(
            inv.apply_observation(&obs, now).unwrap_err(),
            CryptoError::InvalidObservation
        );
    }

    #[test]
    fn cancel_and_expire_respect_terminal_states() {
        let now = t0();
        let mut inv =
            CryptoInvoice::new("ref-k", 1_000_000, 1, now + Duration::seconds(3600)).unwrap();
        assert!(inv.cancel());
        assert_eq!(inv.status, CryptoInvoiceStatus::Canceled);
        assert!(!inv.cancel()); // already terminal
        assert!(!inv.expire(now + Duration::seconds(7200)));
    }

    #[test]
    fn adapter_builds_only_from_a_verified_config() {
        assert!(SolanaSettlementAdapter::from_config(&cfg()).is_ok());
        let mut bad = cfg();
        bad.enabled = false;
        assert_eq!(
            SolanaSettlementAdapter::from_config(&bad).unwrap_err(),
            CryptoError::NotConfigured
        );
        let mut bad = cfg();
        bad.chain = "ethereum".into();
        assert!(matches!(
            SolanaSettlementAdapter::from_config(&bad).unwrap_err(),
            CryptoError::UnverifiedAdapter(_)
        ));
        let mut bad = cfg();
        bad.pay_to = "not-base58".into();
        assert!(matches!(
            SolanaSettlementAdapter::from_config(&bad).unwrap_err(),
            CryptoError::UnverifiedAdapter(_)
        ));
        let mut bad = cfg();
        bad.asset_mint = String::new();
        assert!(matches!(
            SolanaSettlementAdapter::from_config(&bad).unwrap_err(),
            CryptoError::UnverifiedAdapter(_)
        ));
        let mut bad = cfg();
        bad.rate_source = String::new();
        assert!(matches!(
            SolanaSettlementAdapter::from_config(&bad).unwrap_err(),
            CryptoError::UnverifiedAdapter(_)
        ));
    }

    #[test]
    fn adapter_quote_requires_provenance() {
        let adapter = SolanaSettlementAdapter::from_config(&cfg()).unwrap();
        let q = adapter.quote(100, 100_000_000, "fixture").unwrap();
        assert_eq!(q.amount_raw, 1_000_000);
        assert_eq!(q.decimals, 6);
        assert_eq!(
            adapter.quote(100, 100_000_000, "  ").unwrap_err(),
            CryptoError::InvalidRate
        );
    }

    #[test]
    fn registry_only_holds_verified_chains() {
        let registry = CryptoAdapterRegistry::from_config(&cfg()).unwrap();
        assert!(!registry.is_empty());
        assert!(registry.get(CryptoChain::Solana).is_some());
        // Disabled config → empty registry.
        let mut off = cfg();
        off.enabled = false;
        assert!(CryptoAdapterRegistry::from_config(&off).unwrap().is_empty());
    }
}

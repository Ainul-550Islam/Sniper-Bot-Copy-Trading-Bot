//! Read-only token-panel market source (Part A batch 11).
//!
//! Serves the newest persisted 1-minute candle for a mint from the PUBLIC
//! `market_candles` table (0083). It is deliberately conservative:
//!
//! * a gap-fill / zero-trade candle is **not** evidence of activity → `None`;
//! * an observation older than the configured freshness bound → `None`;
//! * the price is the exact integer close in quote MICROS per whole base
//!   token, with the candle's `source` and last-trade timestamp attached. No
//!   quote asset is assumed and no figure is computed or invented.
//!
//! A backend failure is `Err(Unavailable)`; the UX renders the same honest
//! "market data unavailable" notice. This source never fetches live and never
//! moves money.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::db::market_candles::MarketCandleRepo;
use bot_core::db::Database;
use bot_core::market_data::ohlc::{Candle, Timeframe};
use module_telegram::panel::{PanelDataError, PanelDataSource, PanelMarket};

/// Panel source over persisted candles with a hard freshness bound.
pub struct CandlePanelSource {
    repo: MarketCandleRepo,
    max_age_ms: i64,
}

impl CandlePanelSource {
    /// `max_age_secs = 0` disables cached figures entirely (mint-only cards).
    pub fn new(db: Arc<Database>, max_age_secs: u64) -> Self {
        CandlePanelSource {
            repo: MarketCandleRepo::new(db),
            max_age_ms: i64::try_from(max_age_secs)
                .unwrap_or(i64::MAX)
                .saturating_mul(1000),
        }
    }
}

/// Pure projection of one candle into panel figures, enforcing the honesty
/// rules. Extracted so the freshness/gap logic is unit-testable without a DB.
fn candle_to_panel(candle: &Candle, now_ms: i64, max_age_ms: i64) -> Option<PanelMarket> {
    if max_age_ms <= 0 || candle.is_gap_fill || candle.trade_count <= 0 {
        return None;
    }
    let last = candle.last_trade_ts_ms?;
    if last <= 0 || now_ms.saturating_sub(last) > max_age_ms {
        return None;
    }
    Some(PanelMarket {
        price_micros: Some(candle.close_micros),
        source: Some(candle.source.clone()),
        as_of_ms: Some(last),
        ..PanelMarket::default()
    })
}

#[async_trait]
impl PanelDataSource for CandlePanelSource {
    async fn market(&self, mint: &str, now_ms: i64) -> Result<Option<PanelMarket>, PanelDataError> {
        if self.max_age_ms <= 0 || mint.trim().is_empty() {
            return Ok(None);
        }
        let candles = self
            .repo
            .series(mint, Timeframe::Min1, None, 1)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "panel candle read failed");
                PanelDataError::Unavailable
            })?;
        Ok(candles
            .last()
            .and_then(|c| candle_to_panel(c, now_ms, self.max_age_ms)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle() -> Candle {
        Candle {
            mint: "m".into(),
            timeframe: Timeframe::Min1,
            bucket_start_ms: 1_000,
            open_micros: 10,
            high_micros: 20,
            low_micros: 5,
            close_micros: 15,
            volume_base_raw: 1,
            volume_quote_micros: 1,
            trade_count: 2,
            is_gap_fill: false,
            source: "geyser".into(),
            first_trade_ts_ms: Some(1_000),
            last_trade_ts_ms: Some(2_000),
            correction_count: 0,
            updated_at_ms: 2_000,
        }
    }

    #[test]
    fn fresh_real_candle_projects_with_provenance() {
        let m = candle_to_panel(&candle(), 3_000, 5_000).unwrap();
        assert_eq!(m.price_micros, Some(15));
        assert_eq!(m.source.as_deref(), Some("geyser"));
        assert_eq!(m.as_of_ms, Some(2_000));
        assert!(m.liquidity.is_none() && m.holders.is_none());
    }

    #[test]
    fn stale_gap_and_zero_age_are_refused() {
        assert!(candle_to_panel(&candle(), 100_000, 5_000).is_none()); // stale
        let mut gap = candle();
        gap.is_gap_fill = true;
        assert!(candle_to_panel(&gap, 3_000, 5_000).is_none());
        assert!(candle_to_panel(&candle(), 3_000, 0).is_none()); // disabled
        let mut no_ts = candle();
        no_ts.last_trade_ts_ms = None;
        assert!(candle_to_panel(&no_ts, 3_000, 5_000).is_none());
    }
}

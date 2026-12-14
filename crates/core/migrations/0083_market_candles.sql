-- 0083_market_candles.sql — PUBLIC market data, deliberately NOT tenant-keyed.
--
-- A candle is a fact about a public mint, identical for every tenant. There
-- is no `organization_id` column on purpose: adding one would make the same
-- public price history N copies and would let one tenant's write shadow
-- another tenant's chart. Because the table carries no tenant column it is
-- outside the tenant_org_isolation policy set (scripts/check-rls-coverage.sh
-- only inspects tables that HAVE organization_id/org_id/tenant_id).
--
-- INTEGER OHLC. Prices are MICROS of quote per one whole base token
-- (`price_micros = quote_raw * 1e6 * 10^base_decimals / (base_raw * 10^quote_decimals)`
-- is computed in Rust with i128 and stored as bigint). Volumes are raw base
-- units and quote micros. No f64 column exists here.
--
-- `is_gap_fill` distinguishes a bucket with NO trades (carried forward from
-- the previous close, trade_count = 0) from a bucket built from real trades.
-- A gap candle is a rendering convenience, never evidence of activity.
--
-- `source` names the tape the candle was built from, and `correction_count`
-- counts late trades folded into an already-written bucket, so a chart can
-- explain why a historical candle changed.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.market_candles;

CREATE TABLE IF NOT EXISTS public.market_candles (
    mint text NOT NULL CHECK (length(btrim(mint)) > 0),
    timeframe text NOT NULL CHECK (timeframe IN ('1s','1m','5m','1h')),
    bucket_start_ms bigint NOT NULL CHECK (bucket_start_ms >= 0),
    open_micros bigint NOT NULL CHECK (open_micros >= 0),
    high_micros bigint NOT NULL CHECK (high_micros >= 0),
    low_micros bigint NOT NULL CHECK (low_micros >= 0),
    close_micros bigint NOT NULL CHECK (close_micros >= 0),
    volume_base_raw bigint NOT NULL DEFAULT 0 CHECK (volume_base_raw >= 0),
    volume_quote_micros bigint NOT NULL DEFAULT 0 CHECK (volume_quote_micros >= 0),
    trade_count integer NOT NULL DEFAULT 0 CHECK (trade_count >= 0),
    is_gap_fill boolean NOT NULL DEFAULT false,
    source text NOT NULL CHECK (length(btrim(source)) > 0),
    first_trade_ts_ms bigint,
    last_trade_ts_ms bigint,
    correction_count integer NOT NULL DEFAULT 0 CHECK (correction_count >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (mint, timeframe, bucket_start_ms),
    CHECK (low_micros <= high_micros),
    CHECK (open_micros BETWEEN low_micros AND high_micros),
    CHECK (close_micros BETWEEN low_micros AND high_micros),
    -- A bucket with no trades cannot claim a volume, and a gap candle must
    -- be flat: open = high = low = close.
    CHECK (trade_count > 0 OR (volume_base_raw = 0 AND volume_quote_micros = 0)),
    CHECK (NOT is_gap_fill OR (trade_count = 0 AND open_micros = close_micros
                               AND high_micros = close_micros AND low_micros = close_micros))
);

CREATE INDEX IF NOT EXISTS market_candles_series_idx
    ON public.market_candles (mint, timeframe, bucket_start_ms DESC);
CREATE INDEX IF NOT EXISTS market_candles_retention_idx
    ON public.market_candles (timeframe, bucket_start_ms);

GRANT SELECT, INSERT, UPDATE ON public.market_candles TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.market_candles TO bot_system;

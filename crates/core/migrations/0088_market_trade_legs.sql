-- 0088_market_trade_legs.sql — PUBLIC observed trade legs, NOT tenant-keyed.
--
-- This is the observation ledger the discovery scorer was missing. Batch 13
-- recorded why the existing `copy_events` ledger cannot serve that role:
-- its amounts are `double precision` (float -> money math is forbidden) and it
-- is tenant-scoped (0023), while `leader_stats` is PUBLIC, so republishing it
-- would leak which wallets an organization tracks.
--
-- This table follows the `market_candles` (0083) precedent instead: a trade a
-- wallet made on a public venue is a public fact, identical for every
-- organization. There is deliberately NO `organization_id` column, so the table
-- is outside the tenant_org_isolation policy set (scripts/check-rls-coverage.sh
-- only inspects tables that HAVE organization_id/org_id/tenant_id). Nothing here
-- is copied from a tenant's private rows; a future chain observer writes
-- observations directly.
--
-- INTEGER ONLY. `base_raw` is raw base-token units, `quote_micros` is quote
-- MICROS (fees already included by the observer). `base_decimals` /
-- `quote_decimals` travel with every leg so a consumer can render a unit without
-- guessing. No f64 column exists here.
--
-- IMMUTABLE ECONOMICS. A leg is an observation, not a mutable record: there is
-- no UPDATE path in the repository. A re-delivered `leg_id` with identical
-- economics is a duplicate; one with DIFFERENT economics is a conflict and is
-- refused, so a restated history cannot silently rewrite a scorecard.
--
-- `source` names the feed/decoder that observed the leg and `counterparty` is
-- kept when known, so the scorer can still classify a self-transfer as wash.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.market_trade_legs;

CREATE TABLE IF NOT EXISTS public.market_trade_legs (
    leg_id         text        PRIMARY KEY CHECK (length(btrim(leg_id)) > 0),
    leader         text        NOT NULL CHECK (length(btrim(leader)) > 0),
    mint           text        NOT NULL CHECK (length(btrim(mint)) > 0),
    quote_asset    text        NOT NULL CHECK (length(btrim(quote_asset)) > 0),
    side           text        NOT NULL CHECK (side IN ('buy','sell')),
    base_raw       bigint      NOT NULL CHECK (base_raw > 0),
    quote_micros   bigint      NOT NULL CHECK (quote_micros >= 0),
    base_decimals  smallint    NOT NULL CHECK (base_decimals BETWEEN 0 AND 18),
    quote_decimals smallint    NOT NULL CHECK (quote_decimals BETWEEN 0 AND 18),
    ts_ms          bigint      NOT NULL CHECK (ts_ms >= 0),
    counterparty   text,
    source         text        NOT NULL CHECK (length(btrim(source)) > 0),
    observed_at    timestamptz NOT NULL DEFAULT now()
);

-- The pairing read walks one wallet's book in time order.
CREATE INDEX IF NOT EXISTS market_trade_legs_book_idx
    ON public.market_trade_legs (leader, mint, quote_asset, ts_ms);

-- Retention pruning and windowed reads.
CREATE INDEX IF NOT EXISTS market_trade_legs_ts_idx
    ON public.market_trade_legs (ts_ms);

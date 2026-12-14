-- 0085_leader_stats.sql — DERIVED public leader performance. Not tenant-keyed.
--
-- A leader wallet's track record is a fact about that public wallet, not
-- about the tenant that happened to compute it, so there is no
-- `organization_id` column (same reasoning as market_candles in 0083).
-- Rows are RECOMPUTED, never authoritative money: the realized-PnL inputs
-- come from closed round trips observed on chain.
--
-- Honesty columns, all mandatory:
--   sample_size        — closed round trips behind the numbers
--   eligible           — sample_size >= min_samples AND the wash filter ran;
--                        an ineligible row MUST NOT be ranked or scored
--   score_bps          — NULL while ineligible (never 0, which would read
--                        as "scored zero" instead of "not scored")
--   wash_excluded      — round trips dropped as self-transfer / wash patterns
--   method_version     — the scoring recipe, so a formula change cannot
--                        silently restate an old row
--
-- Only REALIZED PnL is stored. There is deliberately no unrealized column:
-- an open position's mark is not a result.
--
-- Amounts are integer MICROS of the quote asset; PnL may be negative.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.leader_stats;

CREATE TABLE IF NOT EXISTS public.leader_stats (
    leader text NOT NULL CHECK (length(btrim(leader)) > 0),
    -- `stat_window`, NOT `window`: WINDOW is a reserved SQL keyword, so an
    -- unquoted `window` column is a syntax error (PostgreSQL 17 rejects the
    -- whole CREATE TABLE). The API field stays `window`; only the column name
    -- differs.
    stat_window text NOT NULL CHECK (stat_window IN ('7d','30d','90d','all')),
    quote_asset text NOT NULL CHECK (length(btrim(quote_asset)) > 0),
    sample_size integer NOT NULL DEFAULT 0 CHECK (sample_size >= 0),
    min_samples integer NOT NULL CHECK (min_samples >= 1),
    win_count integer NOT NULL DEFAULT 0 CHECK (win_count >= 0),
    loss_count integer NOT NULL DEFAULT 0 CHECK (loss_count >= 0),
    wash_excluded integer NOT NULL DEFAULT 0 CHECK (wash_excluded >= 0),
    realized_pnl_micros bigint NOT NULL DEFAULT 0,
    gross_profit_micros bigint NOT NULL DEFAULT 0 CHECK (gross_profit_micros >= 0),
    gross_loss_micros bigint NOT NULL DEFAULT 0 CHECK (gross_loss_micros >= 0),
    median_hold_secs bigint CHECK (median_hold_secs IS NULL OR median_hold_secs >= 0),
    eligible boolean NOT NULL DEFAULT false,
    score_bps integer CHECK (score_bps IS NULL OR score_bps BETWEEN 0 AND 10000),
    method_version text NOT NULL CHECK (length(btrim(method_version)) > 0),
    computed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (leader, stat_window, method_version),
    CHECK (win_count + loss_count <= sample_size),
    -- An ineligible row carries no score; an eligible row must carry one.
    CHECK (eligible = (score_bps IS NOT NULL)),
    CHECK (NOT eligible OR sample_size >= min_samples)
);

CREATE INDEX IF NOT EXISTS leader_stats_rank_idx
    ON public.leader_stats (stat_window, method_version, eligible, score_bps DESC);
CREATE INDEX IF NOT EXISTS leader_stats_computed_idx
    ON public.leader_stats (computed_at);

GRANT SELECT, INSERT, UPDATE ON public.leader_stats TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.leader_stats TO bot_system;

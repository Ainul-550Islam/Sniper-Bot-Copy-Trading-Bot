-- 0081_platform_revenue_ledger.sql — tenant-scoped REALIZED platform revenue.
--
-- One row per (organization, intent, surface): the fee that was actually
-- earned on a settled fact, not an assessment. `platform_fee_projections`
-- (0076) records what was ASSESSED at intent time; this table records what
-- is POSTED once the underlying fact is proven:
--
--   evidence_kind = 'confirmed_fill'      — venue/chain confirmed the fill
--   evidence_kind = 'realized_settlement' — a position/market settled
--   evidence_kind = 'paper_model'         — paper mode, no money moved
--
-- A projection is never promoted to revenue by a timer, a retry or a
-- "probably landed" broadcast: `reference_id` must name the proven fact
-- (transaction signature, venue trade id, settlement id, paper fill id).
--
-- Amounts are INTEGER MICROS (1e6 of `asset`), matching
-- `bot_core::billing::platform_fee`. `fee_bps` / `notional_micros` are the
-- frozen intent-time policy inputs, copied here so a later config change
-- cannot restate history. No FK to platform_fee_intent_policy: operator
-- (non-tenant) postings have no policy row, and a missing policy must not
-- silently delete revenue evidence.
--
-- Immutable: bot_app may SELECT and INSERT only. Corrections are new rows
-- under a new intent/surface identity, never UPDATE/DELETE.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.platform_revenue_ledger;

CREATE TABLE IF NOT EXISTS public.platform_revenue_ledger (
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE CASCADE,
    intent_id text NOT NULL CHECK (length(btrim(intent_id)) > 0),
    surface text NOT NULL CHECK (surface IN ('sniper','copy','telegram_swap','polymarket')),
    mode text NOT NULL CHECK (mode IN ('paper','simulate','live')),
    evidence_kind text NOT NULL
        CHECK (evidence_kind IN ('confirmed_fill','realized_settlement','paper_model')),
    reference_id text NOT NULL CHECK (length(btrim(reference_id)) > 0),
    asset text NOT NULL CHECK (length(btrim(asset)) > 0),
    fee_micros bigint NOT NULL CHECK (fee_micros >= 0),
    notional_micros bigint NOT NULL CHECK (notional_micros >= 0),
    fee_bps integer NOT NULL CHECK (fee_bps BETWEEN 0 AND 500),
    wallet text,
    trade_id text,
    position_id text,
    occurred_at timestamptz NOT NULL,
    posted_at timestamptz NOT NULL DEFAULT now(),
    -- The business key the spec requires: one realized fee per intent+surface.
    PRIMARY KEY (organization_id, intent_id, surface),
    -- Paper revenue may never be presented as live money.
    CHECK (mode <> 'live' OR evidence_kind <> 'paper_model')
);

CREATE INDEX IF NOT EXISTS platform_revenue_ledger_report_idx
    ON public.platform_revenue_ledger (organization_id, posted_at DESC);
CREATE INDEX IF NOT EXISTS platform_revenue_ledger_surface_idx
    ON public.platform_revenue_ledger (organization_id, surface, mode, asset);
CREATE INDEX IF NOT EXISTS platform_revenue_ledger_reference_idx
    ON public.platform_revenue_ledger (organization_id, reference_id);

ALTER TABLE public.platform_revenue_ledger ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.platform_revenue_ledger FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.platform_revenue_ledger;
CREATE POLICY tenant_org_isolation ON public.platform_revenue_ledger
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
REVOKE UPDATE, DELETE ON public.platform_revenue_ledger FROM bot_app;
GRANT SELECT, INSERT ON public.platform_revenue_ledger TO bot_app;
GRANT SELECT, INSERT ON public.platform_revenue_ledger TO bot_system;

-- 0084_wallet_tracker.sql — tenant-scoped tracked-wallet registry.
--
-- The watch list a tenant owns: which wallets its copy/discovery surface
-- follows, where the entry came from (manual, import, discovery) and when
-- activity was last observed. This is a WATCH LIST, not a leader scoreboard:
-- derived performance lives in `leader_stats` (0085) and is public.
--
-- `enabled = false` keeps the row (and its provenance) while stopping the
-- feed subscription, so re-enabling never loses the import audit trail.
-- `last_seen_signature` is the durable replay cursor for the feed: after a
-- restart the tracker resumes AFTER this signature instead of re-mirroring
-- history or silently skipping it.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.wallet_tracker;

CREATE TABLE IF NOT EXISTS public.wallet_tracker (
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE CASCADE,
    wallet text NOT NULL CHECK (length(btrim(wallet)) > 0),
    label text,
    enabled boolean NOT NULL DEFAULT true,
    source text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual','import','discovery')),
    notes text,
    last_seen_signature text,
    last_seen_slot bigint CHECK (last_seen_slot IS NULL OR last_seen_slot >= 0),
    last_seen_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, wallet)
);

CREATE INDEX IF NOT EXISTS wallet_tracker_enabled_idx
    ON public.wallet_tracker (organization_id, enabled, wallet);
CREATE INDEX IF NOT EXISTS wallet_tracker_activity_idx
    ON public.wallet_tracker (organization_id, last_seen_at DESC);

ALTER TABLE public.wallet_tracker ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.wallet_tracker FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.wallet_tracker;
CREATE POLICY tenant_org_isolation ON public.wallet_tracker
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON public.wallet_tracker TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.wallet_tracker TO bot_system;

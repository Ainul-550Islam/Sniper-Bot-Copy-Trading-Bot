-- 0082_telegram_user_settings.sql — per-user Telegram UX settings + the RLS
-- backfill 0058 never had.
--
-- Two independent changes, both forward-only:
--
-- 1. NEW `telegram_user_settings`: one row per (organization, chat, user).
--    A missing row means the compiled defaults (language 'en', alerts on,
--    slippage inherited from the tenant config). Money-shaped fields are
--    INTEGER: lamports and basis points, never floats.
--
-- 2. `telegram_chat_prefs` (0058) was created BEFORE the RLS foundation
--    (0060) and was never enrolled: it carries `organization_id` but had no
--    ENABLE/FORCE ROW LEVEL SECURITY and no tenant policy, so `bot_app`
--    could read every tenant's alert preferences. Enrol it here with the
--    same policy shape as every other tenant table. Existing rows are
--    untouched; no FK is added forward (an orphan row must not break the
--    migration — it becomes invisible to bot_app instead, which is the
--    fail-closed direction).
--
-- ROLLBACK (manual, owner only):
--   DROP TABLE IF EXISTS public.telegram_user_settings;
--   DROP POLICY IF EXISTS tenant_org_isolation ON public.telegram_chat_prefs;
--   ALTER TABLE public.telegram_chat_prefs DISABLE ROW LEVEL SECURITY;

CREATE TABLE IF NOT EXISTS public.telegram_user_settings (
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE CASCADE,
    chat_id bigint NOT NULL,
    user_id bigint NOT NULL,
    language text NOT NULL DEFAULT 'en' CHECK (language IN ('en','bn')),
    alerts_enabled boolean NOT NULL DEFAULT true,
    slippage_bps integer NOT NULL DEFAULT 100 CHECK (slippage_bps BETWEEN 0 AND 10000),
    default_buy_lamports bigint NOT NULL DEFAULT 0 CHECK (default_buy_lamports >= 0),
    panel_compact boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, chat_id, user_id)
);

CREATE INDEX IF NOT EXISTS telegram_user_settings_chat_idx
    ON public.telegram_user_settings (organization_id, chat_id);

ALTER TABLE public.telegram_user_settings ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.telegram_user_settings FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.telegram_user_settings;
CREATE POLICY tenant_org_isolation ON public.telegram_user_settings
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON public.telegram_user_settings TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.telegram_user_settings TO bot_system;

-- 0058 backfill: same isolation policy, mutable preferences.
ALTER TABLE public.telegram_chat_prefs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.telegram_chat_prefs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.telegram_chat_prefs;
CREATE POLICY tenant_org_isolation ON public.telegram_chat_prefs
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON public.telegram_chat_prefs TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.telegram_chat_prefs TO bot_system;

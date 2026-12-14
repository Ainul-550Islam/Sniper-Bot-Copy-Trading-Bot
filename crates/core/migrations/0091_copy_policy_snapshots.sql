-- 0091_copy_policy_snapshots.sql — the persisted frozen-policy artifact for
-- tenant copy execution (Part A A033, "freeze policy").
--
-- WHY THIS EXISTS.
--
-- A mirrored buy is a decision made under a POLICY: the leader's wallet rule
-- (fixed size / fraction / caps / slippage / pause), the module's copy config,
-- the risk envelope and the execution mode. Until now that policy existed only
-- in the process that made the decision. `copy_events` records what happened
-- (stage, reject reason, intent, position) and the LEADER's raw figures — never
-- the follower's policy. After a hot config reload nobody could answer "why was
-- this mirror 0.05 SOL at 15% slippage?", and a replay of the same leader event
-- under a CHANGED policy was indistinguishable from the original decision.
--
-- Polymarket already freezes its decision (`OrderSignal`, persisted per signal
-- in `poly_signals`), and the platform fee path freezes its policy per intent
-- (0077 `platform_fee_intent_policy`). Copy had no equivalent.
--
-- TWO TABLES, NOT ONE.
--
-- The policy is usually IDENTICAL for thousands of consecutive events. Storing
-- the full document per event would duplicate kilobytes per leader trade, so
-- the artifact is content-addressed and stored once:
--
--   * `copy_policy_artifacts` — `(organization_id, policy_id)` → the canonical
--     policy document. `policy_id` is `cpol_` + sha256 of the canonical JSON,
--     so the same policy always derives the same id and a different policy
--     cannot reuse one.
--   * `copy_event_policy` — `(organization_id, event_id)` → the policy_id that
--     was in force BEFORE the pipeline ran for that leader event.
--
-- IMMUTABILITY IS THE POINT.
--
-- Both tables are append-only: UPDATE and DELETE are revoked from `bot_app`,
-- exactly as 0077 does for the fee policy. Re-freezing the SAME event with the
-- SAME policy is a no-op replay; re-freezing it with a DIFFERENT policy is a
-- CONFLICT the caller must surface, never a silent overwrite. That is what
-- makes the artifact evidence rather than a mutable note.
--
-- RLS: both tables are tenant-local (`app.current_org_id()`), FORCE'd so the
-- table owner is not exempt. The binding's foreign key is COMPOSITE
-- (organization_id, policy_id) so a tenant can never bind another tenant's
-- artifact.
--
-- Forward-only; idempotent; no data rewrite.

CREATE TABLE IF NOT EXISTS public.copy_policy_artifacts (
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE CASCADE,
    policy_id text NOT NULL CHECK (policy_id ~ '^cpol_[0-9a-f]{64}$'),
    -- Canonical (sorted-key) JSON of the decision inputs: leader rule, copy
    -- config (without the other leaders' rules), risk config, execution mode.
    policy jsonb NOT NULL CHECK (jsonb_typeof(policy) = 'object'),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, policy_id)
);
ALTER TABLE public.copy_policy_artifacts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.copy_policy_artifacts FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.copy_policy_artifacts;
CREATE POLICY tenant_org_isolation ON public.copy_policy_artifacts
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
REVOKE UPDATE, DELETE ON public.copy_policy_artifacts FROM bot_app;
GRANT SELECT, INSERT ON public.copy_policy_artifacts TO bot_app;
GRANT SELECT, INSERT ON public.copy_policy_artifacts TO bot_system;

CREATE TABLE IF NOT EXISTS public.copy_event_policy (
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE CASCADE,
    event_id text NOT NULL CHECK (length(btrim(event_id)) > 0),
    policy_id text NOT NULL,
    leader text NOT NULL CHECK (length(btrim(leader)) > 0),
    mode text NOT NULL CHECK (mode IN ('paper', 'simulate', 'live')),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, event_id),
    CONSTRAINT copy_event_policy_artifact_fkey
        FOREIGN KEY (organization_id, policy_id)
        REFERENCES public.copy_policy_artifacts (organization_id, policy_id)
        ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS copy_event_policy_policy_idx
    ON public.copy_event_policy (organization_id, policy_id, created_at);
ALTER TABLE public.copy_event_policy ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.copy_event_policy FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.copy_event_policy;
CREATE POLICY tenant_org_isolation ON public.copy_event_policy
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
REVOKE UPDATE, DELETE ON public.copy_event_policy FROM bot_app;
GRANT SELECT, INSERT ON public.copy_event_policy TO bot_app;
GRANT SELECT, INSERT ON public.copy_event_policy TO bot_system;

-- Verification (operator): both tables append-only for bot_app, composite FK,
-- and one binding per tenant event.
--    SELECT conrelid::regclass, conname, pg_get_constraintdef(oid)
--    FROM   pg_constraint
--    WHERE  conrelid IN ('public.copy_policy_artifacts'::regclass,
--                        'public.copy_event_policy'::regclass)
--    ORDER  BY conrelid::regclass::text, conname;
--    SELECT has_table_privilege('bot_app', 'public.copy_event_policy', 'UPDATE');

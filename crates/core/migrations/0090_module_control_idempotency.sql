-- 0090_module_control_idempotency.sql — durable retry identity for tenant
-- module control actions (A111).
--
-- WHY THIS TABLE EXISTS.
--
-- `POST /api/tenant/{module}/controls` is a money-safety action: pausing a
-- module stops it trading. A client whose request times out cannot know
-- whether the pause landed, so it retries. Before this migration every retry
-- was a NEW write: `tenant_module_controls.version` advanced again,
-- `updated_at` / `updated_by` were restamped, and the audit trail showed
-- several operator actions where the operator performed one.
--
-- A caller-supplied idempotency token now names ONE intended action. The
-- first request claims `(organization_id, module, token)` and records the
-- outcome it produced; a retry with the same token replays that recorded
-- outcome instead of writing again. A DIFFERENT action under the same token
-- is a conflict, never a silent overwrite.
--
-- WHY `outcome` IS NULLABLE.
--
-- The claim is inserted BEFORE the control write, so two simultaneous
-- retries cannot both perform it. A row with `outcome IS NULL` is therefore
-- an action IN FLIGHT (or one whose writer died before recording its
-- result): the API answers 409 and tells the caller to retry, rather than
-- guessing whether the pause landed. `outcome` is the exact
-- `control_result` object the first caller received.
--
-- TENANT SCOPING.
--
-- The token namespace is per organization AND per module: two tenants may
-- reuse the same token string without colliding, and a tenant's sniper
-- token cannot replay its copy action. RLS is forced, matching every other
-- tenant-local table (0062 / 0086).
--
-- RETENTION.
--
-- Rows are small and bounded by client behaviour; `created_at` is indexed so
-- an operator can prune old claims. Nothing here is money: deleting a claim
-- only means a very old retry would be treated as a fresh action.
--
-- ROLLBACK (manual, owner only):
--   DROP TABLE IF EXISTS public.tenant_module_control_idempotency;

CREATE TABLE IF NOT EXISTS public.tenant_module_control_idempotency (
    organization_id     uuid        NOT NULL
        REFERENCES public.organizations(id) ON DELETE RESTRICT,
    -- Same free-text module vocabulary as tenant_module_controls (0036).
    module              text        NOT NULL CHECK (module <> ''),
    -- Caller-supplied token. Bounded and non-empty; the HTTP layer also
    -- refuses whitespace and control characters.
    token               text        NOT NULL
        CHECK (length(token) BETWEEN 1 AND 128),
    -- Digest of the ACTION (kind + reason), so reusing a token for a
    -- different action is refused instead of replaying the wrong result.
    request_fingerprint text        NOT NULL CHECK (length(request_fingerprint) > 0),
    -- The recorded `control_result`. NULL while the action is in flight.
    outcome             jsonb,
    created_at          timestamptz NOT NULL DEFAULT now(),
    completed_at        timestamptz,
    PRIMARY KEY (organization_id, module, token),
    -- A completed claim must carry its completion time, and an in-flight
    -- claim must not pretend to be finished.
    CHECK ((outcome IS NULL) = (completed_at IS NULL))
);

CREATE INDEX IF NOT EXISTS tenant_module_control_idempotency_created_idx
    ON public.tenant_module_control_idempotency (created_at);

ALTER TABLE public.tenant_module_control_idempotency ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.tenant_module_control_idempotency FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.tenant_module_control_idempotency;
CREATE POLICY tenant_org_isolation ON public.tenant_module_control_idempotency
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
GRANT SELECT, INSERT, UPDATE ON public.tenant_module_control_idempotency TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.tenant_module_control_idempotency TO bot_system;

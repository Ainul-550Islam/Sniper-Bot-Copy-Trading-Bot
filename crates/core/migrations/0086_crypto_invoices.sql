-- 0086_crypto_invoices.sql — on-chain (crypto) settlement for SaaS invoices.
--
-- Two parts, both forward-only:
--
-- 1. Widen the billing provider vocabulary with 'crypto'. Every provider
--    column added by 0017/0019 carried CHECK (provider IN
--    ('manual','stripe','paddle')); without this ALTER a crypto checkout
--    would be rejected by the database, not by a typed adapter error. The
--    constraint is located by its single-column key (the `provider`
--    attribute), so a renamed or already-widened constraint is handled
--    without guessing its name.
--
-- 2. NEW `crypto_invoices`: the chain-side settlement of one invoice.
--    The fiat invoice (`invoices`) keeps the plan price in cents; this row
--    holds what must actually arrive on chain, in INTEGER RAW units:
--
--      amount_raw            — exact expected transfer, in base units
--      amount_received_raw   — what was observed, never assumed
--      rate_micros           — quote units per whole asset, FROZEN at
--                              creation, with its source; a later price
--                              move cannot restate what was invoiced
--      reference             — the memo/reference the payer must include,
--                              unique per organization AND globally, so one
--                              payment can never be claimed twice
--
--    A payment is credited only at `required_confirmations`; `detected` is
--    NOT `confirmed`. `tx_signature` is globally unique when present: the
--    same chain transaction cannot settle two invoices.
--
--    Only layouts/endpoints that the adapter has verified may be enabled;
--    an unverified chain/asset pair is refused by the CHECK vocabulary
--    rather than being guessed at runtime.
--
-- ROLLBACK (manual, owner only):
--   DROP TABLE IF EXISTS public.crypto_invoices;
--   (provider CHECKs would need narrowing back to manual/stripe/paddle,
--    which is only safe once no crypto rows exist.)

DO $$
DECLARE
    t text;
    c record;
    provider_attnum smallint;
BEGIN
    FOREACH t IN ARRAY ARRAY[
        'subscriptions','payment_customers','checkout_sessions',
        'payment_transactions','invoices','provider_events'
    ] LOOP
        SELECT a.attnum INTO provider_attnum
          FROM pg_attribute a
          JOIN pg_class r ON r.oid = a.attrelid
          JOIN pg_namespace n ON n.oid = r.relnamespace
         WHERE n.nspname = 'public' AND r.relname = t
           AND a.attname = 'provider' AND NOT a.attisdropped;
        IF provider_attnum IS NULL THEN
            CONTINUE;
        END IF;
        FOR c IN
            SELECT con.conname
              FROM pg_constraint con
              JOIN pg_class r ON r.oid = con.conrelid
              JOIN pg_namespace n ON n.oid = r.relnamespace
             WHERE n.nspname = 'public' AND r.relname = t
               AND con.contype = 'c'
               AND con.conkey = ARRAY[provider_attnum]
        LOOP
            EXECUTE format('ALTER TABLE public.%I DROP CONSTRAINT %I', t, c.conname);
        END LOOP;
        EXECUTE format(
            'ALTER TABLE public.%I ADD CONSTRAINT %I CHECK (provider IN (''manual'',''stripe'',''paddle'',''crypto''))',
            t, t || '_provider_check'
        );
    END LOOP;
END $$;

CREATE TABLE IF NOT EXISTS public.crypto_invoices (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES public.organizations(id) ON DELETE RESTRICT,
    invoice_id uuid REFERENCES public.invoices(id) ON DELETE SET NULL,
    checkout_session_id uuid REFERENCES public.checkout_sessions(id) ON DELETE SET NULL,
    chain text NOT NULL CHECK (chain IN ('solana')),
    asset text NOT NULL CHECK (asset IN ('SOL','USDC')),
    asset_mint text NOT NULL CHECK (length(btrim(asset_mint)) > 0),
    decimals integer NOT NULL CHECK (decimals BETWEEN 0 AND 18),
    pay_to text NOT NULL CHECK (length(btrim(pay_to)) > 0),
    amount_raw bigint NOT NULL CHECK (amount_raw > 0),
    amount_received_raw bigint NOT NULL DEFAULT 0 CHECK (amount_received_raw >= 0),
    reference text NOT NULL UNIQUE CHECK (length(btrim(reference)) > 0),
    status text NOT NULL DEFAULT 'awaiting_payment'
        CHECK (status IN ('awaiting_payment','detected','confirmed','underpaid','overpaid','expired','canceled')),
    required_confirmations integer NOT NULL DEFAULT 1 CHECK (required_confirmations >= 1),
    observed_confirmations integer NOT NULL DEFAULT 0 CHECK (observed_confirmations >= 0),
    tx_signature text,
    rate_micros bigint CHECK (rate_micros IS NULL OR rate_micros > 0),
    rate_source text,
    expires_at timestamptz NOT NULL,
    detected_at timestamptz,
    confirmed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, reference),
    -- A confirmed row must name the chain transaction that settled it and
    -- must have reached the required depth. No confirmation by assumption.
    CHECK (status <> 'confirmed' OR (
        tx_signature IS NOT NULL
        AND confirmed_at IS NOT NULL
        AND observed_confirmations >= required_confirmations
        AND amount_received_raw >= amount_raw
    )),
    -- A quoted rate must always carry its provenance.
    CHECK (rate_micros IS NULL OR (rate_source IS NOT NULL AND length(btrim(rate_source)) > 0))
);

CREATE UNIQUE INDEX IF NOT EXISTS crypto_invoices_tx_signature_key
    ON public.crypto_invoices (tx_signature) WHERE tx_signature IS NOT NULL;
CREATE INDEX IF NOT EXISTS crypto_invoices_org_status_idx
    ON public.crypto_invoices (organization_id, status, created_at);
CREATE INDEX IF NOT EXISTS crypto_invoices_expiry_idx
    ON public.crypto_invoices (expires_at) WHERE status IN ('awaiting_payment','detected');
CREATE INDEX IF NOT EXISTS crypto_invoices_invoice_idx
    ON public.crypto_invoices (invoice_id) WHERE invoice_id IS NOT NULL;

ALTER TABLE public.crypto_invoices ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.crypto_invoices FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_org_isolation ON public.crypto_invoices;
CREATE POLICY tenant_org_isolation ON public.crypto_invoices
    USING (organization_id = app.current_org_id())
    WITH CHECK (organization_id = app.current_org_id());
REVOKE DELETE ON public.crypto_invoices FROM bot_app;
GRANT SELECT, INSERT, UPDATE ON public.crypto_invoices TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.crypto_invoices TO bot_system;

-- 0087_feed_retry_queue.sql — durable retry queue for feed signatures.
--
-- The gap this closes: the Geyser post-outage backfill is one-shot. A
-- signature whose fetch/decode failed during that single pass was logged and
-- LOST — nothing re-attempted it. This queue makes the retry durable: a
-- failed signature is parked here with its slot/block_time (everything needed
-- to re-fetch and re-emit it), claimed with backoff, and deleted only after
-- the event pipeline accepted it.
--
-- Deployment-wide on purpose: feeds are a deployment concern, not a tenant
-- one (same reasoning as the HA cursor tables). `scope` is the tracked wallet
-- address for copy feeds. No organization column, no tenant RLS.
--
-- Claim semantics: a claim INCREMENTS attempts and pushes next_retry_at
-- forward atomically (FOR UPDATE SKIP LOCKED), so two replicas never process
-- the same item concurrently and a crash mid-retry simply leaves the item
-- due again after its backoff. Items at max_attempts stop being claimed but
-- are NOT deleted — an operator can inspect what never landed.
--
-- ROLLBACK (manual, owner only): DROP TABLE IF EXISTS public.feed_retry_queue;

CREATE TABLE IF NOT EXISTS public.feed_retry_queue (
    feed text NOT NULL CHECK (length(btrim(feed)) > 0),
    scope text NOT NULL CHECK (length(btrim(scope)) > 0),
    signature text NOT NULL CHECK (length(btrim(signature)) > 0),
    slot bigint NOT NULL CHECK (slot >= 0),
    block_time bigint,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_retry_at timestamptz NOT NULL DEFAULT now(),
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (feed, scope, signature)
);

CREATE INDEX IF NOT EXISTS feed_retry_due_idx
    ON public.feed_retry_queue (feed, next_retry_at);

GRANT SELECT, INSERT, UPDATE, DELETE ON public.feed_retry_queue TO bot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.feed_retry_queue TO bot_system;

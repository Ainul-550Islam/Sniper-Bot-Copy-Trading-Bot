-- 0089_offsetting_mismatch_kind.sql — widen the accounting finding kind set.
--
-- WHY THIS MIGRATION EXISTS (A028).
--
-- 0015 created `accounting_recon_findings.kind` with a CHECK listing eight
-- kinds. The reconciliation engine compares quantities per AGGREGATE scope
-- (wallet + strategy + quote asset), so two module positions inside ONE scope
-- whose errors are equal and opposite leave the scope total unchanged: one
-- position over-stated by 50, another under-stated by 50, total 200 on both
-- sides. `quantity_mismatch` stays silent and NOTHING was journaled while both
-- positions were wrong. Netting is not agreement.
--
-- The engine now reports each offending position as `offsetting_mismatch`.
-- Without this migration the INSERT would be rejected by the 0015 CHECK, the
-- ledger would count a journal error, and the finding would exist only in one
-- replica's RAM — exactly the failure mode the finding is meant to surface.
--
-- ADDITIVE AND RESTART-SAFE.
--
-- Only the CHECK is widened; no row is rewritten, no column changes type, and
-- every previously valid kind stays valid, so an older replica can keep
-- writing while this runs. The existing constraint is discovered by column
-- (attnum) rather than by name, following the 0086 precedent, because 0015
-- declared it inline and Postgres chose the name.
--
-- ROLLBACK (manual, owner only): re-add the eight-kind CHECK. That is only
-- safe once no `offsetting_mismatch` rows exist, so it is deliberately not
-- automated here.

DO $$
DECLARE
    kind_attnum smallint;
    c record;
BEGIN
    SELECT a.attnum INTO kind_attnum
      FROM pg_attribute a
      JOIN pg_class r ON r.oid = a.attrelid
      JOIN pg_namespace n ON n.oid = r.relnamespace
     WHERE n.nspname = 'public'
       AND r.relname = 'accounting_recon_findings'
       AND a.attname = 'kind'
       AND NOT a.attisdropped;
    IF kind_attnum IS NULL THEN
        RAISE EXCEPTION 'accounting_recon_findings.kind is missing (0015 not applied?)';
    END IF;
    FOR c IN
        SELECT con.conname
          FROM pg_constraint con
          JOIN pg_class r ON r.oid = con.conrelid
          JOIN pg_namespace n ON n.oid = r.relnamespace
         WHERE n.nspname = 'public'
           AND r.relname = 'accounting_recon_findings'
           AND con.contype = 'c'
           AND con.conkey = ARRAY[kind_attnum]
    LOOP
        EXECUTE format(
            'ALTER TABLE public.accounting_recon_findings DROP CONSTRAINT %I',
            c.conname
        );
    END LOOP;
    EXECUTE 'ALTER TABLE public.accounting_recon_findings '
            'ADD CONSTRAINT accounting_recon_findings_kind_check CHECK (kind IN ('
            '''missing_ledger_entry'', ''duplicate_ledger_entry'', '
            '''position_mismatch'', ''quantity_mismatch'', ''fee_mismatch'', '
            '''pnl_mismatch'', ''orphan_accounting_event'', '
            '''unresolved_financial_event'', ''offsetting_mismatch''))';
END $$;

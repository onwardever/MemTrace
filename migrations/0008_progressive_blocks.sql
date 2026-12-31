-- Migration 0008: progressive context blocks — label/scope lookup index and
-- security-definer delete for context blocks (memory:erase gated).
-- context_blocks has SELECT/INSERT/UPDATE grants for memtrace_app but no DELETE grant.
-- Label index is intentionally non-unique: console API upserts by block_id and legacy
-- rows may share a label; MCP block writers serialize via pg_advisory_xact_lock.

BEGIN;

CREATE INDEX IF NOT EXISTS context_blocks_label_scope_idx
  ON public.context_blocks (tenant_id, space_id, label, scope, session_id);

CREATE OR REPLACE FUNCTION public.memtrace_delete_context_block(p_space_id uuid, p_block_id uuid)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
  v_tenant uuid := memtrace_ticket_tenant();
  v_principal text := memtrace_ticket_principal();
BEGIN
  IF v_tenant IS NULL OR v_principal IS NULL THEN
    RAISE EXCEPTION 'valid authz ticket required' USING ERRCODE = '42501';
  END IF;
  IF NOT EXISTS (
    SELECT 1 FROM space_grants g
    WHERE g.tenant_id = v_tenant AND g.space_id = p_space_id
      AND g.principal_id = v_principal AND g.scope_name = 'memory:erase'
  ) THEN
    RAISE EXCEPTION 'memory:erase grant required' USING ERRCODE = '42501';
  END IF;
  DELETE FROM public.context_blocks cb
    WHERE cb.tenant_id = v_tenant AND cb.space_id = p_space_id AND cb.block_id = p_block_id;
  RETURN FOUND;
END;
$$;

REVOKE ALL ON FUNCTION public.memtrace_delete_context_block(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_delete_context_block(uuid, uuid) TO memtrace_app;

COMMIT;

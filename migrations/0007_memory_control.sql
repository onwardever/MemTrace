-- Migration 0007: lineage-aware erasure closure and memory-control visibility guards.
-- Pure SQL; executes in a single transaction inside the migration runner.

BEGIN;

-- 1. Assertions whose supporting evidence episodes are ALL globally erased must never be
--    returned on any branch or watermark (privacy erase is cross-branch global).
--    Revisions with zero `supports` links (e.g. user-direct facts) are unaffected.
CREATE OR REPLACE FUNCTION memtrace_visible_assertions(
  p_space_id uuid,
  p_branch_id uuid,
  p_local_seq bigint,
  p_valid_at timestamptz,
  p_include_disputed boolean DEFAULT false
)
RETURNS TABLE (
  out_assertion_id uuid,
  out_revision_id uuid,
  out_predicate_id text,
  out_object_entity_id uuid,
  out_object_value jsonb,
  out_valid_during tstzrange,
  out_state text,
  out_origin_branch uuid
)
LANGUAGE sql
STABLE
SECURITY INVOKER
SET search_path = pg_catalog, public
AS $$
  WITH t AS (
    SELECT memtrace_ticket_tenant() AS tenant_id
  ),
  candidates AS (
    SELECT DISTINCT ON (e.assertion_id)
      e.assertion_id,
      e.revision_id,
      e.state,
      e.branch_id AS origin_branch
    FROM branch_lineage l
    JOIN branch_assertion_events e
      ON e.tenant_id = l.tenant_id
     AND e.space_id = l.space_id
     AND e.branch_id = l.ancestor_branch_id
    CROSS JOIN t
    WHERE l.tenant_id = t.tenant_id
      AND l.space_id = p_space_id
      AND l.branch_id = p_branch_id
      AND e.event_seq <= CASE WHEN l.depth = 0 THEN p_local_seq ELSE l.ancestor_asof_local_seq END
    ORDER BY e.assertion_id, l.depth ASC, e.event_seq DESC
  )
  SELECT c.assertion_id, r.revision_id, r.predicate_id, r.object_entity_id,
         r.object_value, r.valid_during, c.state, c.origin_branch
  FROM candidates c
  CROSS JOIN t
  JOIN assertion_revisions r
    ON r.tenant_id = t.tenant_id
   AND r.space_id = p_space_id
   AND r.revision_id = c.revision_id
  WHERE c.revision_id IS NOT NULL
    AND (
      c.state IN ('active', 'corroborated', 'contested')
      OR (p_include_disputed AND c.state = 'disputed')
    )
    AND r.valid_during @> p_valid_at
    AND (
      NOT EXISTS (
        SELECT 1 FROM evidence_links el0
        WHERE el0.tenant_id = r.tenant_id AND el0.space_id = r.space_id
          AND el0.revision_id = r.revision_id AND el0.role = 'supports'
      )
      OR EXISTS (
        SELECT 1
        FROM evidence_links el
        JOIN episodes ep
          ON ep.tenant_id = el.tenant_id AND ep.space_id = el.space_id AND ep.episode_id = el.episode_id
        WHERE el.tenant_id = r.tenant_id AND el.space_id = r.space_id
          AND el.revision_id = r.revision_id AND el.role = 'supports'
          AND ep.erased_at IS NULL
      )
    );
$$;

REVOKE ALL ON FUNCTION public.memtrace_visible_assertions(uuid, uuid, bigint, timestamptz, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_visible_assertions(uuid, uuid, bigint, timestamptz, boolean) TO memtrace_app;

-- 2. Atomic episode tombstone + search_documents + embeddings cleanup in one SECURITY DEFINER call.
CREATE OR REPLACE FUNCTION memtrace_erase_episode(p_space_id uuid, p_episode_id uuid)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
  v_tenant uuid := memtrace_ticket_tenant();
  v_principal text := memtrace_ticket_principal();
  v_hold boolean;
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
  SELECT legal_hold INTO v_hold FROM episodes
    WHERE tenant_id = v_tenant AND space_id = p_space_id AND episode_id = p_episode_id
    FOR UPDATE;
  IF NOT FOUND THEN
    RETURN false;
  END IF;
  IF v_hold THEN
    RAISE EXCEPTION 'legal_hold prevents erasure' USING ERRCODE = '55000';
  END IF;
  UPDATE episodes
    SET erased_at = clock_timestamp(),
        content = NULL,
        blob_sha256 = NULL,
        blob_bytes = NULL,
        content_sha256 = NULL,
        search_body = ''
    WHERE tenant_id = v_tenant AND space_id = p_space_id AND episode_id = p_episode_id
      AND erased_at IS NULL;
  DELETE FROM search_documents sd
    WHERE sd.tenant_id = v_tenant AND sd.space_id = p_space_id
      AND sd.item_kind = 'episode' AND sd.item_id = p_episode_id;
  DELETE FROM public.embeddings_mp_default e
    WHERE e.tenant_id = v_tenant AND e.space_id = p_space_id
      AND e.source_item_id = p_episode_id;
  RETURN true;
END;
$$;

REVOKE ALL ON FUNCTION public.memtrace_erase_episode(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_erase_episode(uuid, uuid) TO memtrace_app;

-- 3. Atomic index/vector purge for revisions whose entire support evidence base was erased.
--    Runs inside the caller's transaction under memtrace_app via SECURITY DEFINER with explicit
--    tenant predicates (search_documents has no direct DELETE grant to memtrace_app).
CREATE OR REPLACE FUNCTION public.memtrace_purge_revision_index(p_space_id uuid, p_revision_ids uuid[])
RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
  v_tenant uuid := memtrace_ticket_tenant();
  v_principal text := memtrace_ticket_principal();
  v_sd bigint := 0;
  v_emb bigint := 0;
BEGIN
  IF v_tenant IS NULL OR v_principal IS NULL THEN
    RAISE EXCEPTION 'valid authz ticket required' USING ERRCODE = '42501';
  END IF;
  IF NOT EXISTS (
    SELECT 1 FROM space_grants g
    WHERE g.tenant_id = v_tenant AND g.space_id = p_space_id
      AND g.principal_id = v_principal AND g.scope_name IN ('memory:erase', 'memory:write')
  ) THEN
    RAISE EXCEPTION 'memory:erase or memory:write grant required' USING ERRCODE = '42501';
  END IF;
  IF p_revision_ids IS NULL OR cardinality(p_revision_ids) = 0 THEN
    RETURN jsonb_build_object('search_deleted', 0, 'embeddings_deleted', 0);
  END IF;
  DELETE FROM public.search_documents sd
    WHERE sd.tenant_id = v_tenant AND sd.space_id = p_space_id
      AND sd.item_kind = 'assertion_revision' AND sd.item_id = ANY(p_revision_ids);
  GET DIAGNOSTICS v_sd = ROW_COUNT;
  DELETE FROM public.embeddings_mp_default e
    WHERE e.tenant_id = v_tenant AND e.space_id = p_space_id
      AND e.source_item_id = ANY(p_revision_ids);
  GET DIAGNOSTICS v_emb = ROW_COUNT;
  RETURN jsonb_build_object('search_deleted', v_sd, 'embeddings_deleted', v_emb);
END;
$$;

REVOKE ALL ON FUNCTION public.memtrace_purge_revision_index(uuid, uuid[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_purge_revision_index(uuid, uuid[]) TO memtrace_app;

COMMIT;

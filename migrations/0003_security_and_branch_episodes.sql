-- 0003: idempotent security hardening, vector UPSERT grants and branch-scoped episodic visibility.
-- Appended for databases that already applied earlier 0002 revisions; all statements are idempotent.
BEGIN;

-- Security hardening: explicit RLS + REVOKE on runtime/infra tables and hash partitions.
DO $$
DECLARE
  pt text;
BEGIN
  FOREACH pt IN ARRAY ARRAY['embeddings_mp_default_p0','embeddings_mp_default_p1','embeddings_mp_default_p2','embeddings_mp_default_p3'] LOOP
    EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', pt);
    EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', pt);
    EXECUTE format('DROP POLICY IF EXISTS p_tenant_ticket ON public.%I', pt);
    EXECUTE format('CREATE POLICY p_tenant_ticket ON public.%I FOR ALL TO memtrace_app USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant())', pt);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON public.%I TO memtrace_app', pt);
  END LOOP;
END
$$;

REVOKE ALL ON public.api_keys FROM PUBLIC, memtrace_app;
ALTER TABLE public.api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.api_keys FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_api_keys_deny_app ON public.api_keys;
CREATE POLICY p_api_keys_deny_app ON public.api_keys FOR ALL TO memtrace_app USING (false) WITH CHECK (false);

REVOKE ALL ON public.shard_groups FROM PUBLIC, memtrace_app;
ALTER TABLE public.shard_groups ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.shard_groups FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_shard_groups_deny_app ON public.shard_groups;
CREATE POLICY p_shard_groups_deny_app ON public.shard_groups FOR ALL TO memtrace_app USING (false) WITH CHECK (false);

DO $$
BEGIN
  IF to_regclass('public._memtrace_migrations') IS NOT NULL THEN
    EXECUTE 'REVOKE ALL ON public._memtrace_migrations FROM PUBLIC, memtrace_app';
    EXECUTE 'ALTER TABLE public._memtrace_migrations ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE public._memtrace_migrations FORCE ROW LEVEL SECURITY';
    EXECUTE 'DROP POLICY IF EXISTS p_migrations_deny_app ON public._memtrace_migrations';
    EXECUTE 'CREATE POLICY p_migrations_deny_app ON public._memtrace_migrations FOR ALL TO memtrace_app USING (false) WITH CHECK (false)';
  END IF;
END
$$;

GRANT UPDATE (result, commit_id) ON public.idempotency_keys TO memtrace_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON public.embeddings_mp_default TO memtrace_app;

-- Branch-scoped episodic visibility: episodes recorded on a specific branch at a specific local_seq.
CREATE TABLE IF NOT EXISTS public.branch_episodes (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  branch_id uuid NOT NULL,
  episode_id uuid NOT NULL,
  local_seq bigint NOT NULL CHECK (local_seq >= 1),
  PRIMARY KEY (tenant_id, space_id, branch_id, episode_id),
  FOREIGN KEY (tenant_id, space_id, branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  FOREIGN KEY (tenant_id, space_id, episode_id) REFERENCES episodes (tenant_id, space_id, episode_id)
);
ALTER TABLE public.branch_episodes ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.branch_episodes FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_tenant_ticket ON public.branch_episodes;
CREATE POLICY p_tenant_ticket ON public.branch_episodes FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant());
GRANT SELECT, INSERT ON public.branch_episodes TO memtrace_app;
CREATE INDEX IF NOT EXISTS idx_branch_episodes_ep ON public.branch_episodes (tenant_id, space_id, episode_id);

CREATE OR REPLACE FUNCTION public.memtrace_visible_episode_ids(
  p_space_id uuid, p_branch_id uuid, p_local_seq bigint
)
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY INVOKER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT be.episode_id
  FROM branch_lineage l
  JOIN branch_episodes be
    ON be.tenant_id = l.tenant_id AND be.space_id = l.space_id AND be.branch_id = l.ancestor_branch_id
  JOIN episodes e
    ON e.tenant_id = be.tenant_id AND e.space_id = be.space_id AND e.episode_id = be.episode_id
  WHERE l.tenant_id = memtrace_ticket_tenant()
    AND l.space_id = p_space_id
    AND l.branch_id = p_branch_id
    AND be.local_seq <= CASE WHEN l.depth = 0 THEN p_local_seq ELSE l.ancestor_asof_local_seq END
    AND e.erased_at IS NULL
$$;
REVOKE ALL ON FUNCTION public.memtrace_visible_episode_ids(uuid, uuid, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_visible_episode_ids(uuid, uuid, bigint) TO memtrace_app;

-- Backfill branch_episodes for episodes already present on upgraded databases.
INSERT INTO public.branch_episodes (tenant_id, space_id, branch_id, episode_id, local_seq)
SELECT e.tenant_id, e.space_id, COALESCE(c.branch_id, s.default_branch_id), e.episode_id, GREATEST(COALESCE(c.local_seq, 1), 1)
FROM episodes e
JOIN spaces s ON s.tenant_id = e.tenant_id AND s.space_id = e.space_id
LEFT JOIN LATERAL (
  SELECT cl.branch_id, sc.local_seq FROM change_log cl
  JOIN space_commits sc ON sc.tenant_id=cl.tenant_id AND sc.commit_id=cl.commit_id
  WHERE cl.tenant_id=e.tenant_id AND cl.space_id=e.space_id
    AND cl.payload_ref->>'episode_id' = e.episode_id::text
  ORDER BY cl.space_seq ASC LIMIT 1
) c ON true
ON CONFLICT (tenant_id, space_id, branch_id, episode_id) DO NOTHING;

COMMIT;

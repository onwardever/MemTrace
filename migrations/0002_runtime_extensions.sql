-- Migration 0002: runtime governance, proposal, profile, inference-cache, API-key and shard-control tables.
-- Pure SQL; executes in a single transaction after 0001_initial_draft.sql.

BEGIN;

CREATE TABLE IF NOT EXISTS proposals (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  kind text NOT NULL,
  status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected', 'applied', 'expired')),
  target_branch_id uuid,
  base_commit_id uuid,
  payload jsonb NOT NULL DEFAULT '{}'::jsonb,
  diff jsonb NOT NULL DEFAULT '{}'::jsonb,
  created_by text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  resolved_at timestamptz,
  PRIMARY KEY (tenant_id, space_id, proposal_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE IF NOT EXISTS profile_pages (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  profile_id uuid NOT NULL,
  subject_key text NOT NULL,
  branch_id uuid NOT NULL,
  content_json jsonb NOT NULL DEFAULT '{}'::jsonb,
  evidence_revision_ids uuid[] NOT NULL DEFAULT '{}',
  covered_local_seq bigint NOT NULL DEFAULT 0,
  version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, profile_id),
  UNIQUE (tenant_id, space_id, subject_key, branch_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE IF NOT EXISTS inference_cache (
  tenant_id uuid NOT NULL,
  cache_key text NOT NULL,
  ciphertext bytea NOT NULL,
  nonce bytea NOT NULL,
  model_snapshot text NOT NULL,
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, cache_key)
);

CREATE TABLE IF NOT EXISTS retrieval_traces (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  pack_id uuid NOT NULL,
  trace jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, pack_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE IF NOT EXISTS api_keys (
  tenant_id uuid NOT NULL,
  key_id uuid NOT NULL,
  key_hash text NOT NULL UNIQUE,
  principal_id text NOT NULL,
  scopes text[] NOT NULL DEFAULT '{}',
  space_ids uuid[],
  expires_at timestamptz NOT NULL,
  revoked_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, key_id)
);

CREATE TABLE IF NOT EXISTS shard_groups (
  group_id integer PRIMARY KEY,
  rw_host text NOT NULL,
  rw_port integer NOT NULL CHECK (rw_port > 0 AND rw_port <= 65535),
  ro_host text NOT NULL,
  ro_port integer NOT NULL CHECK (ro_port > 0 AND ro_port <= 65535),
  az text NOT NULL DEFAULT 'az-1',
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'draining', 'offline')),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE TABLE IF NOT EXISTS shard_map (
  tenant_id uuid NOT NULL,
  placement_shard_group integer NOT NULL,
  shard_group_id integer NOT NULL REFERENCES shard_groups (group_id),
  write_epoch bigint NOT NULL CHECK (write_epoch > 0),
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'migrating', 'offline')),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, placement_shard_group)
);

DO $$
DECLARE
  t text;
  mutable_tables text[] := ARRAY['proposals', 'profile_pages', 'shard_map'];
  append_tables text[] := ARRAY['inference_cache', 'retrieval_traces'];
BEGIN
  FOREACH t IN ARRAY mutable_tables LOOP
    EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY p_tenant_ticket ON public.%I FOR ALL TO memtrace_app USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant())',
      t
    );
    EXECUTE format('GRANT SELECT, INSERT, UPDATE ON public.%I TO memtrace_app', t);
  END LOOP;

  FOREACH t IN ARRAY append_tables LOOP
    EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY p_tenant_ticket ON public.%I FOR ALL TO memtrace_app USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant())',
      t
    );
    EXECUTE format('GRANT SELECT, INSERT ON public.%I TO memtrace_app', t);
  END LOOP;
END
$$;

ALTER TABLE public.api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.api_keys FORCE ROW LEVEL SECURITY;
ALTER TABLE public.shard_groups ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.shard_groups FORCE ROW LEVEL SECURITY;
REVOKE ALL ON public.api_keys FROM PUBLIC;
REVOKE ALL ON public.shard_groups FROM PUBLIC;
REVOKE ALL ON public.api_keys FROM memtrace_app;
REVOKE ALL ON public.shard_groups FROM memtrace_app;

CREATE OR REPLACE FUNCTION public.memtrace_append_audit(
  p_action text,
  p_space_id uuid,
  p_target_type text,
  p_target_id text,
  p_decision text,
  p_request_hash text
)
RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, memtrace_private
SET row_security = off
AS $$
DECLARE
  v_tenant uuid := memtrace_ticket_tenant();
  v_principal text := memtrace_ticket_principal();
  v_prev text;
  v_key bytea;
  v_mac text;
  v_seq bigint;
BEGIN
  IF v_tenant IS NULL OR v_principal IS NULL THEN
    RAISE EXCEPTION 'valid authz ticket required' USING ERRCODE = '42501';
  END IF;
  PERFORM pg_advisory_xact_lock(hashtextextended('memtrace-audit-' || v_tenant::text, 0));
  SELECT a.mac INTO v_prev FROM public.audit_log a WHERE a.tenant_id = v_tenant ORDER BY a.audit_seq DESC LIMIT 1;
  v_prev := COALESCE(v_prev, 'genesis');
  SELECT ks.hmac_key INTO v_key FROM memtrace_private.key_store ks WHERE ks.id = 1;
  v_mac := encode(public.hmac(
    (v_prev || '|' || v_tenant::text || '|' || v_principal || '|' || p_action || '|' ||
     COALESCE(p_space_id::text, '') || '|' || p_target_type || '|' || p_target_id || '|' ||
     p_decision || '|' || p_request_hash)::bytea,
    v_key, 'sha256'), 'hex');
  INSERT INTO public.audit_log (
    tenant_id, actor_principal_id, action, space_id, target_type, target_id, decision, request_hash, prev_mac, mac
  ) VALUES (
    v_tenant, v_principal, p_action, p_space_id, p_target_type, p_target_id, p_decision, p_request_hash, v_prev, v_mac
  )
  RETURNING audit_seq INTO v_seq;
  RETURN v_seq;
END;
$$;

REVOKE ALL ON FUNCTION public.memtrace_append_audit(text, uuid, text, text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.memtrace_append_audit(text, uuid, text, text, text, text) TO memtrace_app;

ALTER TABLE public.branches ADD COLUMN IF NOT EXISTS owner_principal_id text;

ALTER TABLE public.assertion_revisions ADD COLUMN IF NOT EXISTS trust_tier text NOT NULL DEFAULT 'trusted_first_party';
ALTER TABLE public.assertion_revisions ADD COLUMN IF NOT EXISTS source_kind text;
ALTER TABLE public.assertion_revisions ADD COLUMN IF NOT EXISTS assertion_statement text NOT NULL DEFAULT '';

ALTER TABLE public.embeddings_mp_default ADD COLUMN IF NOT EXISTS source_item_id uuid;
ALTER TABLE public.embeddings_mp_default ADD COLUMN IF NOT EXISTS source_item_kind text;

CREATE TABLE IF NOT EXISTS observations (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  observation_id uuid NOT NULL,
  version_seq integer NOT NULL DEFAULT 1 CHECK (version_seq >= 1),
  revision_id uuid NOT NULL,
  statement text NOT NULL,
  supporting_revision_ids uuid[] NOT NULL DEFAULT '{}',
  contradicting_revision_ids uuid[] NOT NULL DEFAULT '{}',
  root_episode_ids uuid[] NOT NULL DEFAULT '{}',
  root_proof_count integer NOT NULL DEFAULT 0 CHECK (root_proof_count >= 0),
  confidence double precision NOT NULL DEFAULT 0.5 CHECK (confidence >= 0 AND confidence <= 1),
  valid_from timestamptz NOT NULL,
  valid_to timestamptz,
  status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'weakened', 'disputed', 'superseded')),
  covered_commit_id uuid NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, observation_id, version_seq),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

ALTER TABLE public.observations ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.observations FORCE ROW LEVEL SECURITY;
CREATE POLICY p_tenant_ticket ON public.observations FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant());
GRANT SELECT, INSERT ON public.observations TO memtrace_app;

ALTER TABLE public.mount_profiles ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.mount_profiles FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_mount_profile_read ON public.mount_profiles;
CREATE POLICY p_mount_profile_read ON public.mount_profiles FOR SELECT TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant());
DROP POLICY IF EXISTS p_mount_profile_insert ON public.mount_profiles;
CREATE POLICY p_mount_profile_insert ON public.mount_profiles FOR INSERT TO memtrace_app
  WITH CHECK (tenant_id = memtrace_ticket_tenant() AND owner_principal_id = memtrace_ticket_principal());
DROP POLICY IF EXISTS p_mount_profile_update ON public.mount_profiles;
CREATE POLICY p_mount_profile_update ON public.mount_profiles FOR UPDATE TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant() AND owner_principal_id = memtrace_ticket_principal())
  WITH CHECK (tenant_id = memtrace_ticket_tenant() AND owner_principal_id = memtrace_ticket_principal());
GRANT SELECT, INSERT, UPDATE ON public.mount_profiles TO memtrace_app;


CREATE TABLE IF NOT EXISTS import_plans (
  tenant_id uuid NOT NULL,
  import_plan_id uuid NOT NULL,
  plan_hash text NOT NULL CHECK (plan_hash ~ '^sha256:[0-9a-f]{64}$'),
  source_package_sha256 text NOT NULL CHECK (source_package_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  target_space_id uuid,
  target_branch_id uuid,
  target_base_local_seq bigint,
  plan jsonb NOT NULL,
  status text NOT NULL DEFAULT 'planned' CHECK (status IN ('planned', 'running', 'applied', 'failed', 'expired')),
  created_by text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, import_plan_id)
);
ALTER TABLE public.import_plans ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.import_plans FORCE ROW LEVEL SECURITY;
CREATE POLICY p_tenant_ticket ON public.import_plans FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant());
GRANT SELECT, INSERT, UPDATE ON public.import_plans TO memtrace_app;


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

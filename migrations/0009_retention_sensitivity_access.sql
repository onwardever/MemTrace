-- Migration 0009: reversible entity merges audit + access reinforcement stats.
-- retention_until and sensitivity columns already exist on public.episodes (0001);
-- retrieval policy filtering is applied on candidate sets in recall_candidates.

BEGIN;

CREATE TABLE public.entity_merges (
  tenant_id uuid NOT NULL,
  merge_id uuid NOT NULL,
  space_id uuid NOT NULL,
  source_entity_id uuid NOT NULL,
  target_entity_id uuid NOT NULL,
  status text NOT NULL DEFAULT 'applied' CHECK (status IN ('proposed', 'applied', 'reverted')),
  reason text NOT NULL DEFAULT '',
  match_basis text NOT NULL DEFAULT '',
  actor_principal_id text NOT NULL,
  commit_id uuid,
  revert_commit_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, merge_id)
);

CREATE INDEX idx_entity_merges_space_status ON public.entity_merges (tenant_id, space_id, status);
CREATE INDEX idx_entity_merges_source ON public.entity_merges (tenant_id, space_id, source_entity_id);

CREATE OR REPLACE FUNCTION public.memtrace_entity_merge_guard()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'entity_merges rows cannot be deleted' USING ERRCODE = '55000';
  END IF;
  IF NOT (
    OLD.merge_id = NEW.merge_id
    AND OLD.tenant_id = NEW.tenant_id
    AND OLD.space_id = NEW.space_id
    AND OLD.source_entity_id = NEW.source_entity_id
    AND OLD.target_entity_id = NEW.target_entity_id
    AND OLD.reason = NEW.reason
    AND OLD.match_basis = NEW.match_basis
    AND OLD.created_at = NEW.created_at
    AND (
      (OLD.status = 'proposed' AND NEW.status = 'applied')
      OR (OLD.status = 'applied' AND NEW.status = 'reverted')
    )
  ) THEN
    RAISE EXCEPTION 'illegal entity_merges state transition' USING ERRCODE = '55000';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_entity_merge_guard
BEFORE UPDATE OR DELETE ON public.entity_merges
FOR EACH ROW EXECUTE FUNCTION public.memtrace_entity_merge_guard();

ALTER TABLE public.entity_merges ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.entity_merges FORCE ROW LEVEL SECURITY;
CREATE POLICY p_tenant_ticket ON public.entity_merges
  FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant())
  WITH CHECK (tenant_id = memtrace_ticket_tenant());

REVOKE ALL ON public.entity_merges FROM PUBLIC;
GRANT SELECT, INSERT, UPDATE ON public.entity_merges TO memtrace_app;

CREATE TABLE public.memory_access_stats (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  item_kind text NOT NULL CHECK (item_kind IN ('episodic', 'semantic', 'procedural')),
  item_id uuid NOT NULL,
  access_count bigint NOT NULL DEFAULT 0 CHECK (access_count >= 0),
  last_selected_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, item_kind, item_id)
);

ALTER TABLE public.memory_access_stats ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.memory_access_stats FORCE ROW LEVEL SECURITY;
CREATE POLICY p_tenant_ticket ON public.memory_access_stats
  FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant())
  WITH CHECK (tenant_id = memtrace_ticket_tenant());

REVOKE ALL ON public.memory_access_stats FROM PUBLIC;
GRANT SELECT, INSERT, UPDATE ON public.memory_access_stats TO memtrace_app;

COMMIT;

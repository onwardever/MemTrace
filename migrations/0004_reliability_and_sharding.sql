ALTER TABLE public.shard_groups ADD COLUMN IF NOT EXISTS database_name text;
ALTER TABLE public.shard_groups ADD COLUMN IF NOT EXISTS app_database_url text;

CREATE TABLE IF NOT EXISTS public.consolidation_state (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  last_space_seq bigint NOT NULL DEFAULT 0,
  last_consolidated_at timestamptz,
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

ALTER TABLE public.consolidation_state ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.consolidation_state FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_tenant_ticket ON public.consolidation_state;
CREATE POLICY p_tenant_ticket ON public.consolidation_state FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant());
GRANT SELECT, INSERT, UPDATE, DELETE ON public.consolidation_state TO memtrace_app;

CREATE TABLE IF NOT EXISTS public.transfer_blobs (
  tenant_id uuid NOT NULL,
  kind text NOT NULL CHECK (kind IN ('plan', 'export', 'blob')),
  object_key text NOT NULL,
  data bytea NOT NULL,
  byte_len bigint NOT NULL CHECK (byte_len >= 0),
  sha256 text NOT NULL,
  expires_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, kind, object_key)
);

CREATE INDEX IF NOT EXISTS idx_transfer_blobs_expires
  ON public.transfer_blobs (expires_at) WHERE expires_at IS NOT NULL;

ALTER TABLE public.transfer_blobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.transfer_blobs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_tenant_ticket ON public.transfer_blobs;
CREATE POLICY p_tenant_ticket ON public.transfer_blobs FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant());
GRANT SELECT, INSERT, UPDATE, DELETE ON public.transfer_blobs TO memtrace_app;

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_service') THEN
    CREATE ROLE memtrace_service NOLOGIN BYPASSRLS;
  END IF;
END
$$;

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_service') THEN
    GRANT memtrace_app TO memtrace_service;
    GRANT USAGE ON SCHEMA public TO memtrace_service;
    IF EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'memtrace_private') THEN
      GRANT USAGE ON SCHEMA memtrace_private TO memtrace_service;
      IF to_regclass('memtrace_private.key_store') IS NOT NULL THEN
        EXECUTE 'GRANT SELECT, INSERT, UPDATE ON memtrace_private.key_store TO memtrace_service';
      END IF;
    END IF;
    GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO memtrace_service;
    GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO memtrace_service;
    GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO memtrace_service;
  END IF;
END
$$;

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_service')
     AND EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'pg_read_all_settings') THEN
    BEGIN
      EXECUTE 'GRANT pg_read_all_settings TO memtrace_service';
    EXCEPTION WHEN insufficient_privilege OR undefined_object THEN
      NULL;
    END;
  END IF;
END
$$;

ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO memtrace_service;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO memtrace_service;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT EXECUTE ON FUNCTIONS TO memtrace_service;

DO $$
DECLARE
  cname text;
BEGIN
  FOR cname IN
    SELECT con.conname FROM pg_constraint con
    WHERE con.conrelid = 'public.mounts'::regclass AND con.contype = 'f'
      AND con.confrelid = 'public.branches'::regclass
  LOOP
    EXECUTE format('ALTER TABLE public.mounts DROP CONSTRAINT %I', cname);
  END LOOP;
END
$$;

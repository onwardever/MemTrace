-- Migration 0010: TOKI-aligned append-only adjudication receipts (keyed logging).
-- Stores input_state_hash (state CAS) and request_hash (idempotency payload binding).
-- Append-only enforced by trigger AND by grants (memtrace_app has only SELECT, INSERT).

BEGIN;

CREATE TABLE public.adjudications (
  tenant_id uuid NOT NULL,
  adjudication_id uuid NOT NULL,
  space_id uuid NOT NULL,
  adjudication_key text NOT NULL,
  kind text NOT NULL CHECK (kind IN ('auto_policy', 'conflict_resolution')),
  subject_id text NOT NULL,
  input_state_hash text NOT NULL,
  request_hash text NOT NULL,
  policy_version text NOT NULL,
  verdict jsonb NOT NULL,
  actor_principal_id text NOT NULL,
  commit_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, adjudication_id),
  UNIQUE (tenant_id, space_id, adjudication_key)
);

CREATE INDEX idx_adjudications_space_kind_time ON public.adjudications (tenant_id, space_id, kind, created_at DESC);
CREATE INDEX idx_adjudications_subject ON public.adjudications (tenant_id, space_id, subject_id);

CREATE OR REPLACE FUNCTION public.memtrace_adjudications_guard()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE EXCEPTION 'adjudications is append-only' USING ERRCODE = '55000';
END;
$$;

CREATE TRIGGER trg_adjudications_guard
BEFORE UPDATE OR DELETE ON public.adjudications
FOR EACH ROW EXECUTE FUNCTION public.memtrace_adjudications_guard();

ALTER TABLE public.adjudications ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.adjudications FORCE ROW LEVEL SECURITY;
CREATE POLICY p_tenant_ticket ON public.adjudications
  FOR ALL TO memtrace_app
  USING (tenant_id = memtrace_ticket_tenant())
  WITH CHECK (tenant_id = memtrace_ticket_tenant());

REVOKE ALL ON public.adjudications FROM PUBLIC;
GRANT SELECT, INSERT ON public.adjudications TO memtrace_app;

COMMIT;

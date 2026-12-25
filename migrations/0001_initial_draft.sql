-- MemTrace core PostgreSQL schema — REVIEW DRAFT (0001)
-- Target runtime: PostgreSQL 17/18, extension pgvector, extension pg_textsearch (preload),
-- extensions pgcrypto and btree_gist. Pure SQL (no psql meta-commands).
-- Verification status (executed during design delivery): full file executed successfully via psql
-- ON_ERROR_STOP=1 on a fresh PostgreSQL 17.10 database with pgvector 0.8.7, pg_textsearch 1.4.0,
-- pgcrypto 1.3 and btree_gist 1.7; pglast 8.9 parsed all top-level statements. Companion smoke suite
-- (37/37 behavioral checks passed). Cases covered: HMAC RLS/forgery/expiry, mount handle binding,
-- slot triggers, 4-way bitemporal/branch reads,
-- procedure activation CHECKs, audit append-only triggers, authorized crypto-content erasure,
-- atomic staging-import visibility, concurrent contiguous space_seq, SKIP LOCKED disjoint claims,
-- and real BM25/HNSW/exact-btree query plans. Production images MUST pin extension versions built
-- against the exact server minor version (mixing prebuilt PG17.12+ binaries onto PG17.10 caused
-- an undefined heap_datum_check symbol; compiling from source in the image avoids this).
--
-- Architectural invariants encoded here:
--   1. Every tenant table PK/FK carries tenant_id (and space_id where applicable).
--   2. RLS is driven by a short-lived HMAC-SHA256 ticket verified by SECURITY DEFINER functions,
--      NOT by a bare caller-writable tenant GUC. Invalid/forged/expired tickets fail closed (NULL).
--   3. Branch state is an append-only event log (branch_assertion_events). .mtrace interval segments
--      are folded from / expanded into these events deterministically.
--   4. Imported immutable revisions carry import_batch_id until referenced by branch events;
--      readers only query branch-visible revisions, so unpublished staging rows are unreachable.
--   5. space_seq for change_log is allocated by row-locking spaces, giving contiguous commit order.
--   6. Active high-risk or external_untrusted procedures are rejected by CHECK constraints unless
--      backed by explicit user approval + explicit_risk_review.

BEGIN;
SET LOCAL lock_timeout = '15s';
SET LOCAL statement_timeout = '120s';

CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS btree_gist WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pg_textsearch;

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_app') THEN
    CREATE ROLE memtrace_app NOLOGIN NOBYPASSRLS;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_migrator') THEN
    CREATE ROLE memtrace_migrator NOLOGIN BYPASSRLS;
  END IF;
END
$$;

CREATE SCHEMA IF NOT EXISTS memtrace_private;
REVOKE ALL ON SCHEMA memtrace_private FROM PUBLIC;

CREATE TABLE memtrace_private.key_store (
  id smallint PRIMARY KEY CHECK (id = 1),
  hmac_key bytea NOT NULL CHECK (octet_length(hmac_key) >= 32),
  key_version text NOT NULL DEFAULT 'v1'
);
REVOKE ALL ON TABLE memtrace_private.key_store FROM PUBLIC;

-- Ticket format: v1.<tenant_uuid_lowercase>.<principal>.<exp_epoch_seconds>.<hmac_hex>
-- MAC input: utf8("v1.<tenant_uuid_lowercase>.<principal>.<exp_epoch_seconds>")
-- principal cannot contain '.' (enforced by common.schema.json principalRef).
CREATE OR REPLACE FUNCTION memtrace_private.ticket_claims()
RETURNS jsonb
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, memtrace_private
AS $$
DECLARE
  raw text := current_setting('app.authz_ticket', true);
  parts text[];
  key_bytes bytea;
  expected_mac text;
  exp_epoch bigint;
BEGIN
  IF raw IS NULL OR raw = '' THEN
    RETURN NULL;
  END IF;
  parts := string_to_array(raw, '.');
  IF cardinality(parts) <> 5 OR parts[1] <> 'v1' THEN
    RETURN NULL;
  END IF;
  IF parts[2] !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN
    RETURN NULL;
  END IF;
  IF parts[3] !~ '^[A-Za-z][A-Za-z0-9_:-]{0,127}$' THEN
    RETURN NULL;
  END IF;
  IF parts[4] !~ '^[0-9]{1,12}$' OR parts[5] !~ '^[0-9a-f]{64}$' THEN
    RETURN NULL;
  END IF;
  exp_epoch := parts[4]::bigint;
  IF exp_epoch <= floor(extract(epoch FROM clock_timestamp()))::bigint THEN
    RETURN NULL;
  END IF;
  SELECT ks.hmac_key INTO key_bytes FROM memtrace_private.key_store ks WHERE ks.id = 1;
  IF key_bytes IS NULL THEN
    RETURN NULL;
  END IF;
  expected_mac := encode(public.hmac((parts[1] || '.' || parts[2] || '.' || parts[3] || '.' || parts[4])::bytea, key_bytes, 'sha256'), 'hex');
  IF expected_mac <> parts[5] THEN
    RETURN NULL;
  END IF;
  RETURN jsonb_build_object('tenant_id', parts[2], 'principal_id', parts[3]);
EXCEPTION WHEN OTHERS THEN
  RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION memtrace_ticket_tenant()
RETURNS uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT (memtrace_private.ticket_claims() ->> 'tenant_id')::uuid;
$$;

CREATE OR REPLACE FUNCTION memtrace_ticket_principal()
RETURNS text
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT memtrace_private.ticket_claims() ->> 'principal_id';
$$;

REVOKE ALL ON FUNCTION memtrace_private.ticket_claims() FROM PUBLIC;
REVOKE ALL ON FUNCTION memtrace_ticket_tenant() FROM PUBLIC;
REVOKE ALL ON FUNCTION memtrace_ticket_principal() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memtrace_ticket_tenant() TO memtrace_app;
GRANT EXECUTE ON FUNCTION memtrace_ticket_principal() TO memtrace_app;

-- ---------------------------------------------------------------------------
-- Core control and branch tables
-- ---------------------------------------------------------------------------

CREATE TABLE spaces (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  owner_principal_id text NOT NULL CHECK (char_length(owner_principal_id) BETWEEN 1 AND 128),
  space_kind text NOT NULL CHECK (space_kind IN (
    'user_profile', 'agent_experience', 'domain_knowledge',
    'project_context', 'skill_library', 'shared_brain'
  )),
  placement_shard_group integer NOT NULL DEFAULT 0 CHECK (placement_shard_group >= 0),
  write_epoch bigint NOT NULL DEFAULT 1 CHECK (write_epoch > 0),
  region_epoch bigint NOT NULL DEFAULT 1 CHECK (region_epoch > 0),
  acl_epoch bigint NOT NULL DEFAULT 1 CHECK (acl_epoch > 0),
  change_seq bigint NOT NULL DEFAULT 0 CHECK (change_seq >= 0),
  default_branch_id uuid,
  ontology_version text NOT NULL DEFAULT '1',
  policy_version text NOT NULL DEFAULT '1',
  policy_config jsonb NOT NULL DEFAULT '{}'::jsonb,
  kek_ref text,
  last_commit_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id)
);

CREATE TABLE space_routing (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  write_epoch bigint NOT NULL CHECK (write_epoch > 0),
  state text NOT NULL CHECK (state IN ('active', 'migrating', 'read_only')),
  region_epoch bigint NOT NULL CHECK (region_epoch > 0),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE branches (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  branch_id uuid NOT NULL,
  name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
  parent_branch_id uuid,
  fork_parent_local_seq bigint,
  fork_parent_tx_at timestamptz,
  head_local_seq bigint NOT NULL DEFAULT 0 CHECK (head_local_seq >= 0),
  last_commit_at timestamptz,
  head_commit_id uuid,
  status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'archived', 'merged')),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, branch_id),
  UNIQUE (tenant_id, space_id, name),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id, parent_branch_id)
    REFERENCES branches (tenant_id, space_id, branch_id),
  CHECK ((parent_branch_id IS NULL) = (fork_parent_local_seq IS NULL))
);

ALTER TABLE spaces
  ADD CONSTRAINT fk_spaces_default_branch
  FOREIGN KEY (tenant_id, space_id, default_branch_id)
  REFERENCES branches (tenant_id, space_id, branch_id);

CREATE TABLE branch_lineage (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  branch_id uuid NOT NULL,
  ancestor_branch_id uuid NOT NULL,
  ancestor_asof_local_seq bigint,
  depth integer NOT NULL CHECK (depth >= 0),
  PRIMARY KEY (tenant_id, space_id, branch_id, ancestor_branch_id),
  FOREIGN KEY (tenant_id, space_id, branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  FOREIGN KEY (tenant_id, space_id, ancestor_branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  CHECK ((depth = 0) = (ancestor_asof_local_seq IS NULL))
);

CREATE TABLE space_grants (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  principal_id text NOT NULL,
  scope_name text NOT NULL CHECK (scope_name IN (
    'memory:read', 'memory:write', 'memory:policy', 'memory:export',
    'memory:grant', 'memory:erase', 'memory:admin'
  )),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, principal_id, scope_name),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE space_commits (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  commit_id uuid NOT NULL,
  branch_id uuid NOT NULL,
  local_seq bigint NOT NULL CHECK (local_seq > 0),
  space_seq bigint NOT NULL CHECK (space_seq > 0),
  parent_commit_id uuid,
  committed_at timestamptz NOT NULL,
  author_principal_id text NOT NULL,
  actor_agent_id text,
  reason text NOT NULL DEFAULT '',
  policy_version text NOT NULL,
  prev_hash text CHECK (prev_hash ~ '^sha256:[0-9a-f]{64}$'),
  batch_hash text NOT NULL CHECK (batch_hash ~ '^sha256:[0-9a-f]{64}$'),
  PRIMARY KEY (tenant_id, space_id, commit_id),
  UNIQUE (tenant_id, space_id, branch_id, local_seq),
  UNIQUE (tenant_id, space_id, space_seq),
  FOREIGN KEY (tenant_id, space_id, branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  FOREIGN KEY (tenant_id, space_id, parent_commit_id) REFERENCES space_commits (tenant_id, space_id, commit_id)
);

CREATE TABLE tags (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  tag_name text NOT NULL CHECK (char_length(tag_name) BETWEEN 1 AND 128),
  commit_id uuid NOT NULL,
  created_by text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, tag_name),
  FOREIGN KEY (tenant_id, space_id, commit_id) REFERENCES space_commits (tenant_id, space_id, commit_id)
);

CREATE TABLE import_batches (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  batch_id uuid NOT NULL,
  plan_hash text NOT NULL CHECK (plan_hash ~ '^sha256:[0-9a-f]{64}$'),
  target_branch_id uuid NOT NULL,
  state text NOT NULL DEFAULT 'staging' CHECK (state IN ('staging', 'publishing', 'published', 'aborted')),
  total_parts integer NOT NULL CHECK (total_parts > 0),
  completed_parts integer NOT NULL DEFAULT 0 CHECK (completed_parts >= 0),
  manifest_sha256 text NOT NULL CHECK (manifest_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  target_commit_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, batch_id),
  FOREIGN KEY (tenant_id, space_id, target_branch_id) REFERENCES branches (tenant_id, space_id, branch_id)
);

-- ---------------------------------------------------------------------------
-- Ontology, entities, slots, episodes, assertions, evidence
-- ---------------------------------------------------------------------------

CREATE TABLE predicate_defs (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  predicate_id text NOT NULL CHECK (predicate_id ~ '^[a-z][a-z0-9_]{1,63}$'),
  value_type text NOT NULL CHECK (value_type IN ('entity', 'string', 'number', 'boolean', 'json')),
  cardinality text NOT NULL CHECK (cardinality IN ('one_per_scope', 'many')),
  temporal_kind text NOT NULL CHECK (temporal_kind IN ('state', 'event')),
  conflict_scope_dims text[] NOT NULL DEFAULT '{}',
  authority_policy text NOT NULL CHECK (authority_policy IN (
    'prefer_subject_statement', 'prefer_authoritative_source',
    'prefer_direct_observation', 'prefer_verified_outcome',
    'latest_verified_same_tier'
  )),
  mutually_exclusive_with text[] NOT NULL DEFAULT '{}',
  pii_class text NOT NULL DEFAULT 'none' CHECK (pii_class IN ('none', 'low', 'moderate', 'high', 'restricted')),
  ontology_version text NOT NULL DEFAULT '1',
  PRIMARY KEY (tenant_id, space_id, predicate_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE entities (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  entity_id uuid NOT NULL,
  entity_type text NOT NULL CHECK (entity_type ~ '^[A-Z][A-Za-z0-9]{0,63}$'),
  canonical_name text NOT NULL CHECK (char_length(canonical_name) BETWEEN 1 AND 512),
  profile_revision_id uuid,
  merged_into_entity_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, entity_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id, merged_into_entity_id) REFERENCES entities (tenant_id, space_id, entity_id)
);

CREATE TABLE entity_keys (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  entity_id uuid NOT NULL,
  key_type text NOT NULL CHECK (key_type ~ '^[a-z][a-z0-9_]{0,63}$'),
  normalized_value text NOT NULL CHECK (char_length(normalized_value) BETWEEN 1 AND 512),
  PRIMARY KEY (tenant_id, space_id, key_type, normalized_value),
  FOREIGN KEY (tenant_id, space_id, entity_id) REFERENCES entities (tenant_id, space_id, entity_id)
);

CREATE INDEX idx_entity_keys_entity ON entity_keys (tenant_id, space_id, entity_id);

CREATE TABLE entity_aliases (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  entity_id uuid NOT NULL,
  normalized_alias text NOT NULL,
  language text,
  PRIMARY KEY (tenant_id, space_id, entity_id, normalized_alias),
  FOREIGN KEY (tenant_id, space_id, entity_id) REFERENCES entities (tenant_id, space_id, entity_id)
);

CREATE INDEX idx_entity_aliases_lookup ON entity_aliases (tenant_id, space_id, normalized_alias);

CREATE TABLE slots (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  slot_id uuid NOT NULL,
  subject_entity_id uuid NOT NULL,
  predicate_id text NOT NULL,
  scope_hash text NOT NULL CHECK (scope_hash ~ '^sha256:[0-9a-f]{64}$'),
  PRIMARY KEY (tenant_id, space_id, slot_id),
  UNIQUE (tenant_id, space_id, subject_entity_id, predicate_id, scope_hash),
  FOREIGN KEY (tenant_id, space_id, subject_entity_id) REFERENCES entities (tenant_id, space_id, entity_id),
  FOREIGN KEY (tenant_id, space_id, predicate_id) REFERENCES predicate_defs (tenant_id, space_id, predicate_id)
);

CREATE TABLE episodes (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  episode_id uuid NOT NULL,
  session_id text,
  actor_id text NOT NULL,
  experiencer_id text NOT NULL,
  subject_ids text[] NOT NULL DEFAULT '{}',
  source_kind text NOT NULL CHECK (source_kind IN (
    'user_direct', 'tool_verified', 'system_of_record', 'assistant_inferred',
    'peer_agent', 'external_doc', 'web_untrusted'
  )),
  trust_tier text NOT NULL CHECK (trust_tier IN (
    'owner_verified', 'authoritative_system', 'trusted_first_party',
    'verified_tool', 'peer_agent', 'external_untrusted'
  )),
  modality text NOT NULL CHECK (modality IN ('actual', 'planned', 'hypothetical', 'reported')),
  polarity text NOT NULL CHECK (polarity IN ('positive', 'negative')),
  reference_time timestamptz NOT NULL,
  occurred_from timestamptz NOT NULL,
  occurred_to timestamptz,
  occurred_during tstzrange GENERATED ALWAYS AS (tstzrange(occurred_from, occurred_to, '[)')) STORED,
  time_precision text NOT NULL CHECK (time_precision IN ('instant', 'second', 'minute', 'hour', 'day', 'month', 'year')),
  time_zone text,
  time_text text,
  content jsonb,
  blob_sha256 text CHECK (blob_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  blob_bytes bigint CHECK (blob_bytes >= 0),
  content_sha256 text CHECK (content_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  search_body text NOT NULL DEFAULT '',
  sensitivity text NOT NULL DEFAULT 'internal' CHECK (sensitivity IN ('public', 'internal', 'confidential', 'pii')),
  retention_until timestamptz,
  legal_hold boolean NOT NULL DEFAULT false,
  erased_at timestamptz,
  import_batch_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, episode_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id, import_batch_id) REFERENCES import_batches (tenant_id, space_id, batch_id),
  CHECK (occurred_to IS NULL OR occurred_to > occurred_from),
  CHECK (
    (erased_at IS NULL AND content_sha256 IS NOT NULL AND (
      (content IS NOT NULL AND blob_sha256 IS NULL) OR (content IS NULL AND blob_sha256 IS NOT NULL)
    ))
    OR
    (erased_at IS NOT NULL AND content IS NULL AND blob_sha256 IS NULL AND content_sha256 IS NULL AND search_body = '')
  ),
  CHECK (
    content IS NULL OR (
      jsonb_typeof(content) = 'object'
      AND ((content ? 'inline_text')::int + (content ? 'inline_json')::int) = 1
    )
  )
);

CREATE INDEX idx_episodes_time ON episodes (tenant_id, space_id, occurred_from DESC);
CREATE INDEX idx_episodes_session ON episodes (tenant_id, space_id, session_id, occurred_from) WHERE session_id IS NOT NULL;
CREATE INDEX idx_episodes_import_batch ON episodes (tenant_id, space_id, import_batch_id) WHERE import_batch_id IS NOT NULL;

CREATE TABLE assertion_revisions (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  revision_id uuid NOT NULL,
  assertion_id uuid NOT NULL,
  slot_id uuid,
  subject_entity_id uuid NOT NULL,
  predicate_id text NOT NULL,
  object_entity_id uuid,
  object_value jsonb,
  scope jsonb NOT NULL DEFAULT '{}'::jsonb,
  scope_hash text NOT NULL CHECK (scope_hash ~ '^sha256:[0-9a-f]{64}$'),
  valid_from timestamptz NOT NULL,
  valid_to timestamptz,
  valid_during tstzrange GENERATED ALWAYS AS (tstzrange(valid_from, valid_to, '[)')) STORED,
  time_precision text NOT NULL CHECK (time_precision IN ('instant', 'second', 'minute', 'hour', 'day', 'month', 'year')),
  time_text text,
  reference_time timestamptz NOT NULL,
  modality text NOT NULL CHECK (modality IN ('actual', 'planned', 'hypothetical', 'reported')),
  polarity text NOT NULL CHECK (polarity IN ('positive', 'negative')),
  confidence double precision NOT NULL CHECK (confidence >= 0 AND confidence <= 1),
  initial_status text NOT NULL CHECK (initial_status IN (
    'active', 'corroborated', 'contested', 'disputed', 'superseded', 'retracted', 'candidate'
  )),
  epistemic_origin text NOT NULL CHECK (epistemic_origin IN ('observed', 'stated', 'inferred', 'imported', 'corrected')),
  source_committed_at timestamptz,
  import_batch_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, revision_id),
  FOREIGN KEY (tenant_id, space_id, slot_id) REFERENCES slots (tenant_id, space_id, slot_id),
  FOREIGN KEY (tenant_id, space_id, subject_entity_id) REFERENCES entities (tenant_id, space_id, entity_id),
  FOREIGN KEY (tenant_id, space_id, predicate_id) REFERENCES predicate_defs (tenant_id, space_id, predicate_id),
  FOREIGN KEY (tenant_id, space_id, object_entity_id) REFERENCES entities (tenant_id, space_id, entity_id),
  FOREIGN KEY (tenant_id, space_id, import_batch_id) REFERENCES import_batches (tenant_id, space_id, batch_id),
  CHECK ((object_entity_id IS NOT NULL) <> (object_value IS NOT NULL)),
  CHECK (valid_to IS NULL OR valid_to > valid_from)
);

CREATE INDEX idx_assertions_subject_pred ON assertion_revisions (tenant_id, space_id, subject_entity_id, predicate_id, valid_from);
CREATE INDEX idx_assertions_object ON assertion_revisions (tenant_id, space_id, object_entity_id, predicate_id) WHERE object_entity_id IS NOT NULL;
CREATE INDEX idx_assertions_slot_valid ON assertion_revisions (tenant_id, space_id, slot_id, valid_from) WHERE slot_id IS NOT NULL;
CREATE INDEX idx_assertions_import_batch ON assertion_revisions (tenant_id, space_id, import_batch_id) WHERE import_batch_id IS NOT NULL;

CREATE OR REPLACE FUNCTION memtrace_assertion_slot_guard()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
  v_card text;
  s record;
BEGIN
  SELECT p.cardinality INTO v_card
  FROM predicate_defs p
  WHERE p.tenant_id = NEW.tenant_id AND p.space_id = NEW.space_id AND p.predicate_id = NEW.predicate_id;
  IF v_card IS NULL THEN
    RAISE EXCEPTION 'unknown predicate % in space', NEW.predicate_id USING ERRCODE = '23503';
  END IF;
  IF v_card = 'one_per_scope' AND NEW.slot_id IS NULL THEN
    RAISE EXCEPTION 'one_per_scope predicate % requires slot_id', NEW.predicate_id USING ERRCODE = '23514';
  END IF;
  IF v_card = 'many' AND NEW.slot_id IS NOT NULL THEN
    RAISE EXCEPTION 'many-cardinality predicate % cannot use functional slot_id', NEW.predicate_id USING ERRCODE = '23514';
  END IF;
  IF NEW.slot_id IS NOT NULL THEN
    SELECT * INTO s FROM slots
      WHERE tenant_id = NEW.tenant_id AND space_id = NEW.space_id AND slot_id = NEW.slot_id;
    IF NOT FOUND THEN
      RAISE EXCEPTION 'slot % not found', NEW.slot_id USING ERRCODE = '23503';
    END IF;
    IF s.subject_entity_id <> NEW.subject_entity_id OR s.predicate_id <> NEW.predicate_id OR s.scope_hash <> NEW.scope_hash THEN
      RAISE EXCEPTION 'slot metadata mismatch for slot %', NEW.slot_id USING ERRCODE = '23514';
    END IF;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_assertion_slot_guard
BEFORE INSERT OR UPDATE ON assertion_revisions
FOR EACH ROW EXECUTE FUNCTION memtrace_assertion_slot_guard();

CREATE OR REPLACE FUNCTION memtrace_episode_guard()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'episodes cannot be hard-deleted; use erase tombstone' USING ERRCODE = '55000';
  END IF;
  IF NOT (
    OLD.erased_at IS NULL
    AND NEW.erased_at IS NOT NULL
    AND NEW.content IS NULL
    AND NEW.blob_sha256 IS NULL
    AND NEW.blob_bytes IS NULL
    AND NEW.content_sha256 IS NULL
    AND NEW.search_body = ''
    AND NEW.tenant_id = OLD.tenant_id
    AND NEW.space_id = OLD.space_id
    AND NEW.episode_id = OLD.episode_id
    AND NEW.occurred_from = OLD.occurred_from
    AND NEW.occurred_to IS NOT DISTINCT FROM OLD.occurred_to
    AND NEW.created_at = OLD.created_at
  ) THEN
    RAISE EXCEPTION 'only erasure tombstone transition is allowed on episodes' USING ERRCODE = '55000';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_episode_guard
BEFORE UPDATE OR DELETE ON episodes
FOR EACH ROW EXECUTE FUNCTION memtrace_episode_guard();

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
  RETURN true;
END;
$$;

REVOKE ALL ON FUNCTION memtrace_erase_episode(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memtrace_erase_episode(uuid, uuid) TO memtrace_app;

-- Branch visibility is append-only events. current state on a branch is latest event_seq <= branch head.
-- A row with state='retracted' and revision_id=NULL removes an inherited assertion on that branch.
CREATE TABLE branch_assertion_events (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  branch_id uuid NOT NULL,
  assertion_id uuid NOT NULL,
  event_seq bigint NOT NULL CHECK (event_seq > 0),
  revision_id uuid,
  state text NOT NULL CHECK (state IN (
    'active', 'corroborated', 'contested', 'disputed', 'superseded', 'retracted', 'candidate'
  )),
  commit_id uuid NOT NULL,
  tx_from timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, space_id, branch_id, assertion_id, event_seq),
  FOREIGN KEY (tenant_id, space_id, branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  FOREIGN KEY (tenant_id, space_id, revision_id) REFERENCES assertion_revisions (tenant_id, space_id, revision_id),
  FOREIGN KEY (tenant_id, space_id, commit_id) REFERENCES space_commits (tenant_id, space_id, commit_id),
  CHECK ((state = 'retracted') = (revision_id IS NULL))
);

CREATE INDEX idx_branch_events_replay
  ON branch_assertion_events (tenant_id, space_id, branch_id, assertion_id, event_seq DESC);
CREATE INDEX idx_branch_events_seq
  ON branch_assertion_events (tenant_id, space_id, branch_id, event_seq);

-- Resolves branch-visible assertion revisions at (branch local_seq, valid_at).
-- Nearest branch in branch_lineage wins per assertion_id; retracted events carry revision_id NULL
-- and shadow inherited rows. Interval closure uses a new revision on the same assertion_id with
-- state remaining active for its narrowed valid_during, so historical valid_at queries stay intact.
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
    AND r.valid_during @> p_valid_at;
$$;

REVOKE ALL ON FUNCTION memtrace_visible_assertions(uuid, uuid, bigint, timestamptz, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memtrace_visible_assertions(uuid, uuid, bigint, timestamptz, boolean) TO memtrace_app;

CREATE TABLE evidence_links (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  evidence_id uuid NOT NULL,
  revision_id uuid NOT NULL,
  episode_id uuid NOT NULL,
  role text NOT NULL CHECK (role IN ('supports', 'contradicts')),
  span_start bigint CHECK (span_start >= 0),
  span_end bigint CHECK (span_end >= 1),
  quote_sha256 text CHECK (quote_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, evidence_id),
  FOREIGN KEY (tenant_id, space_id, revision_id) REFERENCES assertion_revisions (tenant_id, space_id, revision_id),
  FOREIGN KEY (tenant_id, space_id, episode_id) REFERENCES episodes (tenant_id, space_id, episode_id),
  CHECK (
    (span_start IS NULL AND span_end IS NULL AND quote_sha256 IS NULL)
    OR
    (span_start IS NOT NULL AND span_end IS NOT NULL AND span_end > span_start AND quote_sha256 IS NOT NULL)
  )
);

CREATE INDEX idx_evidence_revision ON evidence_links (tenant_id, space_id, revision_id);
CREATE INDEX idx_evidence_episode ON evidence_links (tenant_id, space_id, episode_id);

CREATE TABLE revision_links (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  from_revision_id uuid NOT NULL,
  to_revision_id uuid NOT NULL,
  link_type text NOT NULL CHECK (link_type IN (
    'SUPERSEDES', 'CONTRADICTS', 'CORROBORATES', 'DERIVED_FROM',
    'DUPLICATE_OF', 'SPECIALIZES', 'EXCEPTION_TO'
  )),
  created_by text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, from_revision_id, to_revision_id, link_type),
  FOREIGN KEY (tenant_id, space_id, from_revision_id) REFERENCES assertion_revisions (tenant_id, space_id, revision_id),
  FOREIGN KEY (tenant_id, space_id, to_revision_id) REFERENCES assertion_revisions (tenant_id, space_id, revision_id)
);

CREATE INDEX idx_revision_links_to ON revision_links (tenant_id, space_id, to_revision_id, link_type);

-- ---------------------------------------------------------------------------
-- Conflicts, procedures, working context and logical collections
-- ---------------------------------------------------------------------------

CREATE TABLE conflict_sets (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  conflict_id uuid NOT NULL,
  slot_id uuid,
  status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved', 'superseded')),
  policy_reason_code text NOT NULL,
  resolution_note text,
  resolved_by text,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  resolved_at timestamptz,
  PRIMARY KEY (tenant_id, space_id, conflict_id),
  FOREIGN KEY (tenant_id, space_id, slot_id) REFERENCES slots (tenant_id, space_id, slot_id)
);

CREATE TABLE conflict_members (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  conflict_id uuid NOT NULL,
  revision_id uuid NOT NULL,
  stance text NOT NULL CHECK (stance IN ('proposed_value', 'incumbent_value', 'counter_evidence')),
  PRIMARY KEY (tenant_id, space_id, conflict_id, revision_id),
  FOREIGN KEY (tenant_id, space_id, conflict_id) REFERENCES conflict_sets (tenant_id, space_id, conflict_id),
  FOREIGN KEY (tenant_id, space_id, revision_id) REFERENCES assertion_revisions (tenant_id, space_id, revision_id)
);

CREATE TABLE procedures (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  procedure_id uuid NOT NULL,
  name text NOT NULL CHECK (name ~ '^(?!.*--)[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$' AND char_length(name) <= 64),
  current_version_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, procedure_id),
  UNIQUE (tenant_id, space_id, name),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE procedure_versions (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  procedure_version_id uuid NOT NULL,
  procedure_id uuid NOT NULL,
  version_seq integer NOT NULL CHECK (version_seq >= 1),
  name text NOT NULL,
  display_description text NOT NULL CHECK (char_length(display_description) BETWEEN 1 AND 1024),
  kind text NOT NULL CHECK (kind IN ('case', 'rule', 'workflow', 'skill_package')),
  status text NOT NULL CHECK (status IN ('candidate', 'validating', 'shadow', 'active', 'deprecated', 'rejected', 'quarantined')),
  risk_tier text NOT NULL CHECK (risk_tier IN ('read_only', 'state_changing', 'external_comm', 'privileged')),
  origin_trust_tier text NOT NULL CHECK (origin_trust_tier IN (
    'owner_verified', 'authoritative_system', 'trusted_first_party',
    'verified_tool', 'peer_agent', 'external_untrusted'
  )),
  target_role text NOT NULL DEFAULT 'any' CHECK (target_role IN ('orchestrator', 'executor', 'any')),
  scope jsonb NOT NULL DEFAULT '{}'::jsonb,
  rule jsonb,
  workflow jsonb,
  skill_manifest jsonb,
  stats jsonb NOT NULL DEFAULT '{"helpful_root_count":0,"harmful_root_count":0,"exposure_count":0,"verified_runs":0}'::jsonb,
  derived_from_revision_ids uuid[] NOT NULL DEFAULT '{}',
  derived_from_episode_ids uuid[] NOT NULL DEFAULT '{}',
  created_by text NOT NULL,
  activation jsonb,
  valid_from timestamptz NOT NULL,
  valid_to timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, procedure_version_id),
  UNIQUE (tenant_id, space_id, procedure_id, version_seq),
  FOREIGN KEY (tenant_id, space_id, procedure_id) REFERENCES procedures (tenant_id, space_id, procedure_id),
  CHECK (valid_to IS NULL OR valid_to > valid_from),
  CHECK (kind <> 'rule' OR rule IS NOT NULL),
  CHECK (kind <> 'workflow' OR workflow IS NOT NULL),
  CHECK (kind <> 'skill_package' OR skill_manifest IS NOT NULL),
  CHECK (status <> 'active' OR activation IS NOT NULL),
  CHECK (
    status <> 'active' OR risk_tier <> 'state_changing'
    OR (activation ->> 'mode') IN ('user_approval', 'verified_canary')
  ),
  CHECK (
    status <> 'active' OR risk_tier NOT IN ('external_comm', 'privileged')
    OR (
      activation ->> 'mode' = 'user_approval'
      AND (activation ->> 'explicit_risk_review')::boolean IS TRUE
    )
  ),
  CHECK (
    status <> 'active' OR origin_trust_tier <> 'external_untrusted'
    OR (
      activation ->> 'mode' = 'user_approval'
      AND (activation ->> 'explicit_risk_review')::boolean IS TRUE
    )
  )
);

ALTER TABLE procedures
  ADD CONSTRAINT fk_procedures_current_version
  FOREIGN KEY (tenant_id, space_id, current_version_id)
  REFERENCES procedure_versions (tenant_id, space_id, procedure_version_id);

CREATE INDEX idx_procedure_versions_lookup ON procedure_versions (tenant_id, space_id, status, kind, target_role);

CREATE TABLE procedure_feedback (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  feedback_id uuid NOT NULL,
  procedure_version_id uuid NOT NULL,
  task_run_id text NOT NULL,
  verdict text NOT NULL CHECK (verdict IN ('helpful', 'harmful', 'outdated', 'wrong', 'neutral')),
  outcome_score double precision CHECK (outcome_score >= -1 AND outcome_score <= 1),
  created_by text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, feedback_id),
  UNIQUE (tenant_id, space_id, procedure_version_id, task_run_id),
  FOREIGN KEY (tenant_id, space_id, procedure_version_id)
    REFERENCES procedure_versions (tenant_id, space_id, procedure_version_id)
);

CREATE TABLE context_blocks (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  block_id uuid NOT NULL,
  scope text NOT NULL CHECK (scope IN ('session', 'branch', 'space')),
  session_id text,
  label text NOT NULL,
  content text NOT NULL,
  token_limit integer NOT NULL CHECK (token_limit > 0),
  pinned boolean NOT NULL DEFAULT false,
  write_policy text NOT NULL DEFAULT 'agents_with_grant' CHECK (write_policy IN ('owner_only', 'agents_with_grant', 'consolidator_read_only')),
  version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, block_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE collections (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  collection_id uuid NOT NULL,
  parent_id uuid,
  name text NOT NULL,
  l0_abstract text,
  l1_overview text,
  children_digest text,
  summary_version text,
  PRIMARY KEY (tenant_id, space_id, collection_id),
  UNIQUE (tenant_id, space_id, parent_id, name),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id, parent_id) REFERENCES collections (tenant_id, space_id, collection_id)
);

CREATE TABLE collection_closure (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  ancestor_id uuid NOT NULL,
  descendant_id uuid NOT NULL,
  depth integer NOT NULL CHECK (depth >= 0),
  PRIMARY KEY (tenant_id, space_id, ancestor_id, descendant_id),
  FOREIGN KEY (tenant_id, space_id, ancestor_id) REFERENCES collections (tenant_id, space_id, collection_id),
  FOREIGN KEY (tenant_id, space_id, descendant_id) REFERENCES collections (tenant_id, space_id, collection_id)
);

CREATE INDEX idx_collection_closure_desc ON collection_closure (tenant_id, space_id, descendant_id, depth);

CREATE TABLE item_collections (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  collection_id uuid NOT NULL,
  item_kind text NOT NULL,
  item_id uuid NOT NULL,
  PRIMARY KEY (tenant_id, space_id, collection_id, item_kind, item_id),
  FOREIGN KEY (tenant_id, space_id, collection_id) REFERENCES collections (tenant_id, space_id, collection_id)
);

CREATE INDEX idx_item_collections_item ON item_collections (tenant_id, space_id, item_kind, item_id);

-- ---------------------------------------------------------------------------
-- Search, vectors, jobs, outbox/change log, idempotency, mounts and audit
-- ---------------------------------------------------------------------------

CREATE TABLE search_documents (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  item_kind text NOT NULL CHECK (item_kind IN ('episode', 'assertion_revision', 'procedure_version', 'entity')),
  item_id uuid NOT NULL,
  body text NOT NULL,
  search_tsv tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, body)) STORED,
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, item_kind, item_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE INDEX idx_search_documents_bm25 ON search_documents USING bm25 (body) WITH (text_config = 'simple');
CREATE INDEX idx_search_documents_tsv ON search_documents USING gin (search_tsv);

-- Draft uses modulus=4 for compact review; production shard template creates modulus=32
-- (or more) via per-partition CONCURRENTLY builds + ATTACH PARTITION playbook.
CREATE TABLE embeddings_mp_default (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  model_profile_id text NOT NULL DEFAULT 'mp_default',
  rep_kind text NOT NULL CHECK (rep_kind IN ('fact_text', 'entity_name', 'procedure_trigger', 'episode_summary')),
  content_sha256 text NOT NULL CHECK (content_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  embedding vector(1024) NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, model_profile_id, rep_kind, content_sha256),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
) PARTITION BY HASH (space_id);

CREATE TABLE embeddings_mp_default_p0 PARTITION OF embeddings_mp_default FOR VALUES WITH (modulus 4, remainder 0);
CREATE TABLE embeddings_mp_default_p1 PARTITION OF embeddings_mp_default FOR VALUES WITH (modulus 4, remainder 1);
CREATE TABLE embeddings_mp_default_p2 PARTITION OF embeddings_mp_default FOR VALUES WITH (modulus 4, remainder 2);
CREATE TABLE embeddings_mp_default_p3 PARTITION OF embeddings_mp_default FOR VALUES WITH (modulus 4, remainder 3);

CREATE INDEX idx_embeddings_default_hnsw ON embeddings_mp_default
  USING hnsw (embedding vector_cosine_ops) WITH (m = 16, ef_construction = 64);

CREATE TABLE jobs (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  job_id uuid NOT NULL,
  kind text NOT NULL,
  dedupe_key text NOT NULL,
  status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'leased', 'running', 'succeeded', 'failed', 'dead_letter', 'cancelled')),
  run_after timestamptz NOT NULL DEFAULT clock_timestamp(),
  lease_owner text,
  lease_expires_at timestamptz,
  attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
  max_attempts integer NOT NULL DEFAULT 8 CHECK (max_attempts > 0),
  input jsonb NOT NULL DEFAULT '{}'::jsonb,
  checkpoint jsonb NOT NULL DEFAULT '{}'::jsonb,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, job_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE UNIQUE INDEX uq_jobs_active_dedupe ON jobs (tenant_id, space_id, kind, dedupe_key)
  WHERE status IN ('queued', 'leased', 'running');
CREATE INDEX idx_jobs_claim ON jobs (run_after, created_at) WHERE status = 'queued';

CREATE TABLE job_effects (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  job_id uuid NOT NULL,
  effect_ordinal integer NOT NULL CHECK (effect_ordinal >= 0),
  result_ref jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, job_id, effect_ordinal),
  FOREIGN KEY (tenant_id, space_id, job_id) REFERENCES jobs (tenant_id, space_id, job_id)
);

CREATE TABLE change_log (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  space_seq bigint NOT NULL CHECK (space_seq > 0),
  branch_id uuid NOT NULL,
  commit_id uuid NOT NULL,
  op_kind text NOT NULL,
  payload_ref jsonb NOT NULL DEFAULT '{}'::jsonb,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, space_seq),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE OR REPLACE FUNCTION memtrace_next_space_seq(p_space_id uuid)
RETURNS TABLE (out_space_seq bigint, out_committed_at timestamptz, out_write_epoch bigint)
LANGUAGE plpgsql
SECURITY INVOKER
SET search_path = pg_catalog, public
AS $$
DECLARE
  v_tenant uuid := memtrace_ticket_tenant();
BEGIN
  IF v_tenant IS NULL THEN
    RAISE EXCEPTION 'valid authz ticket required' USING ERRCODE = '42501';
  END IF;
  RETURN QUERY
  UPDATE spaces s
    SET change_seq = s.change_seq + 1,
        last_commit_at = GREATEST(clock_timestamp(), COALESCE(s.last_commit_at + interval '1 microsecond', clock_timestamp()))
    WHERE s.tenant_id = v_tenant AND s.space_id = p_space_id
    RETURNING s.change_seq, s.last_commit_at, s.write_epoch;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'space not found for ticket tenant' USING ERRCODE = '42501';
  END IF;
END;
$$;

REVOKE ALL ON FUNCTION memtrace_next_space_seq(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memtrace_next_space_seq(uuid) TO memtrace_app;

CREATE TABLE idempotency_keys (
  tenant_id uuid NOT NULL,
  scope_key text NOT NULL,
  idempotency_key text NOT NULL,
  request_hash text NOT NULL CHECK (request_hash ~ '^sha256:[0-9a-f]{64}$'),
  result jsonb NOT NULL,
  commit_id uuid,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  expires_at timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, scope_key, idempotency_key)
);

CREATE TABLE mount_profiles (
  tenant_id uuid NOT NULL,
  mount_profile_id text NOT NULL CHECK (mount_profile_id ~ '^mprof_[A-Za-z0-9_-]{22,64}$'),
  owner_principal_id text NOT NULL,
  name text NOT NULL,
  spec jsonb NOT NULL,
  allowed_scopes text[] NOT NULL,
  acl_epoch bigint NOT NULL DEFAULT 1,
  revoked_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, mount_profile_id)
);

CREATE TABLE mounts (
  tenant_id uuid NOT NULL,
  mount_id text NOT NULL CHECK (mount_id ~ '^mh_[A-Za-z0-9_-]{22,64}$'),
  owner_principal_id text NOT NULL,
  space_id uuid NOT NULL,
  branch_id uuid,
  mode text NOT NULL CHECK (mode IN ('live_ro', 'live_rw', 'snapshot', 'fork', 'overlay')),
  pinned_commit_id uuid,
  profile_id text,
  acl_epoch bigint NOT NULL DEFAULT 1,
  expires_at timestamptz NOT NULL,
  revoked_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, mount_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id),
  FOREIGN KEY (tenant_id, space_id, branch_id) REFERENCES branches (tenant_id, space_id, branch_id),
  FOREIGN KEY (tenant_id, profile_id) REFERENCES mount_profiles (tenant_id, mount_profile_id)
);

CREATE TABLE context_packs (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  pack_id uuid NOT NULL,
  requester_principal_id text NOT NULL,
  snapshot_commits jsonb NOT NULL,
  budget_tokens integer NOT NULL CHECK (budget_tokens > 0),
  item_refs jsonb NOT NULL,
  trace_blob_sha256 text CHECK (trace_blob_sha256 ~ '^sha256:[0-9a-f]{64}$'),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, space_id, pack_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE TABLE origin_identity_map (
  tenant_id uuid NOT NULL,
  space_id uuid NOT NULL,
  origin_namespace text NOT NULL,
  source_space_id uuid NOT NULL,
  source_id uuid NOT NULL,
  target_id uuid NOT NULL,
  item_kind text NOT NULL,
  mapped_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (tenant_id, origin_namespace, source_space_id, source_id),
  FOREIGN KEY (tenant_id, space_id) REFERENCES spaces (tenant_id, space_id)
);

CREATE INDEX idx_origin_identity_target ON origin_identity_map (tenant_id, target_id);

CREATE TABLE audit_log (
  audit_seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  tenant_id uuid NOT NULL,
  actor_principal_id text NOT NULL,
  action text NOT NULL,
  space_id uuid,
  target_type text,
  target_id text,
  decision text NOT NULL,
  request_hash text CHECK (request_hash ~ '^sha256:[0-9a-f]{64}$'),
  prev_mac text,
  mac text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE OR REPLACE FUNCTION memtrace_audit_guard()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE EXCEPTION 'audit_log is append-only' USING ERRCODE = '55000';
END;
$$;

CREATE TRIGGER trg_audit_guard
BEFORE UPDATE OR DELETE ON audit_log
FOR EACH ROW EXECUTE FUNCTION memtrace_audit_guard();

-- ---------------------------------------------------------------------------
-- Row-Level Security and least-privilege table grants
-- ---------------------------------------------------------------------------

-- App role cannot read/forge the HMAC key.
REVOKE ALL ON SCHEMA memtrace_private FROM memtrace_app;
REVOKE ALL ON TABLE memtrace_private.key_store FROM memtrace_app;

-- Admin membership helper for space_grants SELECT policy (SECURITY DEFINER + row_security=off avoids RLS recursion).
CREATE OR REPLACE FUNCTION has_space_admin(p_space_id uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
SET row_security = off
AS $$
  SELECT EXISTS (
    SELECT 1 FROM public.space_grants g
    WHERE g.tenant_id = memtrace_ticket_tenant()
      AND g.space_id = p_space_id
      AND g.principal_id = memtrace_ticket_principal()
      AND g.scope_name IN ('memory:admin', 'memory:grant')
  );
$$;

REVOKE ALL ON FUNCTION has_space_admin(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION has_space_admin(uuid) TO memtrace_app;

REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM PUBLIC;

DO $$
DECLARE
  t text;
  tenant_tables text[] := ARRAY[
    'spaces', 'space_routing', 'branches', 'branch_lineage', 'space_grants',
    'space_commits', 'tags', 'import_batches', 'predicate_defs', 'entities',
    'entity_keys', 'entity_aliases', 'slots', 'episodes', 'assertion_revisions',
    'branch_assertion_events', 'evidence_links', 'revision_links',
    'conflict_sets', 'conflict_members', 'procedures', 'procedure_versions',
    'procedure_feedback', 'context_blocks', 'collections', 'collection_closure',
    'item_collections', 'search_documents', 'embeddings_mp_default', 'jobs',
    'job_effects', 'change_log', 'idempotency_keys', 'context_packs',
    'origin_identity_map', 'audit_log'
  ];
  append_only_tables text[] := ARRAY[
    'episodes', 'assertion_revisions', 'branch_assertion_events', 'space_commits',
    'evidence_links', 'revision_links', 'change_log', 'job_effects',
    'procedure_feedback', 'tags', 'branch_lineage'
  ];
BEGIN
  FOREACH t IN ARRAY tenant_tables LOOP
    EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY p_tenant_ticket ON public.%I FOR ALL TO memtrace_app USING (tenant_id = memtrace_ticket_tenant()) WITH CHECK (tenant_id = memtrace_ticket_tenant())',
      t
    );
    EXECUTE format('GRANT SELECT, INSERT ON public.%I TO memtrace_app', t);
  END LOOP;

  FOREACH t IN ARRAY array['space_routing', 'branches', 'import_batches', 'predicate_defs', 'entities',
                           'slots', 'conflict_sets', 'procedures', 'procedure_versions',
                           'context_blocks', 'collections', 'collection_closure', 'item_collections',
                           'search_documents', 'jobs', 'mount_profiles'] LOOP
    EXECUTE format('GRANT UPDATE ON public.%I TO memtrace_app', t);
  END LOOP;

  -- Append-only tables never receive UPDATE/DELETE grants (episodes erasure is via SECURITY DEFINER).
  -- Allow space_seq allocator only to touch sequence columns on spaces, not policy/epoch fields.
  EXECUTE 'GRANT UPDATE (change_seq, last_commit_at) ON public.spaces TO memtrace_app';

  -- INSERT-only audit_log: callers cannot read audit history or alter it.
  EXECUTE 'REVOKE SELECT, UPDATE, DELETE ON public.audit_log FROM memtrace_app';
  EXECUTE 'GRANT INSERT ON public.audit_log TO memtrace_app';
  EXECUTE format(
    'GRANT USAGE, SELECT ON SEQUENCE %s TO memtrace_app',
    pg_get_serial_sequence('public.audit_log', 'audit_seq')
  );

  -- Mount handles are bound to the authenticated principal at the database row level too.
  ALTER TABLE public.mounts ENABLE ROW LEVEL SECURITY;
  ALTER TABLE public.mounts FORCE ROW LEVEL SECURITY;
  CREATE POLICY p_mount_owner_ticket ON public.mounts FOR ALL TO memtrace_app
    USING (tenant_id = memtrace_ticket_tenant() AND owner_principal_id = memtrace_ticket_principal())
    WITH CHECK (tenant_id = memtrace_ticket_tenant() AND owner_principal_id = memtrace_ticket_principal());
  GRANT SELECT, INSERT, UPDATE ON public.mounts TO memtrace_app;

  -- space_grants can only be granted by space admin / security-definer grant path, not self-escalated.
  REVOKE INSERT, UPDATE, DELETE ON public.space_grants FROM memtrace_app;
  GRANT SELECT ON public.space_grants TO memtrace_app;

  -- SELECT policies for space_grants must also prevent reading other spaces' grants beyond caller's own rows.
  DROP POLICY p_tenant_ticket ON public.space_grants;
  CREATE POLICY p_space_grants_self ON public.space_grants FOR SELECT TO memtrace_app
    USING (tenant_id = memtrace_ticket_tenant() AND (principal_id = memtrace_ticket_principal() OR has_space_admin(space_id)));
END
$$;

COMMIT;

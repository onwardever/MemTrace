pub const SCHEMA_VERSION: i32 = 4;

pub const MIGRATE_V1_TO_V2_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS context_blocks_label_scope_idx ON context_blocks(space_id, label, scope, session_id);
"#;

pub const MIGRATE_V2_TO_V3_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS entity_merges (
  merge_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  source_entity_id TEXT NOT NULL,
  target_entity_id TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'applied' CHECK(status IN ('proposed', 'applied', 'reverted')),
  reason TEXT NOT NULL DEFAULT '',
  match_basis TEXT NOT NULL DEFAULT '',
  actor_principal_id TEXT NOT NULL,
  commit_id TEXT,
  revert_commit_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
) STRICT;
CREATE TRIGGER IF NOT EXISTS trg_entity_merges_no_delete BEFORE DELETE ON entity_merges BEGIN SELECT RAISE(ABORT, 'entity_merges is immutable'); END;
CREATE TRIGGER IF NOT EXISTS trg_entity_merges_state_guard BEFORE UPDATE ON entity_merges WHEN NOT (
  OLD.merge_id = NEW.merge_id AND OLD.space_id = NEW.space_id AND OLD.source_entity_id = NEW.source_entity_id
  AND OLD.target_entity_id = NEW.target_entity_id AND OLD.reason = NEW.reason AND OLD.match_basis = NEW.match_basis AND OLD.created_at = NEW.created_at
  AND ((OLD.status='proposed' AND NEW.status='applied') OR (OLD.status='applied' AND NEW.status='reverted'))
) BEGIN SELECT RAISE(ABORT, 'illegal entity_merges state transition'); END;
CREATE TABLE IF NOT EXISTS memory_access_stats (
  space_id TEXT NOT NULL,
  item_kind TEXT NOT NULL CHECK(item_kind IN ('episodic', 'semantic', 'procedural')),
  item_id TEXT NOT NULL,
  access_count INTEGER NOT NULL DEFAULT 0 CHECK(access_count >= 0),
  last_selected_at TEXT NOT NULL,
  PRIMARY KEY (space_id, item_kind, item_id)
) STRICT;
"#;

pub const ENTITY_GOVERNANCE_DDL: &str = r#"
CREATE TABLE entity_merges (
  merge_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  source_entity_id TEXT NOT NULL,
  target_entity_id TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'applied' CHECK(status IN ('proposed', 'applied', 'reverted')),
  reason TEXT NOT NULL DEFAULT '',
  match_basis TEXT NOT NULL DEFAULT '',
  actor_principal_id TEXT NOT NULL,
  commit_id TEXT,
  revert_commit_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
) STRICT;
CREATE TRIGGER trg_entity_merges_no_delete BEFORE DELETE ON entity_merges BEGIN SELECT RAISE(ABORT, 'entity_merges is immutable'); END;
CREATE TRIGGER trg_entity_merges_state_guard BEFORE UPDATE ON entity_merges WHEN NOT (
  OLD.merge_id = NEW.merge_id AND OLD.space_id = NEW.space_id AND OLD.source_entity_id = NEW.source_entity_id
  AND OLD.target_entity_id = NEW.target_entity_id AND OLD.reason = NEW.reason AND OLD.match_basis = NEW.match_basis AND OLD.created_at = NEW.created_at
  AND ((OLD.status='proposed' AND NEW.status='applied') OR (OLD.status='applied' AND NEW.status='reverted'))
) BEGIN SELECT RAISE(ABORT, 'illegal entity_merges state transition'); END;
CREATE TABLE memory_access_stats (
  space_id TEXT NOT NULL,
  item_kind TEXT NOT NULL CHECK(item_kind IN ('episodic', 'semantic', 'procedural')),
  item_id TEXT NOT NULL,
  access_count INTEGER NOT NULL DEFAULT 0 CHECK(access_count >= 0),
  last_selected_at TEXT NOT NULL,
  PRIMARY KEY (space_id, item_kind, item_id)
) STRICT;
"#;

pub const MIGRATE_V3_TO_V4_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS adjudications (
  adjudication_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  adjudication_key TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('auto_policy', 'conflict_resolution')),
  subject_id TEXT NOT NULL,
  input_state_hash TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  policy_version TEXT NOT NULL,
  verdict_json TEXT NOT NULL,
  actor_principal_id TEXT NOT NULL,
  commit_id TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(space_id, adjudication_key)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_adjudications_space_kind_time ON adjudications(space_id, kind, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_adjudications_subject ON adjudications(space_id, subject_id);
CREATE TRIGGER IF NOT EXISTS trg_adjudications_no_update BEFORE UPDATE ON adjudications BEGIN SELECT RAISE(ABORT, 'adjudications is append-only'); END;
CREATE TRIGGER IF NOT EXISTS trg_adjudications_no_delete BEFORE DELETE ON adjudications BEGIN SELECT RAISE(ABORT, 'adjudications is append-only'); END;
"#;

pub const ADJUDICATIONS_DDL: &str = r#"
CREATE TABLE adjudications (
  adjudication_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  adjudication_key TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('auto_policy', 'conflict_resolution')),
  subject_id TEXT NOT NULL,
  input_state_hash TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  policy_version TEXT NOT NULL,
  verdict_json TEXT NOT NULL,
  actor_principal_id TEXT NOT NULL,
  commit_id TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(space_id, adjudication_key)
) STRICT;
CREATE INDEX idx_adjudications_space_kind_time ON adjudications(space_id, kind, created_at DESC);
CREATE INDEX idx_adjudications_subject ON adjudications(space_id, subject_id);
CREATE TRIGGER trg_adjudications_no_update BEFORE UPDATE ON adjudications BEGIN SELECT RAISE(ABORT, 'adjudications is append-only'); END;
CREATE TRIGGER trg_adjudications_no_delete BEFORE DELETE ON adjudications BEGIN SELECT RAISE(ABORT, 'adjudications is append-only'); END;
"#;

pub const INIT_SQL: &str = r#"
CREATE TABLE meta_kv (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE spaces (
  space_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  owner_principal_id TEXT NOT NULL,
  space_kind TEXT NOT NULL,
  ontology_version TEXT NOT NULL DEFAULT '1',
  policy_config_json TEXT NOT NULL DEFAULT '{}',
  default_branch_id TEXT,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE predicate_defs (
  space_id TEXT NOT NULL,
  predicate_id TEXT NOT NULL,
  value_type TEXT NOT NULL CHECK(value_type IN ('entity','string','number','boolean','json')),
  cardinality TEXT NOT NULL CHECK(cardinality IN ('one_per_scope', 'many')),
  temporal_kind TEXT NOT NULL CHECK(temporal_kind IN ('state','event')),
  conflict_scope_dims_json TEXT NOT NULL DEFAULT '[]',
  authority_policy TEXT NOT NULL CHECK(authority_policy IN (
    'prefer_subject_statement', 'prefer_authoritative_source',
    'prefer_direct_observation', 'prefer_verified_outcome', 'latest_verified_same_tier'
  )),
  mutually_exclusive_with_json TEXT NOT NULL DEFAULT '[]',
  pii_class TEXT NOT NULL DEFAULT 'none' CHECK(pii_class IN ('none','low','moderate','high','restricted')),
  ontology_version TEXT NOT NULL DEFAULT '1',
  PRIMARY KEY (space_id, predicate_id)
) STRICT;

CREATE TABLE branches (
  branch_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  name TEXT NOT NULL,
  parent_branch_id TEXT,
  fork_parent_local_seq INTEGER,
  head_local_seq INTEGER NOT NULL DEFAULT 1,
  head_commit_id TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','archived','merged')),
  created_at TEXT NOT NULL,
  UNIQUE(space_id, name),
  CHECK((parent_branch_id IS NULL AND fork_parent_local_seq IS NULL) OR (parent_branch_id IS NOT NULL AND fork_parent_local_seq >= 1))
) STRICT;
CREATE INDEX idx_branches_space ON branches(space_id);

CREATE TABLE space_commits (
  commit_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  branch_id TEXT NOT NULL,
  local_seq INTEGER NOT NULL CHECK(local_seq > 0),
  space_seq INTEGER NOT NULL CHECK(space_seq > 0),
  parent_commit_id TEXT,
  committed_at TEXT NOT NULL,
  author_principal_id TEXT NOT NULL,
  actor_agent_id TEXT,
  reason TEXT NOT NULL,
  policy_version TEXT NOT NULL DEFAULT '1',
  prev_hash TEXT,
  batch_hash TEXT NOT NULL,
  UNIQUE(space_id, branch_id, local_seq),
  UNIQUE(space_id, space_seq),
  CHECK(prev_hash IS NULL OR (length(prev_hash) = 71 AND prev_hash GLOB 'sha256:[0-9a-f]*')),
  CHECK(length(batch_hash) = 71 AND batch_hash GLOB 'sha256:[0-9a-f]*')
) STRICT;
CREATE INDEX idx_commits_branch_seq ON space_commits(space_id, branch_id, local_seq);

CREATE TABLE tags (
  space_id TEXT NOT NULL,
  tag_name TEXT NOT NULL,
  commit_id TEXT NOT NULL,
  branch_id TEXT,
  created_by TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (space_id, tag_name)
) STRICT;

CREATE TABLE entities (
  entity_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  entity_type TEXT NOT NULL,
  canonical_name TEXT NOT NULL,
  normalized_name TEXT NOT NULL,
  profile_revision_id TEXT,
  merged_into_entity_id TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(space_id, entity_type, normalized_name)
) STRICT;

CREATE TABLE entity_aliases (
  space_id TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  normalized_alias TEXT NOT NULL,
  PRIMARY KEY (space_id, entity_id, normalized_alias)
) STRICT;

CREATE TABLE entity_keys (
  space_id TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  key_type TEXT NOT NULL,
  normalized_value TEXT NOT NULL,
  PRIMARY KEY (space_id, entity_id, key_type, normalized_value)
) STRICT;

CREATE TABLE episodes (
  episode_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  session_id TEXT,
  actor_id TEXT NOT NULL,
  experiencer_id TEXT NOT NULL,
  subject_ids_json TEXT NOT NULL DEFAULT '[]',
  source_kind TEXT NOT NULL,
  trust_tier TEXT NOT NULL,
  modality TEXT NOT NULL,
  polarity TEXT NOT NULL,
  reference_time TEXT NOT NULL,
  occurred_from TEXT NOT NULL,
  occurred_to TEXT,
  time_precision TEXT NOT NULL,
  time_zone TEXT,
  time_text TEXT,
  content_json TEXT,
  content_sha256 TEXT,
  blob_sha256 TEXT,
  blob_bytes INTEGER,
  sensitivity TEXT NOT NULL DEFAULT 'none',
  retention_until TEXT,
  legal_hold INTEGER NOT NULL DEFAULT 0 CHECK(legal_hold IN (0, 1)),
  erased_at TEXT,
  import_batch_id TEXT,
  commit_id TEXT,
  local_seq INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_episodes_space_time ON episodes(space_id, occurred_from DESC);
CREATE INDEX idx_episodes_session ON episodes(space_id, session_id);

CREATE TABLE assertion_revisions (
  revision_id TEXT PRIMARY KEY,
  assertion_id TEXT NOT NULL,
  space_id TEXT NOT NULL,
  slot_id TEXT,
  subject_entity_id TEXT NOT NULL,
  predicate_id TEXT NOT NULL,
  object_entity_id TEXT,
  object_value_json TEXT,
  scope_json TEXT NOT NULL DEFAULT '{}',
  scope_hash TEXT NOT NULL,
  valid_from TEXT NOT NULL,
  valid_to TEXT,
  time_precision TEXT NOT NULL,
  time_text TEXT,
  reference_time TEXT NOT NULL,
  modality TEXT NOT NULL,
  polarity TEXT NOT NULL,
  confidence REAL NOT NULL CHECK(confidence BETWEEN 0 AND 1),
  initial_status TEXT NOT NULL,
  epistemic_origin TEXT NOT NULL,
  source_committed_at TEXT,
  import_batch_id TEXT,
  created_at TEXT NOT NULL,
  CHECK((object_entity_id IS NOT NULL) <> (object_value_json IS NOT NULL)),
  CHECK(valid_to IS NULL OR valid_to > valid_from)
) STRICT;
CREATE INDEX idx_rev_subject_pred ON assertion_revisions(space_id, subject_entity_id, predicate_id, valid_from);
CREATE INDEX idx_rev_assertion ON assertion_revisions(assertion_id, created_at DESC);

CREATE TABLE branch_assertion_events (
  space_id TEXT NOT NULL,
  branch_id TEXT NOT NULL,
  assertion_id TEXT NOT NULL,
  event_seq INTEGER NOT NULL CHECK(event_seq > 0),
  revision_id TEXT,
  state TEXT NOT NULL CHECK(state IN ('active','corroborated','contested','disputed','superseded','retracted','candidate')),
  commit_id TEXT NOT NULL,
  tx_from TEXT NOT NULL,
  PRIMARY KEY (space_id, branch_id, assertion_id, event_seq),
  CHECK((state = 'retracted' AND revision_id IS NULL) OR (state <> 'retracted' AND revision_id IS NOT NULL))
) STRICT;
CREATE INDEX idx_bae_branch_assertion_seq ON branch_assertion_events(space_id, branch_id, assertion_id, event_seq DESC);

CREATE TABLE evidence_links (
  evidence_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  revision_id TEXT NOT NULL,
  episode_id TEXT NOT NULL,
  role TEXT NOT NULL CHECK(role IN ('supports', 'contradicts')),
  span_start INTEGER,
  span_end INTEGER,
  quote_sha256 TEXT,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_evl_rev ON evidence_links(space_id, revision_id);
CREATE INDEX idx_evl_ep ON evidence_links(space_id, episode_id);

CREATE TABLE revision_links (
  from_revision_id TEXT NOT NULL,
  to_revision_id TEXT NOT NULL,
  link_type TEXT NOT NULL CHECK(link_type IN ('SUPERSEDES','CONTRADICTS','CORROBORATES','DERIVED_FROM','DUPLICATE_OF','SPECIALIZES','EXCEPTION_TO')),
  created_by TEXT NOT NULL,
  created_at TEXT NOT NULL,
  space_id TEXT NOT NULL,
  PRIMARY KEY (from_revision_id, to_revision_id, link_type)
) STRICT;

CREATE TABLE observations (
  space_id TEXT NOT NULL,
  observation_id TEXT NOT NULL,
  version_seq INTEGER NOT NULL CHECK(version_seq >= 1),
  revision_id TEXT NOT NULL,
  statement TEXT NOT NULL,
  supporting_revision_ids_json TEXT NOT NULL DEFAULT '[]',
  contradicting_revision_ids_json TEXT NOT NULL DEFAULT '[]',
  root_episode_ids_json TEXT NOT NULL DEFAULT '[]',
  root_proof_count INTEGER NOT NULL DEFAULT 0,
  confidence REAL NOT NULL DEFAULT 0.5 CHECK(confidence BETWEEN 0 AND 1),
  valid_from TEXT NOT NULL,
  valid_to TEXT,
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','weakened','disputed','superseded')),
  covered_commit_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (space_id, observation_id, version_seq)
) STRICT;

CREATE TABLE origin_identity_map (
  space_id TEXT NOT NULL,
  origin_namespace TEXT NOT NULL,
  source_space_id TEXT NOT NULL,
  source_id TEXT NOT NULL,
  target_id TEXT NOT NULL,
  item_kind TEXT NOT NULL,
  mapped_at TEXT NOT NULL,
  PRIMARY KEY (space_id, origin_namespace, source_space_id, source_id)
) STRICT;

CREATE TABLE procedures (
  space_id TEXT NOT NULL,
  procedure_id TEXT NOT NULL,
  name TEXT NOT NULL,
  current_version_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (space_id, procedure_id),
  UNIQUE (space_id, name)
) STRICT;

CREATE TABLE procedure_versions (
  procedure_version_id TEXT PRIMARY KEY,
  procedure_id TEXT NOT NULL,
  space_id TEXT NOT NULL,
  version_seq INTEGER NOT NULL CHECK(version_seq >= 1),
  name TEXT NOT NULL,
  display_description TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('case','rule','workflow','skill_package')),
  status TEXT NOT NULL CHECK(status IN ('candidate','validating','shadow','active','deprecated','rejected','quarantined')),
  risk_tier TEXT NOT NULL CHECK(risk_tier IN ('read_only','state_changing','external_comm','privileged')),
  origin_trust_tier TEXT NOT NULL CHECK(origin_trust_tier IN (
    'owner_verified','authoritative_system','trusted_first_party',
    'verified_tool','peer_agent','external_untrusted'
  )),
  target_role TEXT NOT NULL DEFAULT 'any' CHECK(target_role IN ('orchestrator','executor','any')),
  scope_json TEXT NOT NULL DEFAULT '{}',
  rule_json TEXT,
  workflow_json TEXT,
  skill_manifest_json TEXT,
  stats_json TEXT NOT NULL DEFAULT '{"helpful_root_count":0,"harmful_root_count":0,"exposure_count":0,"verified_runs":0}',
  derived_from_revision_ids_json TEXT NOT NULL DEFAULT '[]',
  derived_from_episode_ids_json TEXT NOT NULL DEFAULT '[]',
  created_by TEXT NOT NULL,
  activation_json TEXT,
  valid_from TEXT NOT NULL,
  valid_to TEXT,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_pv_status ON procedure_versions(space_id, status, name);

CREATE TABLE proposals (
  proposal_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'approved', 'rejected', 'applied', 'expired')),
  target_branch_id TEXT,
  base_commit_id TEXT,
  payload_json TEXT NOT NULL DEFAULT '{}',
  diff_json TEXT NOT NULL DEFAULT '{}',
  created_by TEXT NOT NULL,
  created_at TEXT NOT NULL,
  resolved_at TEXT
) STRICT;

CREATE TABLE conflict_sets (
  space_id TEXT NOT NULL,
  conflict_id TEXT PRIMARY KEY,
  slot_id TEXT,
  status TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open', 'resolved', 'superseded')),
  policy_reason_code TEXT NOT NULL,
  resolution_note TEXT,
  resolved_by TEXT,
  subject_entity_id TEXT,
  predicate_id TEXT,
  created_at TEXT NOT NULL,
  resolved_at TEXT
) STRICT;

CREATE TABLE conflict_members (
  space_id TEXT NOT NULL,
  conflict_id TEXT NOT NULL,
  revision_id TEXT NOT NULL,
  stance TEXT NOT NULL CHECK(stance IN ('proposed_value', 'incumbent_value', 'counter_evidence')),
  PRIMARY KEY (space_id, conflict_id, revision_id)
) STRICT;

CREATE TABLE feedback_records (
  feedback_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  task_run_id TEXT NOT NULL,
  verdict TEXT NOT NULL,
  item_ids_json TEXT NOT NULL DEFAULT '[]',
  procedure_version_ids_json TEXT NOT NULL DEFAULT '[]',
  outcome_score REAL,
  note TEXT,
  created_by TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_feedback_run ON feedback_records(space_id, task_run_id);

CREATE TABLE context_blocks (
  block_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  scope TEXT NOT NULL CHECK(scope IN ('session', 'branch', 'space')),
  session_id TEXT,
  label TEXT NOT NULL,
  content TEXT NOT NULL,
  token_limit INTEGER NOT NULL CHECK(token_limit > 0),
  pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0, 1)),
  write_policy TEXT NOT NULL DEFAULT 'owner_only' CHECK(write_policy IN ('owner_only', 'agents_with_grant', 'consolidator_read_only')),
  version INTEGER NOT NULL DEFAULT 1 CHECK(version >= 1),
  updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX context_blocks_label_scope_idx ON context_blocks(space_id, label, scope, session_id);

CREATE TABLE collections (
  space_id TEXT NOT NULL,
  collection_id TEXT PRIMARY KEY,
  parent_id TEXT,
  name TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE item_collections (
  space_id TEXT NOT NULL,
  collection_id TEXT NOT NULL,
  item_kind TEXT NOT NULL,
  item_id TEXT NOT NULL,
  PRIMARY KEY (space_id, collection_id, item_kind, item_id)
) STRICT;

CREATE TABLE embeddings (
  item_kind TEXT NOT NULL,
  item_id TEXT NOT NULL,
  model_profile_id TEXT NOT NULL,
  model_fingerprint TEXT NOT NULL,
  dim INTEGER NOT NULL,
  vector_le_f32 BLOB NOT NULL,
  source_text_sha256 TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (item_kind, item_id, model_profile_id)
) STRICT;
CREATE INDEX idx_emb_profile ON embeddings(model_profile_id, model_fingerprint, dim);

CREATE TABLE search_docs (
  doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
  item_kind TEXT NOT NULL,
  item_id TEXT NOT NULL,
  title_terms TEXT NOT NULL,
  body_terms TEXT NOT NULL,
  UNIQUE (item_kind, item_id)
) STRICT;

CREATE VIRTUAL TABLE items_fts USING fts5(
  title_terms,
  body_terms,
  content = 'search_docs',
  content_rowid = 'doc_id',
  tokenize = 'unicode61'
);

CREATE TABLE context_packs (
  pack_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  requester_principal_id TEXT NOT NULL,
  snapshot_commits_json TEXT NOT NULL,
  budget_tokens INTEGER NOT NULL,
  item_refs_json TEXT NOT NULL,
  trace_blob_sha256 TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE retrieval_traces (
  pack_id TEXT NOT NULL,
  space_id TEXT NOT NULL,
  trace_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (pack_id, space_id)
) STRICT;

CREATE TABLE jobs (
  job_id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  status TEXT NOT NULL CHECK(status IN ('queued','running','succeeded','failed','cancelled','retry_wait','partial')),
  dedupe_key TEXT NOT NULL DEFAULT '',
  run_after TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 0,
  max_attempts INTEGER NOT NULL DEFAULT 5,
  input_json TEXT NOT NULL DEFAULT '{}',
  checkpoint_json TEXT,
  lease_expires_at TEXT,
  last_error TEXT,
  updated_at TEXT NOT NULL,
  created_at TEXT NOT NULL,
  UNIQUE (space_id, kind, dedupe_key)
) STRICT;
CREATE INDEX idx_jobs_claim ON jobs(status, run_after);

CREATE TABLE audit_log (
  audit_seq INTEGER PRIMARY KEY AUTOINCREMENT,
  tenant_id TEXT NOT NULL,
  actor_principal_id TEXT NOT NULL,
  action TEXT NOT NULL,
  space_id TEXT,
  target_type TEXT,
  target_id TEXT,
  decision TEXT NOT NULL,
  request_hash TEXT,
  prev_hash TEXT,
  hash TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE import_plans (
  import_plan_id TEXT PRIMARY KEY,
  plan_hash TEXT NOT NULL,
  package_sha256 TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'planned',
  plan_json TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  created_at TEXT NOT NULL,
  completed_at TEXT
) STRICT;

CREATE TABLE mounts (
  space_id TEXT NOT NULL,
  mount_id TEXT PRIMARY KEY,
  mount_profile_id TEXT NOT NULL,
  name TEXT NOT NULL,
  spec_json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active',
  created_at TEXT NOT NULL,
  revoked_at TEXT
) STRICT;

CREATE TABLE idempotency_keys (
  space_id TEXT NOT NULL,
  idem_key TEXT NOT NULL,
  response_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (space_id, idem_key)
) STRICT;

CREATE TRIGGER trg_commits_no_update BEFORE UPDATE ON space_commits BEGIN SELECT RAISE(ABORT, 'space_commits is immutable'); END;
CREATE TRIGGER trg_commits_no_delete BEFORE DELETE ON space_commits BEGIN SELECT RAISE(ABORT, 'space_commits is immutable'); END;

CREATE TRIGGER trg_revisions_no_update BEFORE UPDATE ON assertion_revisions BEGIN SELECT RAISE(ABORT, 'assertion_revisions is immutable'); END;
CREATE TRIGGER trg_revisions_no_delete BEFORE DELETE ON assertion_revisions BEGIN SELECT RAISE(ABORT, 'assertion_revisions is immutable'); END;

CREATE TRIGGER trg_bae_no_update BEFORE UPDATE ON branch_assertion_events BEGIN SELECT RAISE(ABORT, 'branch_assertion_events is append-only'); END;
CREATE TRIGGER trg_bae_no_delete BEFORE DELETE ON branch_assertion_events BEGIN SELECT RAISE(ABORT, 'branch_assertion_events is append-only'); END;

CREATE TRIGGER trg_evl_no_update BEFORE UPDATE ON evidence_links BEGIN SELECT RAISE(ABORT, 'evidence_links is immutable'); END;
CREATE TRIGGER trg_evl_no_delete BEFORE DELETE ON evidence_links BEGIN SELECT RAISE(ABORT, 'evidence_links is immutable'); END;

CREATE TRIGGER trg_rl_no_update BEFORE UPDATE ON revision_links BEGIN SELECT RAISE(ABORT, 'revision_links is immutable'); END;
CREATE TRIGGER trg_rl_no_delete BEFORE DELETE ON revision_links BEGIN SELECT RAISE(ABORT, 'revision_links is immutable'); END;

CREATE TRIGGER trg_audit_no_update BEFORE UPDATE ON audit_log BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TRIGGER trg_audit_no_delete BEFORE DELETE ON audit_log BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;

CREATE TRIGGER trg_episodes_no_delete BEFORE DELETE ON episodes BEGIN SELECT RAISE(ABORT, 'episodes cannot be deleted; use erase tombstone'); END;
CREATE TRIGGER trg_episodes_erase_guard BEFORE UPDATE ON episodes BEGIN
  SELECT RAISE(ABORT, 'episode update forbidden: only one-way erase tombstone is allowed')
  WHERE NOT (
    OLD.erased_at IS NULL
    AND OLD.legal_hold = 0
    AND NEW.erased_at IS NOT NULL
    AND NEW.content_json IS NULL
    AND NEW.content_sha256 IS NULL
    AND NEW.blob_sha256 IS NULL
    AND NEW.blob_bytes IS NULL
    AND NEW.episode_id IS OLD.episode_id
    AND NEW.space_id IS OLD.space_id
    AND NEW.session_id IS OLD.session_id
    AND NEW.actor_id IS OLD.actor_id
    AND NEW.experiencer_id IS OLD.experiencer_id
    AND NEW.subject_ids_json IS OLD.subject_ids_json
    AND NEW.source_kind IS OLD.source_kind
    AND NEW.trust_tier IS OLD.trust_tier
    AND NEW.modality IS OLD.modality
    AND NEW.polarity IS OLD.polarity
    AND NEW.reference_time IS OLD.reference_time
    AND NEW.occurred_from IS OLD.occurred_from
    AND NEW.occurred_to IS OLD.occurred_to
    AND NEW.time_precision IS OLD.time_precision
    AND NEW.legal_hold IS OLD.legal_hold
    AND NEW.created_at IS OLD.created_at
  );
END;
"#;

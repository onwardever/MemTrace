export const ALL_SCOPES = [
  'memory:read',
  'memory:write',
  'memory:policy',
  'memory:export',
  'memory:grant',
  'memory:erase',
  'memory:admin',
] as const;
export type ScopeName = (typeof ALL_SCOPES)[number];

export const CHANNELS = ['bm25', 'dense', 'time', 'graph'] as const;
export type Channel = (typeof CHANNELS)[number];

export const MEMORY_TYPES = ['episodic', 'semantic', 'procedural', 'context_block', 'observation', 'profile_page'] as const;
export type MemoryType = (typeof MEMORY_TYPES)[number];

export const SPACE_KINDS = [
  'user_profile',
  'agent_experience',
  'domain_knowledge',
  'project_context',
  'skill_library',
  'shared_brain',
] as const;
export type SpaceKind = (typeof SPACE_KINDS)[number];

export const ASSERTION_STATES = [
  'active',
  'corroborated',
  'contested',
  'disputed',
  'superseded',
  'retracted',
  'candidate',
] as const;

export const SPACE_KIND_LABELS: Record<string, string> = {
  user_profile: '用户画像',
  agent_experience: '智能体经历',
  domain_knowledge: '领域知识',
  project_context: '项目上下文',
  skill_library: '技能库',
  shared_brain: '共享大脑',
};

export interface SpaceItem {
  space_id: string;
  tenant_id: string;
  owner_principal_id: string;
  space_kind: string;
  default_branch_id?: string | null;
  write_epoch?: number;
  acl_epoch?: number;
  change_seq?: number;
  last_commit_at?: string | null;
  created_at?: string;
  policy_config?: Record<string, unknown>;
}

export interface OidcPublicConfig {
  enabled: boolean;
  issuer: string;
  client_id: string;
  scopes: string;
}

export interface PublicConfig {
  console_enabled: boolean;
  token_login_enabled: boolean;
  oidc: OidcPublicConfig | null;
}

export interface MetaResponse {
  server_version: string;
  api_contract_version: number;
  ui: {
    enabled: boolean;
    build_version: string;
    min_api_contract_version: number;
    bundle_present: boolean;
  };
  auth: {
    principal_id: string;
    agent_id: string;
    tenant_id: string;
    token_scopes: string[];
    all_scopes: string[];
    persona_transfer_authorized: boolean;
    is_local_owner_token: boolean;
    oidc: OidcPublicConfig | null;
  };
  features: {
    transfer_enabled: boolean;
    jwt_enabled: boolean;
    background_worker_enabled: boolean;
    mcp_apps_enabled: boolean;
  };
  limits: {
    default_page_size: number;
    max_page_size: number;
    tool_input_max_bytes: number;
  };
  endpoints: {
    mcp_url: string;
    public_base_url: string;
  };
}

export interface Citation {
  episode_id: string;
  span_start?: number;
  span_end?: number;
  quote?: string;
}

export interface ContextItem {
  uri: string;
  space_id: string;
  revision_id?: string;
  item_kind: string;
  text: string;
  score?: number;
  status?: string;
  trust_tier?: string;
  modality?: string;
  polarity?: string;
  confidence?: number;
  valid_interval?: { from?: string; to?: string | null } | Record<string, unknown>;
  experiencer_id?: string;
  procedure_version_id?: string;
  binding_status?: string;
  citations?: Citation[];
  channel_ranks?: Record<string, number>;
}

export type ContextSectionKey = 'core_blocks' | 'procedures' | 'profile_pages' | 'facts' | 'episodes';

export interface ContextSection {
  section: ContextSectionKey;
  items: ContextItem[];
}

export interface SnapshotCommit {
  space_id: string;
  branch_id: string;
  commit_id: string;
  local_seq: number;
}

export interface ContextOutput {
  pack_id: string;
  text: string;
  sections: ContextSection[];
  snapshot_commits: SnapshotCommit[];
  causal_token: string;
  budget_tokens: number;
  used_tokens: number;
  partial: boolean;
  warnings: string[];
}

export interface RecallOutput {
  results: ContextItem[];
  snapshot_commits: SnapshotCommit[];
  partial: boolean;
  underfilled?: boolean;
  causal_token?: string;
}

export interface EffectiveAccess {
  principal_id: string;
  space_id: string;
  effective_scopes: string[];
  persona_transfer_authorized: boolean;
}

export interface TraceItem {
  id?: string;
  uri?: string;
  item_kind?: string;
  section?: string;
  included: boolean;
  exclude_reason?: string;
  score?: number;
  channels?: Record<string, number>;
}

export interface TraceData {
  pack_id?: string;
  query?: string;
  used_tokens?: number;
  budget_tokens?: number;
  items?: TraceItem[];
  [key: string]: unknown;
}

export interface WhyRecalledRecord {
  pack_id: string;
  trace: TraceData;
}

export interface EpisodeSummary {
  episode_id: string;
  session_id?: string | null;
  actor_id: string;
  experiencer_id: string;
  subject_ids?: string[];
  source_kind: string;
  trust_tier: string;
  modality: string;
  polarity: string;
  sensitivity: string;
  reference_time: string;
  occurred_from: string;
  occurred_to?: string | null;
  time_precision: string;
  preview_text?: string | null;
  content_format: string;
  erased_at?: string | null;
  legal_hold: boolean;
  import_batch_id?: string | null;
  created_at: string;
}

export interface EpisodeDetail extends EpisodeSummary {
  space_id: string;
  time_zone?: string | null;
  time_text?: string | null;
  content: { inline_text?: string; inline_json?: unknown } | null;
  blob_sha256?: string | null;
  blob_bytes?: number | null;
  content_sha256?: string | null;
  retention_until?: string | null;
  refs?: {
    evidence_count: number;
    revision_ids: string[];
    evidence: { revision_id: string; role: string; span_start?: number | null; span_end?: number | null }[];
  };
}

export interface AssertionRow {
  revision_id: string;
  assertion_id: string;
  subject_entity_id: string;
  subject_name?: string | null;
  subject_type?: string | null;
  predicate_id: string;
  object_entity_id?: string | null;
  object_name?: string | null;
  object_value: unknown;
  effective_state: string;
  initial_status: string;
  valid_from: string;
  valid_to?: string | null;
  confidence: number;
  epistemic_origin: string;
  modality?: string;
  polarity?: string;
  supports_count?: number;
  contradicts_count?: number;
  created_at: string;
}

export interface AssertionRevision {
  revision_id: string;
  assertion_id: string;
  subject_entity_id: string;
  subject_name?: string | null;
  predicate_id: string;
  object_entity_id?: string | null;
  object_name?: string | null;
  object_value: unknown;
  scope?: Record<string, unknown>;
  valid_from: string;
  valid_to?: string | null;
  time_precision?: string;
  reference_time?: string;
  modality?: string;
  polarity?: string;
  confidence: number;
  initial_status: string;
  epistemic_origin: string;
  created_at: string;
}

export interface AssertionDetail {
  assertion_id: string;
  branch_id: string;
  effective_state: string;
  current_revision_id?: string | null;
  subject_entity_id: string;
  subject_name?: string | null;
  predicate_id: string;
  revisions: AssertionRevision[];
  links: {
    from_revision_id: string;
    to_revision_id: string;
    link_type: string;
    created_by: string;
    created_at: string;
  }[];
  conflict_memberships: {
    conflict_id: string;
    revision_id: string;
    stance: string;
    status: string;
    policy_reason_code: string;
  }[];
}

export interface ProcedureStats {
  helpful_root_count?: number;
  harmful_root_count?: number;
  exposure_count?: number;
  verified_runs?: number;
}

export interface ProcedureRow {
  procedure_id: string;
  name: string;
  current_version_id?: string | null;
  procedure_version_id: string;
  version_seq: number;
  display_description: string;
  kind: string;
  status: string;
  risk_tier: string;
  origin_trust_tier: string;
  target_role: string;
  stats: ProcedureStats;
  valid_from: string;
  valid_to?: string | null;
  created_at: string;
}

export interface ProcedureVersionFull {
  procedure_version_id: string;
  version_seq: number;
  name: string;
  display_description: string;
  kind: string;
  status: string;
  risk_tier: string;
  origin_trust_tier: string;
  target_role: string;
  scope?: Record<string, unknown>;
  rule?: unknown;
  workflow?: unknown;
  skill_manifest?: unknown;
  stats: ProcedureStats;
  derived_from_revision_ids?: string[];
  derived_from_episode_ids?: string[];
  created_by: string;
  activation?: unknown;
  valid_from: string;
  valid_to?: string | null;
  created_at: string;
}

export interface ProcedureDetail {
  procedure_id: string;
  name: string;
  current_version_id?: string | null;
  created_at: string;
  current: ProcedureVersionFull | null;
  versions: { procedure_version_id: string; version_seq: number; status: string; risk_tier: string; created_by: string; created_at: string }[];
  version_details: ProcedureVersionFull[];
  related_proposals: { proposal_id: string; kind: string; status: string; created_by: string; created_at: string }[];
}

export interface BranchRow {
  branch_id: string;
  name: string;
  parent_branch_id?: string | null;
  head_local_seq: number;
  head_commit_id?: string | null;
  last_commit_at?: string | null;
  status: string;
  created_at: string;
}

export interface BranchesResponse {
  default_branch_id?: string | null;
  branches: BranchRow[];
  tags: { tag_name: string; commit_id: string; created_by: string }[];
}

export interface SpaceSummary {
  space_id: string;
  branch_id?: string | null;
  head_local_seq?: number | null;
  last_commit_at?: string | null;
  open_conflicts: number;
  pending_proposals: number;
  my_active_mounts: number;
  jobs_by_status: Record<string, number>;
  latest_commit?: {
    commit_id: string;
    branch_id: string;
    local_seq: number;
    committed_at: string;
    reason: string;
    author_principal_id: string;
  } | null;
}

export interface ProposalItem {
  proposal_id: string;
  kind: string;
  status: string;
  target_branch_id?: string | null;
  base_commit_id?: string | null;
  payload: Record<string, unknown>;
  diff: Record<string, unknown> | unknown;
  created_by: string;
  created_at: string;
}

export interface JobItem {
  job_id: string;
  kind: string;
  status: string;
  attempt: number;
  max_attempts: number;
  checkpoint: unknown;
  run_after: string;
  lease_owner?: string | null;
  lease_expires_at?: string | null;
  updated_at: string;
}

export interface CommitRecord {
  commit_id: string;
  branch_id: string;
  local_seq: number;
  space_seq: number;
  committed_at: string;
  reason: string;
  author_principal_id?: string;
  actor_agent_id?: string | null;
  parent_commit_id?: string | null;
}

export interface ProvenanceRecord {
  revision_id: string;
  episode_id: string;
  role: string;
  trust_tier: string;
  experiencer_id: string;
  span_start?: number;
  span_end?: number;
  quote?: string;
  quote_sha256?: string;
}

export interface Paginated<T> {
  items: T[];
  next_cursor?: string | null;
  limit?: number;
}

export interface ContextBlockItem {
  block_id: string;
  space_id: string;
  scope: string;
  session_id?: string;
  label: string;
  content: string;
  token_limit: number;
  pinned: boolean;
  write_policy: string;
  version: number;
  updated_at: string;
}

export interface MountListItem {
  mount_id: string;
  mode: string;
  space_id: string;
  branch_id?: string;
  expires_at: string;
}

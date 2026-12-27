import type { TextSegment } from '../../shared-ui/highlight';

export interface StatusInfo {
  space_id: string;
  episodes: number;
  erased_episodes: number;
  revisions: number;
  skills: number;
  open_conflicts: number;
  pending_proposals: number;
  suggestions_badge: number;
  active_jobs: number;
  vector_count: number;
  missing_vectors_estimate: number;
  embedding_profile: {
    model_profile_id?: string | null;
    provider?: string | null;
    model_name?: string | null;
    dim?: number | null;
    fingerprint_sha256?: string;
  };
  redact_secrets: boolean;
  sqlite_version: string;
  read_only: boolean;
}

export interface TimelineItem {
  id: string;
  assertion_id?: string;
  item_kind: string;
  kind_label?: string;
  text: string;
  actor_id?: string;
  source_kind?: string;
  trust_tier?: string;
  modality?: string;
  occurred_at?: string;
  created_at?: string;
  status?: string;
  confidence?: number;
  predicate_id?: string;
  valid_from?: string;
  space_id?: string;
}

export interface SearchResultItem {
  uri: string;
  space_id: string;
  item_kind: string;
  kind_label?: string;
  text: string;
  score?: number;
  status?: string;
  trust_tier?: string;
  modality?: string;
  confidence?: number;
  revision_id?: string;
  procedure_version_id?: string;
  source_episode_id?: string;
  source_created_at?: string;
  source_actor?: string;
  channel_ranks?: Record<string, number>;
  segments: TextSegment[];
}

export interface EvidenceItem {
  episode_id: string;
  erased: boolean;
  created_at: string;
  span_start?: number | null;
  span_end?: number | null;
  quote_sha256?: string | null;
  text?: string | null;
  revision_id?: string;
}

export interface RevisionItem {
  revision_id: string;
  text: string;
  valid_from?: string;
  valid_to?: string | null;
  confidence?: number;
  status?: string;
  created_at: string;
  epistemic_origin?: string;
}

export interface ItemDetail {
  kind: string;
  id: string;
  text?: string | null;
  erased?: boolean;
  actor_id?: string;
  source_kind?: string;
  trust_tier?: string;
  modality?: string;
  reference_time?: string;
  occurred_from?: string;
  valid_from?: string;
  valid_to?: string | null;
  created_at?: string;
  status?: string;
  subject_name?: string;
  predicate_id?: string;
  name?: string;
  display_description?: string;
  rule?: unknown;
  evidence?: EvidenceItem[];
  revisions?: RevisionItem[];
  links?: { from_revision_id: string; to_revision_id: string; link_type: string; created_at: string }[];
}

export interface SuggestionItem {
  kind: 'conflict' | 'proposal';
  id: string;
  proposal_kind?: string;
  title: string;
  subtitle?: string;
  text?: string;
  left_text?: string;
  right_text?: string;
  left_label?: string;
  right_label?: string;
  created_at?: string;
}

export interface ProbeData {
  query: string;
  tokens: string;
  channels: { channel: string; hits: number; top: { uri: string; text: string; score?: number }[] }[];
  pack: {
    pack_id: string;
    used_tokens: number;
    budget_tokens: number;
    partial: boolean;
    warnings: string[];
    text: string;
    trace_items: { id: string; uri?: string; item_kind?: string; section?: string; included: boolean; exclude_reason?: string; score?: number }[];
  };
}

export interface DoctorCheck {
  name: string;
  status: 'ok' | 'warn' | 'error';
  detail: string;
}

export interface SpaceInfo {
  space_id: string;
  name: string;
  space_kind: string;
  default_branch_id?: string | null;
  created_at: string;
  episode_count: number;
  revision_count: number;
}

export interface McpConfigStatus {
  config_path: string;
  file_exists: boolean;
  already_configured: boolean;
  memtrace_keys: string[];
  other_server_count: number;
  other_server_names: string[];
  parse_error: string | null;
}

export interface McpHostPreview {
  host: string;
  host_display_name: string;
  scenario: string;
  mode: string;
  read_only: boolean;
  merge_key: 'mcpServers' | 'servers' | string;
  uses_servers_key_not_mcpservers: boolean;
  server_key: string;
  entry: Record<string, unknown>;
  config_object: Record<string, unknown>;
  config_text: string;
  target_file_path: string;
  target_file_name: string;
  placement_hint: string;
  format_source_url: string;
  supports_cli_add: boolean;
  cli_command: string | null;
  cli_command_argv: string[] | null;
  mcp_http_url: string;
  http_auth_hint: string;
  bearer_token: string;
  status: McpConfigStatus;
}

export interface McpConfigAllResponse {
  hosts: McpHostPreview[];
  mcp_http_url: string;
  server_token_path: string;
  data_dir: string;
  exe_path: string;
}

export interface McpApplyResult {
  applied: boolean;
  host?: string;
  config_path: string;
  backup_path: string | null;
  other_mcp_servers_preserved: string[];
  message: string;
}

export interface SelfCheckResult {
  ok: boolean;
  tool_count?: number;
  elapsed_ms: number;
  recall_ok?: boolean;
  command?: string;
  args?: string[];
  tools?: string[];
  message: string;
  error_stage?: string;
  detail?: string;
  stderr_tail?: string;
}

export interface BackupItem {
  file_name: string;
  path: string;
  size_bytes: number;
  modified_at: string;
  kind: 'snapshot' | 'pre_migrate' | 'pre_restore' | 'other' | string;
  quick_check?: string;
}

export interface BackupListResponse {
  backups: BackupItem[];
  keep_count: number;
}

export interface BackupCreateResponse {
  status: string;
  snapshot: { file_name: string; size_bytes: number; quick_check: string; created_at: string; kind: string };
  keep_count: number;
  rotated_removed: number;
  backups: BackupItem[];
  note: string;
}

export interface RestoreCheckReport {
  path: string;
  ok: boolean;
  integrity_check: string;
  foreign_key_violations: number;
  user_version: number;
  expected_user_version: number;
  sqlite_version: string;
  trigger_count: number;
  counts: Record<string, number>;
  checked_at: string;
}

export interface MarkdownExportResponse {
  status: string;
  export_dir: string;
  archive_name: string;
  archive_size_bytes: number;
  non_erased_count: number;
  tombstone_count: number;
  file_count: number;
  note: string;
}

export interface SigningKeyInfo {
  key_id: string;
  public_key_pem: string;
  key_fingerprint_sha256: string;
  private_key_hint: string;
}

export interface VectorRestoreInfo {
  mode?: string;
  reuse_items?: number;
  reused_vectors?: number;
  reembed_items?: number;
  reembed_planned_total?: number;
  reembedded_sync?: number;
  enqueued_jobs?: number;
  llm_extract_calls?: number;
}

export interface ExportMtraceResponse {
  status: string;
  file_name: string;
  download_name: string;
  size_bytes: number;
  package_sha256: string;
  encrypted: boolean;
  use_zstd: boolean;
  signed: boolean;
  signer_key_id: string;
  signer_public_key_pem: string;
  vector_export_mode: string;
  vector_note: string;
  record_counts: Record<string, number>;
  warnings: string[];
  origin_namespace: string;
  source_space_id: string;
  note: string;
}

export interface ImportPlanResponse {
  status: string;
  import_plan_id: string;
  plan_hash: string;
  report: {
    target_space_id: string;
    target_branch_id?: string;
    conflict_policy?: string;
    expected_base_local_seq?: number;
    vector_restore: VectorRestoreInfo;
    skills_to_candidate?: number;
    skills_imported_default_status?: string;
    record_counts?: Record<string, number>;
    signer?: { type: string; key_id: string; public_key_pem: string };
    warnings?: string[];
    expires_at?: string;
    created_at?: string;
    origin_namespace?: string;
  };
}

export interface ImportReceiptResponse {
  status: string;
  import_plan_id: string;
  plan_hash: string;
  report: {
    target_space_id: string;
    target_branch_id?: string;
    import_commit_id?: string;
    inserted?: Record<string, number>;
    origin_identity_map_rows?: number;
    origin_identity_map_verified?: boolean;
    vector_restore?: VectorRestoreInfo;
    skills_imported_status?: string;
    skills_imported_candidate_count?: number;
    idempotent_replay?: boolean;
  };
}

export interface ReembedProgressResponse {
  space_id: string;
  jobs_by_status: Record<string, number>;
  jobs_pending_total: number;
  active_jobs_all_spaces: number;
  vectors_current_profile: number;
  items_total: number;
}

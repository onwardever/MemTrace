export interface MemTraceClientOptions {
  baseUrl?: string;
  apiKey?: string | null;
  timeoutMs?: number;
  maxRetries?: number;
  autoIdempotency?: boolean;
  retryOnWriteFenced?: boolean;
  toolManifest?: Array<Record<string, unknown> | string> | (() => Array<Record<string, unknown> | string>) | null;
  defaultSpaceId?: string | null;
}

export interface RememberOutput {
  status: "committed" | "proposed" | "quarantined" | "duplicate_ignored" | "dry_run";
  deduplicated: boolean;
  episode_id?: string;
  commit_id?: string;
  space_seq?: number;
  proposal_id?: string;
  proposed_diff?: Array<Record<string, unknown>>;
  warnings?: string[];
}

export interface SnapshotCommit {
  space_id: string;
  branch_id: string;
  commit_id: string;
  local_seq: number;
}

export interface ContextItem {
  uri: string;
  space_id: string;
  item_kind: "episodic" | "semantic" | "procedural" | "context_block" | "observation" | "profile_page";
  text: string;
  score?: number;
  revision_id?: string;
  status?: string;
  trust_tier?: string;
  experiencer_id?: string;
}

export interface RecallOutput {
  results: ContextItem[];
  snapshot_commits: SnapshotCommit[];
  partial: boolean;
  underfilled?: boolean;
  causal_token?: string;
}

export interface ContextPack {
  pack_id: string;
  text: string;
  sections: Array<{ section: string; items: ContextItem[] }>;
  snapshot_commits: SnapshotCommit[];
  causal_token: string;
  budget_tokens: number;
  used_tokens: number;
  partial: boolean;
  warnings?: string[];
}

export interface TurnContext {
  contextText: string;
  packId: string;
  snapshotCommits: SnapshotCommit[];
  causalToken?: string;
  pack: ContextPack;
}

export class MemTraceError extends Error {
  status: number;
  code: string;
  payload: unknown;
  retryableHttp?: boolean;
  constructor(status: number, code: string, message: string, payload?: unknown);
}

export class MemTraceClient {
  constructor(options?: MemTraceClientOptions | string);
  baseUrl: string;
  apiKey: string | null;
  timeoutMs: number;
  maxRetries: number;

  callTool(toolName: string, args?: Record<string, unknown>, opts?: { idempotencyKey?: string }): Promise<Record<string, unknown>>;
  remember(content: string, opts?: Record<string, any>): Promise<RememberOutput>;
  recall(query: string, opts?: Record<string, any>): Promise<RecallOutput>;
  context(query: string, opts?: Record<string, any>): Promise<ContextPack>;
  correct(targetKind: string, mode: string, reason: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  feedback(verdict: string, taskRunId: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  procedure(action: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  mount(action: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  branch(action: string, spaceId: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  consolidate(target: string, mode: string, spaceId: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  conflict(action: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  inspect(kind: string, spaceId: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  transfer(action: string, fields?: Record<string, unknown>): Promise<Record<string, unknown>>;
  createSpace(spaceKind?: string, grantPrincipals?: Array<Record<string, unknown>>): Promise<{ space_id: string; branch_id: string }>;
  listSpaces(): Promise<{ spaces: Array<Record<string, unknown>> }>;
  grantSpace(spaceId: string, principal: string, scopes: string[]): Promise<{ granted: boolean }>;
  upsertContextBlock(opts: Record<string, any>): Promise<Record<string, unknown>>;
  beforeTurn(query: string, opts?: Record<string, any>): Promise<TurnContext>;
  afterTurn(userMessage: string, opts?: Record<string, any>): Promise<RememberOutput>;
}

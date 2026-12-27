// MemTrace TypeScript/JavaScript SDK — zero runtime dependencies (native fetch).
// Auto idempotency_key per logical write is reused across transport/5xx retries.

export class MemTraceError extends Error {
  constructor(status, code, message, payload = null) {
    super(`[${status}] ${code}: ${message}`);
    this.name = "MemTraceError";
    this.status = status;
    this.code = code;
    this.payload = payload;
  }
}

const WRITE_TOOLS = new Set(["memtrace_remember", "memtrace_correct"]);
const RETRYABLE_STATUS = new Set([429, 502, 503, 504]);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export class MemTraceClient {
  constructor(options = {}) {
    if (typeof options === "string") options = { baseUrl: options };
    this.baseUrl = String(options.baseUrl || "http://127.0.0.1:8765").replace(/\/+$/, "");
    this.apiKey = options.apiKey || null;
    this.timeoutMs = options.timeoutMs ?? 30000;
    this.maxRetries = options.maxRetries ?? 4;
    this.autoIdempotency = options.autoIdempotency ?? true;
    this.toolManifest = options.toolManifest || null;
    this.defaultSpaceId = options.defaultSpaceId || null;
    this.retryOnWriteFenced = options.retryOnWriteFenced ?? true;
  }

  _resolveToolManifest(override) {
    const src = override !== undefined && override !== null ? override : this.toolManifest;
    if (!src) return undefined;
    const items = typeof src === "function" ? src() : src;
    return items.map((t) => {
      if (typeof t === "string") return { name: t };
      const entry = { name: String(t.name) };
      for (const k of ["description", "input_schema", "server_id", "scopes"]) {
        if (t[k] !== undefined && t[k] !== null) entry[k] = t[k];
      }
      return entry;
    });
  }

  async _requestOnce(method, path, body, allowFencedRetry = false) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);
    try {
      const headers = { Accept: "application/json" };
      if (body !== undefined) headers["Content-Type"] = "application/json";
      if (this.apiKey) headers.Authorization = `Bearer ${this.apiKey}`;
      const resp = await fetch(`${this.baseUrl}${path}`, {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: controller.signal,
      });
      const text = await resp.text();
      let payload = {};
      if (text) {
        try {
          payload = JSON.parse(text);
        } catch {
          payload = { raw: text };
        }
      }
      if (!resp.ok) {
        const code = String(payload.code || payload.error || `HTTP_${resp.status}`);
        const msg = payload.public_message || payload.message || `HTTP ${resp.status}`;
        const latest = payload.latest && typeof payload.latest === "object" ? payload.latest : null;
        const staleRoFence = code === "MTX-WRITE-FENCED" && (!latest || latest.state === "read_only");
        const retryable =
          RETRYABLE_STATUS.has(resp.status) ||
          payload.retryable === true ||
          code === "MTX-CAUSAL-LAG" ||
          (allowFencedRetry && this.retryOnWriteFenced && staleRoFence);
        if (retryable) {
          const err = new MemTraceError(resp.status, code, msg, payload);
          err.retryableHttp = true;
          throw err;
        }
        throw new MemTraceError(resp.status, code, msg, payload);
      }
      return payload;
    } finally {
      clearTimeout(timer);
    }
  }

  async _withRetries(fn, retryable = true) {
    for (let attempt = 0; ; attempt++) {
      try {
        return await fn();
      } catch (err) {
        const isRetryableHttp = Boolean(err && err.retryableHttp);
        const isNetwork =
          err instanceof TypeError ||
          err?.name === "AbortError" ||
          err?.name === "TimeoutError" ||
          err?.cause;
        if (!retryable || (!isRetryableHttp && !isNetwork) || attempt >= this.maxRetries) {
          if (err instanceof MemTraceError && !err.retryableHttp) throw err;
          if (err instanceof MemTraceError && attempt >= this.maxRetries) {
            throw new MemTraceError(err.status, err.code, `${err.message} (after retries)`, err.payload);
          }
          if (err instanceof MemTraceError) throw new MemTraceError(err.status, err.code, err.message, err.payload);
          throw new MemTraceError(0, "NETWORK_ERROR", `transport failure after retries: ${err?.message || err}`, null);
        }
        const delay = Math.min(50 * 2 ** attempt, 2000) + Math.floor(Math.random() * 30);
        await sleep(delay);
      }
    }
  }

  async callTool(toolName, args = {}, opts = {}) {
    const body = { ...args };
    const idem = opts.idempotencyKey ?? opts.idempotency_key;
    if (this.autoIdempotency && WRITE_TOOLS.has(toolName)) {
      if (idem) body.idempotency_key = idem;
      else if (!body.idempotency_key) body.idempotency_key = crypto.randomUUID();
    } else if (idem) {
      body.idempotency_key = idem;
    }
    const idemSafe = this.autoIdempotency || Boolean(body.idempotency_key);
    const allowFenced = (toolName === "memtrace_remember" || toolName === "memtrace_correct") && idemSafe;
    return this._withRetries(() => this._requestOnce("POST", `/v1/tools/${toolName}`, body, allowFenced), true);
  }

  async remember(content, opts = {}) {
    const body = { kind: opts.kind || "episode", content };
    const spaceId = opts.spaceId || opts.space_id || this.defaultSpaceId;
    if (spaceId) body.space_id = spaceId;
    for (const [k, wk] of [
      ["fact", "fact"], ["scope", "scope"], ["sourceKind", "source_kind"], ["source_kind", "source_kind"],
      ["referenceTime", "reference_time"], ["reference_time", "reference_time"], ["sync", "sync"],
      ["sessionId", "session_id"], ["session_id", "session_id"], ["occurredDuring", "occurred_during"],
    ]) {
      if (opts[k] !== undefined && body[wk] === undefined) body[wk] = opts[k];
    }
    if (opts.extra) Object.assign(body, opts.extra);
    return this.callTool("memtrace_remember", body, { idempotencyKey: opts.idempotencyKey });
  }

  async recall(query, opts = {}) {
    const body = { query, top_k: opts.topK ?? opts.top_k ?? 20 };
    const mapping = {
      spaceIds: "space_ids", mountId: "mount_id", mountProfileId: "mount_profile_id",
      memoryTypes: "memory_types", asOf: "as_of", consistency: "consistency", causalToken: "causal_token",
      predicates: "predicates", includeDisputed: "include_disputed",
    };
    for (const [ck, wk] of Object.entries(mapping)) {
      if (opts[ck] !== undefined) body[wk] = opts[ck];
      else if (opts[wk] !== undefined) body[wk] = opts[wk];
    }
    return this.callTool("memtrace_recall", body);
  }

  async context(query, opts = {}) {
    const tokenBudget = opts.tokenBudget ?? opts.token_budget ?? 2000;
    const body = { query, token_budget: tokenBudget };
    const mapping = {
      spaceIds: "space_ids", mountId: "mount_id", mountProfileId: "mount_profile_id",
      sessionId: "session_id", consistency: "consistency", asOf: "as_of",
    };
    for (const [ck, wk] of Object.entries(mapping)) {
      if (opts[ck] !== undefined) body[wk] = opts[ck];
      else if (opts[wk] !== undefined) body[wk] = opts[wk];
    }
    const tm = this._resolveToolManifest(opts.toolManifest);
    if (tm) body.tool_manifest = tm;
    return this.callTool("memtrace_context", body);
  }

  async correct(targetKind, mode, reason, fields = {}) {
    return this.callTool("memtrace_correct", { target_kind: targetKind, mode, reason, ...fields });
  }

  async feedback(verdict, taskRunId, fields = {}) {
    return this.callTool("memtrace_feedback", { verdict, task_run_id: taskRunId, ...fields });
  }

  async procedure(action, fields = {}) {
    const body = { action, ...fields };
    if (fields.tool_manifest === undefined && fields.toolManifest === undefined) {
      const tm = this._resolveToolManifest();
      if (tm) body.tool_manifest = tm;
    } else if (fields.toolManifest) {
      body.tool_manifest = this._resolveToolManifest(fields.toolManifest);
      delete body.toolManifest;
    }
    return this.callTool("memtrace_procedure", body);
  }

  async mount(action, fields = {}) {
    return this.callTool("memtrace_mount", { action, ...fields });
  }

  async branch(action, spaceId, fields = {}) {
    return this.callTool("memtrace_branch", { action, space_id: spaceId, ...fields });
  }

  async consolidate(target, mode, spaceId, fields = {}) {
    return this.callTool("memtrace_consolidate", { target, mode, space_id: spaceId, ...fields });
  }

  async conflict(action, fields = {}) {
    return this.callTool("memtrace_conflict", { action, ...fields });
  }

  async inspect(kind, spaceId, fields = {}) {
    return this.callTool("memtrace_inspect", { kind, space_id: spaceId, ...fields });
  }

  async transfer(action, fields = {}) {
    return this.callTool("memtrace_transfer", { action, ...fields });
  }

  async createSpace(spaceKind = "agent_experience", grantPrincipals) {
    const body = { space_kind: spaceKind };
    if (grantPrincipals) body.grant_principals = grantPrincipals;
    return this._withRetries(() => this._requestOnce("POST", "/v1/spaces", body), false);
  }

  async listSpaces() {
    return this._withRetries(() => this._requestOnce("GET", "/v1/spaces"), true);
  }

  async grantSpace(spaceId, principal, scopes) {
    return this._withRetries(() => this._requestOnce("POST", `/v1/spaces/${spaceId}/grants`, { principal, scopes }), false);
  }

  async upsertContextBlock(opts) {
    const body = {
      space_id: opts.spaceId,
      label: opts.label,
      content: opts.content,
      scope: opts.scope || "space",
      token_limit: opts.tokenLimit || 2000,
      pinned: opts.pinned ?? true,
      write_policy: opts.writePolicy || "agents_with_grant",
    };
    if (opts.blockId) body.block_id = opts.blockId;
    if (opts.expectedVersion !== undefined) body.expected_version = opts.expectedVersion;
    return this._withRetries(() => this._requestOnce("PUT", "/v1/context-blocks", body), false);
  }

  async beforeTurn(query, opts = {}) {
    const pack = await this.context(query, opts);
    return {
      contextText: pack.text || "",
      packId: pack.pack_id,
      snapshotCommits: pack.snapshot_commits || [],
      causalToken: pack.causal_token,
      pack,
    };
  }

  async afterTurn(userMessage, opts = {}) {
    let text = userMessage;
    if (opts.rememberAssistant && opts.assistantMessage) {
      text = `${userMessage}\n助手回复：${opts.assistantMessage}`;
    }
    return this.remember(text, {
      kind: "episode",
      spaceId: opts.spaceId,
      sessionId: opts.sessionId,
      idempotencyKey: opts.idempotencyKey,
      sourceKind: opts.sourceKind || "user_direct",
    });
  }
}

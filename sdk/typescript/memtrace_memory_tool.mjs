// Anthropic Memory Tool (`memory_20250818`) protocol handler backed by MemTrace (zero runtime deps).
// Maps `view` / `create` / `str_replace` / `insert` / `delete` / `rename` on `/memories` to MemTrace
// context blocks via `memtrace_context` (view="topic"), `memtrace_remember` (kind="block") and
// `memtrace_correct` (target_kind="context_block").

export const MEMORY_ROOT = "/memories";
const MAX_DEPTH = 8;
const MAX_REL_LEN = 240;
const encoder = new TextEncoder();

export function anthropicMemoryToolDefinition() {
  return { type: "memory_20250818", name: "memory" };
}

export function isAnthropicMemoryTool(tool) {
  return Boolean(tool && tool.type === "memory_20250818" && tool.name === "memory");
}

export function normalizeMemoryPath(path, allowRoot) {
  if (typeof path !== "string") throw new Error("path must be a string");
  const p = path.trim();
  if (!p) {
    if (allowRoot) return "";
    throw new Error("path must not be empty");
  }
  for (const ch of p) {
    const code = ch.charCodeAt(0);
    if (ch === "\\" || ch === "%" || code < 32 || code === 127) {
      throw new Error("path contains forbidden backslash, percent-encoding or control characters");
    }
  }
  let rel = "";
  if (p === MEMORY_ROOT || p === `${MEMORY_ROOT}/`) {
    if (allowRoot) return "";
    throw new Error("operation does not allow the /memories root path");
  } else if (p.startsWith(`${MEMORY_ROOT}/`)) {
    rel = p.slice(MEMORY_ROOT.length + 1);
  } else if (p.startsWith("/")) {
    throw new Error(`absolute path '${p}' must start with ${MEMORY_ROOT}/`);
  } else {
    rel = p;
  }
  const segs = rel.split("/");
  if (!rel || segs.some((s) => s === "" || s === "." || s === "..")) {
    throw new Error("path contains empty or '.'/'..' segments");
  }
  if (segs.length > MAX_DEPTH) throw new Error(`path depth ${segs.length} exceeds maximum ${MAX_DEPTH}`);
  if (segs.some((s) => s.length > 100)) throw new Error("path segment exceeds 100 characters");
  if (rel.length > MAX_REL_LEN) throw new Error(`path exceeds ${MAX_REL_LEN} characters`);
  return rel;
}

function parseUriMeta(uri) {
  try {
    const u = new URL(uri);
    const bid = u.pathname.replace(/\/+$/, "").split("/").pop() || "";
    return {
      blockId: bid,
      label: u.searchParams.get("label") || "",
      version: Number(u.searchParams.get("v") || "1") || 1,
      pinned: u.searchParams.get("p") === "1",
    };
  } catch {
    return { blockId: "", label: "", version: 1, pinned: false };
  }
}

export class MemTraceMemoryToolHandler {
  constructor(client, opts = {}) {
    this.client = client;
    this.spaceId = opts.spaceId || opts.space_id || client.defaultSpaceId || null;
    this.writePolicy = opts.writePolicy || opts.write_policy || "owner_only";
  }

  async handle(toolInput = {}) {
    try {
      if (!toolInput || typeof toolInput !== "object") return "Error: memory tool input must be an object";
      const cmd = toolInput.command;
      switch (cmd) {
        case "view": return await this._view(toolInput);
        case "create": return await this._create(toolInput);
        case "str_replace": return await this._strReplace(toolInput);
        case "insert": return await this._insert(toolInput);
        case "delete": return await this._delete(toolInput);
        case "rename": return await this._rename(toolInput);
        default:
          return `Error: Unknown command '${cmd}' for memory tool (expected view, create, str_replace, insert, delete, rename)`;
      }
    } catch (err) {
      return `Error: ${String(err && err.message ? err.message : err).slice(0, 300)}`;
    }
  }

  async _fetchBlocks(rel) {
    const args = { view: "topic", topic_path: rel || MEMORY_ROOT };
    if (this.spaceId) args.space_ids = [this.spaceId];
    const out = await this.client.callTool("memtrace_context", args);
    const items = [];
    for (const sec of out?.sections || []) {
      if (sec.section !== "core_blocks") continue;
      for (const it of sec.items || []) {
        const meta = parseUriMeta(String(it.uri || ""));
        items.push({
          ...meta,
          content: String(it.text ?? ""),
        });
      }
    }
    items.sort((a, b) => (a.label < b.label ? -1 : a.label > b.label ? 1 : 0));
    return items;
  }

  async _exactBlock(rel) {
    const all = await this._fetchBlocks(rel);
    return all.find((b) => b.label === rel) || null;
  }

  async _writeBlock(label, content, expectedVersion = undefined, pinned = false) {
    const args = { kind: "block", label, content, pinned, write_policy: this.writePolicy };
    if (expectedVersion !== undefined && expectedVersion !== null) args.expected_version = expectedVersion;
    if (this.spaceId) args.space_id = this.spaceId;
    return this.client.callTool("memtrace_remember", args);
  }

  async _deleteBlock(blockId) {
    const args = { target_kind: "context_block", mode: "erase", item_id: blockId, reason: "anthropic memory tool delete" };
    if (this.spaceId) args.space_id = this.spaceId;
    return this.client.callTool("memtrace_correct", args);
  }

  async _view(args) {
    const rel = normalizeMemoryPath(args.path, true);
    const vr = args.view_range;
    if (vr !== undefined && vr !== null) {
      if (!Array.isArray(vr) || vr.length !== 2 || !vr.every((x) => Number.isInteger(x))) {
        throw new Error("view_range must be [start_line, end_line] integers (end_line=-1 for EOF)");
      }
    }

    let blocks;
    if (rel) {
      const exact = await this._exactBlock(rel);
      if (exact) return this._formatLines(exact.content, vr, args.path);
      blocks = await this._fetchBlocks(rel);
    } else {
      blocks = await this._fetchBlocks("");
    }
    if (!blocks.length) {
      if (rel) return `Error: The path ${args.path} does not exist. Call view on /memories to list available memory files.`;
      return "Memory directory /memories is empty (no memory files stored yet).";
    }
    const lines = blocks.map((b) => `${encoder.encode(b.content).length}\t${MEMORY_ROOT}/${b.label}`);
    return `Directory listing of ${rel ? args.path : MEMORY_ROOT}:\n${lines.join("\n")}`;
  }

  _formatLines(content, vr, displayPath) {
    if (!content) return `(empty file: ${displayPath})`;
    const lines = content.split("\n");
    const total = lines.length;
    let start = 1;
    let end = total;
    if (vr !== undefined && vr !== null) {
      start = Number(vr[0]);
      end = Number(vr[1]);
      if (start < 1 || (end !== -1 && end < start)) {
        throw new Error(`Invalid view_range [${start}, ${end}] (start >= 1 and end >= start or -1 required)`);
      }
      if (end === -1 || end > total) end = total;
    }
    if (start > total) throw new Error(`view_range start ${start} exceeds file length ${total} for ${displayPath}`);
    const slice = lines.slice(start - 1, end);
    return slice.map((l, idx) => `${String(start + idx).padStart(6, " ")}\t${l}`).join("\n");
  }

  async _create(args) {
    const rel = normalizeMemoryPath(args.path, false);
    if (typeof args.file_text !== "string") throw new Error("create requires string parameter file_text");
    if (await this._exactBlock(rel)) return `Error: File already exists at: ${args.path}`;
    const pinned = "pinned" in args ? Boolean(args.pinned) : rel.startsWith("system/");
    await this._writeBlock(rel, args.file_text, undefined, pinned);
    return `File created successfully at: ${args.path}`;
  }

  async _strReplace(args) {
    const rel = normalizeMemoryPath(args.path, false);
    const oldStr = args.old_str;
    const newStr = args.new_str === undefined ? "" : args.new_str;
    if (typeof oldStr !== "string" || !oldStr) throw new Error("str_replace requires non-empty string old_str");
    if (typeof newStr !== "string") throw new Error("str_replace new_str must be a string");
    const b = await this._exactBlock(rel);
    if (!b) return `Error: The path ${args.path} does not exist.`;
    const occurrences = b.content.split(oldStr).length - 1;
    if (occurrences === 0) return `Error: No replacement was performed, old_str did not appear verbatim in ${args.path}.`;
    if (occurrences > 1) {
      return `Error: No replacement was performed. Multiple (${occurrences}) occurrences of old_str in ${args.path}; please provide more surrounding context to make old_str unique.`;
    }
    const updated = b.content.replace(oldStr, newStr);
    await this._writeBlock(rel, updated, b.version, b.pinned);
    return "The memory file has been edited successfully.";
  }

  async _insert(args) {
    const rel = normalizeMemoryPath(args.path, false);
    const lineNo = args.insert_line;
    if (!Number.isInteger(lineNo) || lineNo < 0) throw new Error("insert_line must be a non-negative integer (0 inserts at start of file)");
    if (typeof args.insert_text !== "string") throw new Error("insert requires string parameter insert_text");
    const b = await this._exactBlock(rel);
    if (!b) return `Error: The path ${args.path} does not exist.`;
    const lines = b.content ? b.content.split("\n") : [];
    if (lineNo > lines.length) throw new Error(`insert_line ${lineNo} is out of range (valid range 0..${lines.length})`);
    const newLines = [...lines.slice(0, lineNo), ...args.insert_text.split("\n"), ...lines.slice(lineNo)];
    await this._writeBlock(rel, newLines.join("\n"), b.version, b.pinned);
    return `The memory file ${args.path} has been edited with the inserted content.`;
  }

  async _delete(args) {
    const rel = normalizeMemoryPath(args.path, true);
    if (!rel) return "Error: Cannot delete the root /memories directory.";
    const all = await this._fetchBlocks(rel);
    const matched = all.filter((b) => b.label === rel || b.label.startsWith(`${rel}/`));
    if (!matched.length) return `Error: The path ${args.path} does not exist.`;
    for (const b of matched) await this._deleteBlock(b.blockId);
    return `Successfully deleted ${args.path} (${matched.length} file(s))`;
  }

  async _rename(args) {
    const oldRel = normalizeMemoryPath(args.old_path, false);
    const newRel = normalizeMemoryPath(args.new_path, false);
    if (oldRel === newRel) return `Memory path unchanged: ${args.old_path}`;
    if (newRel.startsWith(`${oldRel}/`)) return "Error: Cannot rename a path into its own subdirectory.";
    const all = await this._fetchBlocks(oldRel);
    const matched = all.filter((b) => b.label === oldRel || b.label.startsWith(`${oldRel}/`));
    if (!matched.length) return `Error: The path ${args.old_path} does not exist.`;
    const plan = matched.map((b) => ({ target: newRel + b.label.slice(oldRel.length), src: b }));
    const oldIds = new Set(plan.map((p) => p.src.blockId));
    for (const p of plan) {
      const dest = await this._exactBlock(p.target);
      if (dest && !oldIds.has(dest.blockId)) {
        return `Error: The destination path ${MEMORY_ROOT}/${p.target} already exists; rename aborted without any changes.`;
      }
    }
    for (const p of plan) await this._writeBlock(p.target, p.src.content, undefined, p.src.pinned);
    for (const p of plan) await this._deleteBlock(p.src.blockId);
    return `Successfully renamed ${args.old_path} to ${args.new_path}`;
  }
}

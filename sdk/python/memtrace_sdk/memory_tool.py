"""Anthropic Memory Tool (`memory_20250818`) protocol handler backed by MemTrace.

The model emits standard `view` / `create` / `str_replace` / `insert` / `delete` / `rename`
tool calls against the `/memories` namespace; MemTrace stores them as versioned context blocks
via `memtrace_context` (`view="topic"`), `memtrace_remember` (`kind="block"`, CAS `expected_version`)
and `memtrace_correct` (`target_kind="context_block"`, `mode="erase"`).
"""
from __future__ import annotations

from typing import Any, Dict, List, Mapping, Optional, Tuple
from urllib.parse import parse_qs, urlsplit

MEMORY_ROOT = "/memories"
MAX_DEPTH = 8
MAX_REL_LEN = 240


def anthropic_memory_tool_definition() -> Dict[str, str]:
    return {"type": "memory_20250818", "name": "memory"}


def is_anthropic_memory_tool(tool: Mapping[str, Any]) -> bool:
    return tool.get("type") == "memory_20250818" and tool.get("name") == "memory"


def normalize_memory_path(path: Any, allow_root: bool) -> str:
    if not isinstance(path, str):
        raise ValueError("path must be a string")
    p = path.strip()
    if not p:
        if allow_root:
            return ""
        raise ValueError("path must not be empty")
    if "\\" in p or "%" in p or any(ord(c) < 32 or ord(c) == 127 for c in p):
        raise ValueError("path contains forbidden backslash, percent-encoding or control characters")
    if p == MEMORY_ROOT or p == MEMORY_ROOT + "/":
        if allow_root:
            return ""
        raise ValueError("operation does not allow the /memories root path")
    if p.startswith(MEMORY_ROOT + "/"):
        rel = p[len(MEMORY_ROOT) + 1:]
    elif p.startswith("/"):
        raise ValueError(f"absolute path '{p}' must start with {MEMORY_ROOT}/")
    else:
        rel = p
    if not rel or any(seg in ("", ".", "..") for seg in rel.split("/")):
        raise ValueError("path contains empty or '.'/'..' segments")
    segs = rel.split("/")
    if len(segs) > MAX_DEPTH:
        raise ValueError(f"path depth {len(segs)} exceeds maximum {MAX_DEPTH}")
    if any(len(s) > 100 for s in segs):
        raise ValueError("path segment exceeds 100 characters")
    if len(rel) > MAX_REL_LEN:
        raise ValueError(f"path exceeds {MAX_REL_LEN} characters")
    return rel


def _uri_to_int(uri: str, key: str, default: int) -> int:
    try:
        qs = parse_qs(urlsplit(uri).query)
        vals = qs.get(key)
        return int(vals[0]) if vals else default
    except Exception:
        return default


def _uri_str(uri: str, key: str, default: str = "") -> str:
    try:
        qs = parse_qs(urlsplit(uri).query)
        vals = qs.get(key)
        return str(vals[0]) if vals else default
    except Exception:
        return default


def _uri_block_id(uri: str) -> str:
    return urlsplit(uri).path.rstrip("/").rsplit("/", 1)[-1]


class MemTraceMemoryToolHandler:
    """Drop-in executor for Anthropic `memory_20250818` tool_use blocks.

    `handle(tool_use_input)` always returns a string suitable for `tool_result.content`
    (errors are returned as `"Error: ..."` strings so the model can self-correct).
    """

    def __init__(self, client: Any, space_id: Optional[str] = None, write_policy: str = "owner_only"):
        self.client = client
        self.space_id = space_id or getattr(client, "default_space_id", None)
        self.write_policy = write_policy

    def handle(self, tool_input: Mapping[str, Any]) -> str:
        try:
            if not isinstance(tool_input, Mapping):
                return "Error: memory tool input must be an object"
            cmd = tool_input.get("command")
            if cmd == "view":
                return self._cmd_view(tool_input)
            if cmd == "create":
                return self._cmd_create(tool_input)
            if cmd == "str_replace":
                return self._cmd_str_replace(tool_input)
            if cmd == "insert":
                return self._cmd_insert(tool_input)
            if cmd == "delete":
                return self._cmd_delete(tool_input)
            if cmd == "rename":
                return self._cmd_rename(tool_input)
            return f"Error: Unknown command '{cmd}' for memory tool (expected view, create, str_replace, insert, delete, rename)"
        except ValueError as exc:
            return f"Error: {exc}"
        except Exception as exc:
            return f"Error: {str(exc)[:300]}"

    def _ctx_args(self, rel: str) -> Dict[str, Any]:
        args: Dict[str, Any] = {"view": "topic", "topic_path": rel if rel else MEMORY_ROOT}
        if self.space_id:
            args["space_ids"] = [self.space_id]
        return args

    def _fetch_blocks(self, rel: str) -> List[Dict[str, Any]]:
        out = self.client.call_tool("memtrace_context", self._ctx_args(rel))
        items: List[Dict[str, Any]] = []
        for sec in out.get("sections") or []:
            if sec.get("section") != "core_blocks":
                continue
            for it in sec.get("items") or []:
                uri = str(it.get("uri") or "")
                items.append({
                    "block_id": _uri_block_id(uri),
                    "label": _uri_str(uri, "label", ""),
                    "version": _uri_to_int(uri, "v", 1),
                    "pinned": _uri_to_int(uri, "p", 0) == 1,
                    "content": str(it.get("text") or ""),
                })
        items.sort(key=lambda b: b["label"])
        return items

    def _write_block(self, label: str, content: str, expected_version: Optional[int] = None, pinned: bool = False) -> None:
        args: Dict[str, Any] = {
            "kind": "block", "label": label, "content": content,
            "pinned": pinned, "write_policy": self.write_policy,
        }
        if expected_version is not None:
            args["expected_version"] = expected_version
        if self.space_id:
            args["space_id"] = self.space_id
        self.client.call_tool("memtrace_remember", args)

    def _delete_block(self, block_id: str) -> None:
        args: Dict[str, Any] = {
            "target_kind": "context_block", "mode": "erase",
            "item_id": block_id, "reason": "anthropic memory tool delete",
        }
        if self.space_id:
            args["space_id"] = self.space_id
        self.client.call_tool("memtrace_correct", args)

    def _exact_block(self, rel: str) -> Optional[Dict[str, Any]]:
        for b in self._fetch_blocks(rel):
            if b["label"] == rel:
                return b
        return None

    def _cmd_view(self, args: Mapping[str, Any]) -> str:
        rel = normalize_memory_path(args.get("path"), allow_root=True)
        vr = args.get("view_range")
        if vr is not None and (
            not isinstance(vr, (list, tuple)) or len(vr) != 2
            or not all(isinstance(x, int) and not isinstance(x, bool) for x in vr)
        ):
            raise ValueError("view_range must be [start_line, end_line] integers (end_line=-1 for EOF)")

        if rel:
            exact = self._exact_block(rel)
            if exact is not None:
                return self._format_lines(exact["content"], vr, args.get("path"))
            blocks = self._fetch_blocks(rel)
        else:
            blocks = self._fetch_blocks("")
        if not blocks:
            if rel:
                return f"Error: The path {args.get('path')} does not exist. Call view on /memories to list available memory files."
            return "Memory directory /memories is empty (no memory files stored yet)."
        lines = [f"{len(b['content'].encode('utf-8'))}\t{MEMORY_ROOT}/{b['label']}" for b in blocks]
        return f"Directory listing of {MEMORY_ROOT if not rel else args.get('path')}:\n" + "\n".join(lines)

    @staticmethod
    def _format_lines(content: str, vr: Any, display_path: Any) -> str:
        lines = content.split("\n")
        total = len(lines)
        if not content:
            return f"(empty file: {display_path})"
        start, end = 1, total
        if vr is not None:
            start, end = int(vr[0]), int(vr[1])
            if start < 1 or (end != -1 and end < start):
                raise ValueError(f"Invalid view_range [{start}, {end}] (start >= 1 and end >= start or -1 required)")
            if end == -1 or end > total:
                end = total
        if start > total:
            raise ValueError(f"view_range start {start} exceeds file length {total} for {display_path}")
        slice_lines = lines[start - 1:end]
        return "\n".join(f"{i:6d}\t{line}" for i, line in enumerate(slice_lines, start=start))

    def _cmd_create(self, args: Mapping[str, Any]) -> str:
        rel = normalize_memory_path(args.get("path"), allow_root=False)
        file_text = args.get("file_text")
        if not isinstance(file_text, str):
            raise ValueError("create requires string parameter file_text")
        if self._exact_block(rel) is not None:
            return f"Error: File already exists at: {args.get('path')}"
        pinned = bool(args.get("pinned")) if "pinned" in args else rel.startswith("system/")
        self._write_block(rel, file_text, None, pinned)
        return f"File created successfully at: {args.get('path')}"

    def _cmd_str_replace(self, args: Mapping[str, Any]) -> str:
        rel = normalize_memory_path(args.get("path"), allow_root=False)
        old_str = args.get("old_str")
        new_str = args.get("new_str", "")
        if not isinstance(old_str, str) or not old_str:
            raise ValueError("str_replace requires non-empty string old_str")
        if not isinstance(new_str, str):
            raise ValueError("str_replace new_str must be a string")
        b = self._exact_block(rel)
        if b is None:
            return f"Error: The path {args.get('path')} does not exist."
        content: str = b["content"]
        occurrences = content.count(old_str)
        if occurrences == 0:
            return f"Error: No replacement was performed, old_str did not appear verbatim in {args.get('path')}."
        if occurrences > 1:
            return (
                f"Error: No replacement was performed. Multiple ({occurrences}) occurrences of old_str in {args.get('path')}; "
                "please provide more surrounding context to make old_str unique."
            )
        updated = content.replace(old_str, new_str, 1)
        self._write_block(rel, updated, b["version"], b["pinned"])
        return "The memory file has been edited successfully."

    def _cmd_insert(self, args: Mapping[str, Any]) -> str:
        rel = normalize_memory_path(args.get("path"), allow_root=False)
        line_no = args.get("insert_line")
        insert_text = args.get("insert_text")
        if not isinstance(line_no, int) or isinstance(line_no, bool) or line_no < 0:
            raise ValueError("insert_line must be a non-negative integer (0 inserts at start of file)")
        if not isinstance(insert_text, str):
            raise ValueError("insert requires string parameter insert_text")
        b = self._exact_block(rel)
        if b is None:
            return f"Error: The path {args.get('path')} does not exist."
        content: str = b["content"]
        lines = content.split("\n") if content else []
        if line_no > len(lines):
            raise ValueError(f"insert_line {line_no} is out of range (valid range 0..{len(lines)})")
        new_lines = lines[:line_no] + insert_text.split("\n") + lines[line_no:]
        self._write_block(rel, "\n".join(new_lines), b["version"], b["pinned"])
        return f"The memory file {args.get('path')} has been edited with the inserted content."

    def _cmd_delete(self, args: Mapping[str, Any]) -> str:
        raw_path = args.get("path")
        rel = normalize_memory_path(raw_path, allow_root=True)
        if not rel:
            return "Error: Cannot delete the root /memories directory."
        blocks = self._fetch_blocks(rel)
        matched = [b for b in blocks if b["label"] == rel or b["label"].startswith(rel + "/")]
        if not matched:
            return f"Error: The path {raw_path} does not exist."
        for b in matched:
            self._delete_block(b["block_id"])
        return f"Successfully deleted {raw_path} ({len(matched)} file(s))"

    def _cmd_rename(self, args: Mapping[str, Any]) -> str:
        old_rel = normalize_memory_path(args.get("old_path"), allow_root=False)
        new_rel = normalize_memory_path(args.get("new_path"), allow_root=False)
        if old_rel == new_rel:
            return f"Memory path unchanged: {args.get('old_path')}"
        if new_rel.startswith(old_rel + "/"):
            return "Error: Cannot rename a path into its own subdirectory."
        old_blocks = self._fetch_blocks(old_rel)
        matched = [b for b in old_blocks if b["label"] == old_rel or b["label"].startswith(old_rel + "/")]
        if not matched:
            return f"Error: The path {args.get('old_path')} does not exist."

        plan: List[Tuple[str, Dict[str, Any]]] = []
        for b in matched:
            suffix = b["label"][len(old_rel):]
            plan.append((new_rel + suffix, b))

        old_ids = {b["block_id"] for _, b in plan}
        # Preflight every destination BEFORE any write so a conflict causes zero partial writes.
        for target_label, _ in plan:
            dest = self._exact_block(target_label)
            if dest is not None and dest["block_id"] not in old_ids:
                return f"Error: The destination path {MEMORY_ROOT}/{target_label} already exists; rename aborted without any changes."

        for target_label, b in plan:
            self._write_block(target_label, b["content"], None, b["pinned"])
        for _, b in plan:
            self._delete_block(b["block_id"])
        return f"Successfully renamed {args.get('old_path')} to {args.get('new_path')}"

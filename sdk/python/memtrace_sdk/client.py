"""MemTrace Python SDK — zero external dependencies (stdlib urllib).

Retries network/5xx failures safely by reusing a single per-call idempotency_key
so a dropped HTTP response never produces duplicate memories.
"""
from __future__ import annotations

import http.client
import json
import random
import time
import urllib.error
import urllib.request
import uuid
from typing import Any, Callable, Dict, Iterable, List, Mapping, Optional, Sequence, Union

ToolManifestSource = Union[Sequence[Mapping[str, Any]], Callable[[], Sequence[Mapping[str, Any]]], None]


class MemTraceError(Exception):
    def __init__(self, status: int, code: str, message: str, payload: Any = None):
        super().__init__(f"[{status}] {code}: {message}")
        self.status = status
        self.code = code
        self.message = message
        self.payload = payload


class MemTraceClient:
    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8765",
        api_key: Optional[str] = None,
        timeout: float = 30.0,
        max_retries: int = 4,
        auto_idempotency: bool = True,
        tool_manifest: ToolManifestSource = None,
        default_space_id: Optional[str] = None,
        retry_on_write_fenced: bool = True,
        extra_retryable_codes: Optional[Iterable[str]] = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        self.timeout = timeout
        self.max_retries = max(0, max_retries)
        self.auto_idempotency = auto_idempotency
        self.tool_manifest = tool_manifest
        self.default_space_id = default_space_id
        self.retry_on_write_fenced = retry_on_write_fenced
        self.extra_retryable_codes = {str(c) for c in (extra_retryable_codes or [])}

    def _resolve_tool_manifest(self, override: ToolManifestSource = None) -> Optional[List[Dict[str, Any]]]:
        src = override if override is not None else self.tool_manifest
        if src is None:
            return None
        items = src() if callable(src) else src
        out: List[Dict[str, Any]] = []
        for t in items:
            if isinstance(t, str):
                out.append({"name": t})
            else:
                entry: Dict[str, Any] = {"name": str(t["name"])}
                for k in ("description", "input_schema", "server_id", "scopes"):
                    if k in t and t[k] is not None:
                        entry[k] = t[k]
                out.append(entry)
        return out

    def _open(
        self,
        method: str,
        path: str,
        body: Optional[Dict[str, Any]],
        allow_fenced_retry: bool = False,
    ) -> Dict[str, Any]:
        url = f"{self.base_url}{path}"
        data = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
        headers = {"Accept": "application/json"}
        if data is not None:
            headers["Content-Type"] = "application/json"
        if self.api_key:
            headers["Authorization"] = f"Bearer {self.api_key}"
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read()
                return json.loads(raw.decode("utf-8")) if raw else {}
        except urllib.error.HTTPError as e:
            raw = e.read() if e.fp else b""
            payload: Any = None
            try:
                payload = json.loads(raw.decode("utf-8")) if raw else {}
            except Exception:
                payload = {"raw": raw.decode("utf-8", errors="replace")}
            retry_after: Optional[float] = None
            try:
                ra = e.headers.get("Retry-After") if e.headers else None
                if ra is not None:
                    retry_after = max(0.0, min(5.0, float(str(ra).strip())))
            except Exception:
                retry_after = None

            code = str(payload.get("code") or payload.get("error") or f"HTTP_{e.code}") if isinstance(payload, dict) else f"HTTP_{e.code}"
            latest = payload.get("latest") if isinstance(payload, dict) and isinstance(payload.get("latest"), dict) else None
            fenced_stale_ro = code == "MTX-WRITE-FENCED" and (latest is None or latest.get("state") == "read_only")
            is_retryable = (
                e.code in (429, 502, 503, 504)
                or (isinstance(payload, dict) and payload.get("retryable") is True)
                or code == "MTX-CAUSAL-LAG"
                or code in self.extra_retryable_codes
                or (allow_fenced_retry and self.retry_on_write_fenced and fenced_stale_ro)
            )
            if is_retryable:
                raise _RetryableHTTPError(e.code, payload, retry_after=retry_after) from e
            msg = payload.get("public_message") or payload.get("message") if isinstance(payload, dict) else str(payload)
            raise MemTraceError(e.code, code, msg or f"HTTP {e.code}", payload) from e

    def _with_retries(self, fn: Callable[[], Dict[str, Any]], retryable: bool = True) -> Dict[str, Any]:
        attempt = 0
        while True:
            try:
                return fn()
            except _RetryableHTTPError as e:
                if not retryable or attempt >= self.max_retries:
                    payload = e.payload if isinstance(e.payload, dict) else {}
                    code = str(payload.get("code") or payload.get("error") or f"HTTP_{e.status}")
                    msg = payload.get("message", f"HTTP {e.status} after retries")
                    raise MemTraceError(e.status, code, msg, e.payload) from e
                hint = e.retry_after
            except (urllib.error.URLError, TimeoutError, ConnectionError, http.client.HTTPException) as e:
                if not retryable or attempt >= self.max_retries:
                    raise MemTraceError(0, "NETWORK_ERROR", f"transport failure after retries: {e}", None) from e
                hint = None
            delay = hint if hint is not None else (min(0.05 * (2 ** attempt), 2.0) + random.uniform(0, 0.03))
            attempt += 1
            time.sleep(delay)

    def call_tool(
        self,
        tool_name: str,
        arguments: Optional[Dict[str, Any]] = None,
        *,
        idempotency_key: Optional[str] = None,
    ) -> Dict[str, Any]:
        args: Dict[str, Any] = dict(arguments or {})
        if self.auto_idempotency and tool_name in ("memtrace_remember", "memtrace_correct"):
            if idempotency_key is not None:
                args["idempotency_key"] = idempotency_key
            elif "idempotency_key" not in args:
                args["idempotency_key"] = str(uuid.uuid4())

        path = f"/v1/tools/{tool_name}"
        idem_safe = self.auto_idempotency or idempotency_key is not None or "idempotency_key" in args
        allow_fenced = tool_name in ("memtrace_remember", "memtrace_correct") and idem_safe
        return self._with_retries(lambda: self._open("POST", path, args, allow_fenced_retry=allow_fenced), retryable=True)

    def remember(
        self,
        content: str,
        kind: str = "episode",
        *,
        space_id: Optional[str] = None,
        fact: Optional[Dict[str, Any]] = None,
        scope: Optional[Dict[str, Any]] = None,
        source_kind: Optional[str] = None,
        reference_time: Optional[str] = None,
        session_id: Optional[str] = None,
        idempotency_key: Optional[str] = None,
        sync: Optional[str] = None,
        extra: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = {"kind": kind, "content": content}
        sid = space_id or self.default_space_id
        if sid:
            body["space_id"] = sid
        if fact is not None:
            body["fact"] = fact
        if scope is not None:
            body["scope"] = scope
        if source_kind is not None:
            body["source_kind"] = source_kind
        if reference_time is not None:
            body["reference_time"] = reference_time
        if session_id is not None:
            body["session_id"] = session_id
        if sync is not None:
            body["sync"] = sync
        if extra:
            body.update(extra)
        return self.call_tool("memtrace_remember", body, idempotency_key=idempotency_key)

    def recall(
        self,
        query: str,
        *,
        space_ids: Optional[Iterable[str]] = None,
        top_k: int = 20,
        as_of: Optional[Dict[str, Any]] = None,
        mount_id: Optional[str] = None,
        mount_profile_id: Optional[str] = None,
        memory_types: Optional[Iterable[str]] = None,
        consistency: Optional[str] = None,
        causal_token: Optional[str] = None,
        extra: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = {"query": query, "top_k": top_k}
        if space_ids is not None:
            body["space_ids"] = list(space_ids)
        if as_of is not None:
            body["as_of"] = as_of
        if mount_id is not None:
            body["mount_id"] = mount_id
        if mount_profile_id is not None:
            body["mount_profile_id"] = mount_profile_id
        if memory_types is not None:
            body["memory_types"] = list(memory_types)
        if consistency is not None:
            body["consistency"] = consistency
        if causal_token is not None:
            body["causal_token"] = causal_token
        if extra:
            body.update(extra)
        return self.call_tool("memtrace_recall", body)

    def context(
        self,
        query: str,
        token_budget: int = 2000,
        *,
        space_ids: Optional[Iterable[str]] = None,
        mount_id: Optional[str] = None,
        mount_profile_id: Optional[str] = None,
        session_id: Optional[str] = None,
        tool_manifest: ToolManifestSource = None,
        consistency: Optional[str] = None,
        extra: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = {"query": query, "token_budget": token_budget}
        if space_ids is not None:
            body["space_ids"] = list(space_ids)
        if mount_id is not None:
            body["mount_id"] = mount_id
        if mount_profile_id is not None:
            body["mount_profile_id"] = mount_profile_id
        if session_id is not None:
            body["session_id"] = session_id
        if consistency is not None:
            body["consistency"] = consistency
        tm = self._resolve_tool_manifest(tool_manifest)
        if tm is not None:
            body["tool_manifest"] = tm
        if extra:
            body.update(extra)
        return self.call_tool("memtrace_context", body)

    def correct(self, target_kind: str, mode: str, reason: str, **fields: Any) -> Dict[str, Any]:
        body = {"target_kind": target_kind, "mode": mode, "reason": reason, **fields}
        return self.call_tool("memtrace_correct", body)

    def feedback(self, verdict: str, task_run_id: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_feedback", {"verdict": verdict, "task_run_id": task_run_id, **fields})

    def procedure(self, action: str, **fields: Any) -> Dict[str, Any]:
        body = {"action": action, **fields}
        if "tool_manifest" not in fields:
            tm = self._resolve_tool_manifest()
            if tm is not None:
                body["tool_manifest"] = tm
        return self.call_tool("memtrace_procedure", body)

    def mount(self, action: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_mount", {"action": action, **fields})

    def branch(self, action: str, space_id: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_branch", {"action": action, "space_id": space_id, **fields})

    def consolidate(self, target: str, mode: str, space_id: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_consolidate", {"target": target, "mode": mode, "space_id": space_id, **fields})

    def conflict(self, action: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_conflict", {"action": action, **fields})

    def inspect(self, kind: str, space_id: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_inspect", {"kind": kind, "space_id": space_id, **fields})

    def transfer(self, action: str, **fields: Any) -> Dict[str, Any]:
        return self.call_tool("memtrace_transfer", {"action": action, **fields})

    def create_space(self, space_kind: str = "agent_experience", grant_principals: Optional[Sequence[Dict[str, Any]]] = None) -> Dict[str, Any]:
        body: Dict[str, Any] = {"space_kind": space_kind}
        if grant_principals:
            body["grant_principals"] = list(grant_principals)
        return self._with_retries(lambda: self._open("POST", "/v1/spaces", body), retryable=False)

    def list_spaces(self) -> Dict[str, Any]:
        return self._with_retries(lambda: self._open("GET", "/v1/spaces", None), retryable=True)

    def grant_space(self, space_id: str, principal: str, scopes: Iterable[str]) -> Dict[str, Any]:
        body = {"principal": principal, "scopes": list(scopes)}
        return self._with_retries(lambda: self._open("POST", f"/v1/spaces/{space_id}/grants", body), retryable=False)

    def upsert_context_block(
        self,
        space_id: str,
        label: str,
        content: str,
        *,
        scope: str = "space",
        token_limit: int = 2000,
        pinned: bool = True,
        write_policy: str = "agents_with_grant",
        block_id: Optional[str] = None,
        expected_version: Optional[int] = None,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = {
            "space_id": space_id,
            "label": label,
            "content": content,
            "scope": scope,
            "token_limit": token_limit,
            "pinned": pinned,
            "write_policy": write_policy,
        }
        if block_id is not None:
            body["block_id"] = block_id
        if expected_version is not None:
            body["expected_version"] = expected_version
        return self._with_retries(lambda: self._open("PUT", "/v1/context-blocks", body), retryable=False)

    def before_turn(
        self,
        query: str,
        *,
        space_ids: Optional[Iterable[str]] = None,
        token_budget: int = 2000,
        tool_manifest: ToolManifestSource = None,
        session_id: Optional[str] = None,
    ) -> Dict[str, Any]:
        pack = self.context(query, token_budget, space_ids=space_ids, tool_manifest=tool_manifest, session_id=session_id)
        return {
            "context_text": pack.get("text", ""),
            "pack_id": pack.get("pack_id"),
            "snapshot_commits": pack.get("snapshot_commits", []),
            "causal_token": pack.get("causal_token"),
            "pack": pack,
        }

    def after_turn(
        self,
        user_message: str,
        assistant_message: Optional[str] = None,
        *,
        space_id: Optional[str] = None,
        session_id: Optional[str] = None,
        remember_assistant: bool = False,
        idempotency_key: Optional[str] = None,
        source_kind: str = "user_direct",
    ) -> Dict[str, Any]:
        text = user_message
        if remember_assistant and assistant_message:
            text = f"{user_message}\n助手回复：{assistant_message}"
        return self.remember(
            text,
            kind="episode",
            space_id=space_id,
            session_id=session_id,
            idempotency_key=idempotency_key,
            source_kind=source_kind,
        )


class _RetryableHTTPError(Exception):
    def __init__(self, status: int, payload: Any, retry_after: Optional[float] = None):
        super().__init__(f"retryable HTTP {status}")
        self.status = status
        self.payload = payload
        self.retry_after = retry_after

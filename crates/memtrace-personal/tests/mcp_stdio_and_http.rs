use std::time::Duration;

use http::{HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, ClientConfig, ProtocolVersion};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::ServiceExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use memtrace_core::schemas::SchemaRegistry;
use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::http_api::serve_on_listener;
use memtrace_personal::PersonalEngine;

struct StdioSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_task: tokio::task::JoinHandle<()>,
    next_id: i64,
}

impl StdioSession {
    async fn spawn(data_dir: &std::path::Path, extra_args: &[&str]) -> Self {
        let bin = env!("CARGO_BIN_EXE_memtrace-personal");
        let mut args = vec!["--data-dir", data_dir.to_str().unwrap()];
        args.extend_from_slice(extra_args);
        args.extend_from_slice(&["mcp", "--stdio"]);
        let mut child = Command::new(bin)
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn memtrace-personal mcp --stdio");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        // Drain stderr continuously to prevent pipe buffer deadlock; stderr never pollutes stdout.
        let stderr_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        Self { child, stdin, stdout, stderr_task, next_id: 10 }
    }

    async fn rpc(&mut self, body: Value, want_id: i64) -> Value {
        let mut s = serde_json::to_string(&body).unwrap();
        s.push('\n');
        self.stdin.write_all(s.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();

        for _ in 0..50 {
            let mut line = String::new();
            let n = timeout(Duration::from_secs(25), self.stdout.read_line(&mut line)).await
                .expect("timeout waiting stdio response line")
                .expect("stdout read error");
            assert!(n > 0, "stdio child closed stdout unexpectedly");
            let t = line.trim();
            let v: Value = serde_json::from_str(t).unwrap_or_else(|e| panic!("stdout line is NOT valid single-line JSON: {e}: {t}"));
            assert_eq!(v["jsonrpc"], "2.0", "line is JSON-RPC 2.0: {t}");
            assert_eq!(line.matches('\n').count(), 1, "single-line JSON only");
            if v.get("id").and_then(Value::as_i64) == Some(want_id) {
                return v;
            }
        }
        panic!("no response for id {want_id}");
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.rpc(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}), id).await
    }

    async fn notify(&mut self, method: &str) {
        let s = format!("{}\n", json!({"jsonrpc": "2.0", "method": method}));
        self.stdin.write_all(s.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn close_cleanly(mut self) {
        drop(self.stdin);
        let status = timeout(Duration::from_secs(8), self.child.wait()).await
            .expect("stdio process must exit within 8s after stdin EOF")
            .expect("child wait ok");
        assert!(status.success(), "stdio process exits 0 on stdin EOF, got {status}");
        self.stderr_task.abort();
    }
}

async fn stdio_roundtrip(protocol_version: &str) {
    let tmp = TempDir::new().unwrap();
    let mut s = StdioSession::spawn(tmp.path(), &[]).await;

    let init = s.request("initialize", json!({
        "protocolVersion": protocol_version, "capabilities": {}, "clientInfo": {"name": "personal-test-client", "version": "1.0"}
    })).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "memtrace-personal", "init ok: {init}");
    assert!(init["result"]["instructions"].is_string());
    s.notify("notifications/initialized").await;

    let tl = s.request("tools/list", json!({})).await;
    let tools = tl["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 12, "tools/list must return exactly 12 tools");
    let mut names: Vec<String> = tools.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, SchemaRegistry::global().tool_names(), "tools/list names equal SchemaRegistry 12 tools");

    // Negative: extra unknown param -> JSON-RPC -32602.
    let perr = s.request("tools/call", json!({"name": "memtrace_recall", "arguments": {"query": "x", "unknown_param_123": 1}})).await;
    assert_eq!(perr["error"]["code"], -32602, "unknown param must return -32602: {perr}");

    // Write episode without specifying space_id (personal default space injection).
    let wr = s.request("tools/call", json!({
        "name": "memtrace_remember", "arguments": {"kind": "episode", "content": "本地 stdio 个人版写入记忆 STDIO_PERSONAL_OK"}
    })).await;
    assert_eq!(wr["result"]["isError"], false, "stdio remember ok: {wr}");
    assert_eq!(wr["result"]["structuredContent"]["status"], "committed");
    let ep_id = wr["result"]["structuredContent"]["episode_id"].as_str().unwrap().to_string();
    let sid = engine_default_space(tmp.path()).await;

    // Recall finds it.
    let rd = s.request("tools/call", json!({"name": "memtrace_recall", "arguments": {"query": "STDIO_PERSONAL_OK", "top_k": 5}})).await;
    assert!(serde_json::to_string(&rd).unwrap().contains("STDIO_PERSONAL_OK"), "stdio recall found memory: {rd}");

    // ContextPack returns.
    let cx = s.request("tools/call", json!({"name": "memtrace_context", "arguments": {"query": "STDIO_PERSONAL_OK", "token_budget": 800}})).await;
    assert_eq!(cx["result"]["isError"], false, "stdio context ok: {cx}");
    assert!(cx["result"]["structuredContent"]["pack_id"].is_string());

    // Resource read happy path.
    let ep_uri = format!("memtrace://spaces/{sid}/episodes/{ep_id}");
    let rr = s.request("resources/read", json!({"uri": ep_uri})).await;
    assert!(rr["result"]["contents"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "resource read non-empty: {rr}");

    // Business error -> isError=true and no structuredContent.
    let berr = s.request("tools/call", json!({
        "name": "memtrace_correct", "arguments": {"target_kind": "assertion", "mode": "invalidate", "reason": "missing", "item_id": uuid::Uuid::new_v4().to_string()}
    })).await;
    assert_eq!(berr["result"]["isError"], true, "business error isError=true: {berr}");
    assert!(berr["result"].get("structuredContent").is_none(), "no structuredContent on error");
    assert!(berr.get("error").is_none(), "not a JSON-RPC error object");

    // Erase episode then resource read returns -32602 (never empty contents).
    let er = s.request("tools/call", json!({
        "name": "memtrace_correct", "arguments": {"target_kind": "episode", "mode": "erase", "reason": "erase privacy", "item_id": ep_id}
    })).await;
    assert_eq!(er["result"]["structuredContent"]["status"], "applied");
    let r_after = s.request("resources/read", json!({"uri": ep_uri})).await;
    assert_eq!(r_after["error"]["code"], -32602, "erased resource read returns -32602: {r_after}");
    assert!(r_after.get("result").is_none() || r_after["result"].is_null());

    // MP3: memtrace_transfer export_plan returns real signed manifest; handler errors still surface as isError=true with clean JSONL stdout.
    let tr = s.request("tools/call", json!({"name": "memtrace_transfer", "arguments": {"action": "export_plan", "space_id": sid}})).await;
    assert_eq!(tr["result"]["isError"], false, "transfer export_plan succeeds: {tr}");
    assert_eq!(tr["result"]["structuredContent"]["status"], "planned");
    assert_eq!(tr["result"]["structuredContent"]["manifest"]["integrity"]["signature"]["type"], "ed25519");
    let tr_bad = s.request("tools/call", json!({"name": "memtrace_transfer", "arguments": {"action": "import_plan"}})).await;
    assert!(tr_bad["error"]["code"] == -32602 || tr_bad["result"]["isError"] == true, "transfer import_plan without upload_url returns clean protocol/business error: {tr_bad}");

    // Prompts.
    let lp = s.request("prompts/list", json!({})).await;
    assert_eq!(lp["result"]["prompts"].as_array().map(|a| a.len()).unwrap_or(0), 2);

    s.close_cleanly().await;
}

async fn engine_default_space(dir: &std::path::Path) -> String {
    let db = rusqlite::Connection::open(dir.join("memory.db")).unwrap();
    db.query_row("SELECT value FROM meta_kv WHERE key='default_space_id'", [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn stdio_subprocess_jsonl_purity_and_handshakes_both_eras() {
    stdio_roundtrip("2026-07-28").await;
    stdio_roundtrip("2025-06-18").await;
    stdio_roundtrip("2025-11-25").await;
}

#[tokio::test]
async fn stdio_read_only_mode_rejects_all_writes() {
    let tmp = TempDir::new().unwrap();
    // Seed one memory first with normal engine.
    {
        let e = PersonalEngine::open(tmp.path(), false).await.unwrap();
        let a = PersonalAuth::local_owner(e.tenant_id(), false).unwrap();
        e.execute_tool(&a, "memtrace_remember", &json!({"kind": "episode", "content": "readonly seed memory"})).await.unwrap();
    }

    let mut s = StdioSession::spawn(tmp.path(), &["--read-only"]).await;
    let _init = s.request("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "ro", "version": "1"}})).await;
    s.notify("notifications/initialized").await;
    let tl = s.request("tools/list", json!({})).await;
    assert_eq!(tl["result"]["tools"].as_array().unwrap().len(), 12, "read-only still lists 12 tools");

    let w = s.request("tools/call", json!({"name": "memtrace_remember", "arguments": {"kind": "episode", "content": "must be rejected"}})).await;
    assert_eq!(w["result"]["isError"], true, "read-only remember is rejected: {w}");
    assert!(serde_json::to_string(&w).unwrap().contains("MTX-SCOPE-DENIED"));

    let r = s.request("tools/call", json!({"name": "memtrace_recall", "arguments": {"query": "readonly seed memory"}})).await;
    assert_eq!(r["result"]["isError"], false, "read-only recall works: {r}");

    let cnt: i64 = {
        let db = rusqlite::Connection::open(tmp.path().join("memory.db")).unwrap();
        db.query_row("SELECT COUNT(*) FROM episodes", [], |r| r.get(0)).unwrap()
    };
    assert_eq!(cnt, 1, "read-only MCP session did not write any episode");

    s.close_cleanly().await;
}

#[tokio::test]
async fn rmcp_client_http_mcp_auth_and_full_tools() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "mtpt_test_http_bearer_token_0123456789abcdef".to_string();

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_engine = engine.clone();
    let srv_auth = auth.clone();
    let srv_token = token.clone();
    let srv_sessions = std::sync::Arc::new(memtrace_personal::auth_session::SessionStore::new());
    let srv_task = tokio::spawn(async move {
        let _ = serve_on_listener(srv_engine, srv_auth, listener, srv_token, srv_sessions, async move {
            let _ = stop_rx.await;
        }).await;
    });

    // Non-loopback bind must be rejected by serve_on_listener.
    if let Ok(non_loop) = tokio::net::TcpListener::bind("0.0.0.0:0").await {
        let r = serve_on_listener(engine.clone(), auth.clone(), non_loop, token.clone(), std::sync::Arc::new(memtrace_personal::auth_session::SessionStore::new()), async {}).await;
        assert!(r.is_err(), "non-loopback listener must be refused");
    }

    let http_client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let r_health = http_client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(r_health.status(), 200);

    // Unauthorized /mcp rejected.
    let r_unauth = http_client.post(format!("{base}/mcp"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"raw","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(r_unauth.status(), 401, "missing bearer token rejected on HTTP /mcp");

    let r_bad_tok = http_client.post(format!("{base}/mcp"))
        .header("Authorization", "Bearer wrong-token")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"raw","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(r_bad_tok.status(), 401);

    // Official rmcp client with bearer auth_header and custom header support.
    let mut cfg = StreamableHttpClientTransportConfig::default();
    cfg.uri = format!("{base}/mcp").into();
    cfg.custom_headers.insert(HeaderName::from_static("authorization"), HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    cfg.custom_headers.insert(HeaderName::from_static("x-memtrace-client"), HeaderValue::from_static("rmcp-test"));
    let transport = rmcp::transport::streamable_http_client::StreamableHttpClientTransport::with_client(reqwest::Client::new(), cfg);
    let mut client_info = ClientConfig::default();
    client_info.protocol_version = ProtocolVersion::V_2025_11_25;
    let client = client_info.serve(transport).await.expect("rmcp client handshake over HTTP /mcp");

    let tools = client.list_all_tools().await.expect("rmcp list tools");
    assert_eq!(tools.len(), 12, "rmcp client sees 12 tools");

    let call_res = client.call_tool(CallToolRequestParams::new("memtrace_remember").with_arguments(
        serde_json::from_value::<serde_json::Map<String, Value>>(json!({
            "kind": "fact", "content": "HTTP MCP 写入的偏好：喜欢手冲咖啡",
            "fact": {"subject_entity_id": engine.settings_snapshot().self_entity_id.to_string(), "predicate_id": "likes", "object_value": "手冲咖啡"}
        })).unwrap()
    )).await.expect("rmcp call remember");
    assert_ne!(call_res.is_error, Some(true), "rmcp remember succeeded: {call_res:?}");

    let rec_res = client.call_tool(CallToolRequestParams::new("memtrace_recall").with_arguments(
        serde_json::from_value::<serde_json::Map<String, Value>>(json!({
            "query": "手冲咖啡", "top_k": 5
        })).unwrap()
    )).await.expect("rmcp call recall");
    let sc = rec_res.structured_content.clone().unwrap_or(Value::Null);
    assert!(serde_json::to_string(&sc).unwrap().contains("手冲咖啡"), "rmcp recall returned coffee preference: {sc}");

    // Also custom protocol version header works for newer version.
    let init_resp = http_client.post(format!("{base}/mcp"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .json(&json!({"jsonrpc":"2.0","id":99,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"raw2","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(init_resp.status(), 200);
    let body = init_resp.text().await.unwrap();
    assert!(body.contains("protocolVersion"), "initialize response contains protocolVersion: {body}");

    client.cancel().await.ok();
    let _ = stop_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_task).await;
}


mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation, InitializeRequestParams, ProtocolVersion};
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig};
use rmcp::{ClientLifecycleMode, ClientServiceExt, ServiceError};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use memtrace_core::schemas::SchemaRegistry;
use memtrace_core::types::ScopeName;
use memtrace_server::app::build_runtime_with_store;
use memtrace_server::config::JwtAuthConfig;

fn rmcp_transport(url: &str, token: Option<&str>) -> StreamableHttpClientTransport<reqwest::Client> {
    let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.to_string());
    cfg.allow_stateless = true;
    if let Some(t) = token {
        cfg.auth_header = Some(t.to_string());
    }
    StreamableHttpClientTransport::with_client(reqwest::Client::new(), cfg)
}

async fn connect_client(url: &str, token: Option<&str>, pv: ProtocolVersion) -> rmcp::service::RunningService<rmcp::service::RoleClient, ClientConfig> {
    let transport = rmcp_transport(url, token);
    let cc: ClientConfig = InitializeRequestParams::new(ClientCapabilities::default(), Implementation::default())
        .with_protocol_version(pv.clone());
    if pv.has_initialize() {
        tokio::time::timeout(Duration::from_secs(20), cc.serve_with_lifecycle(transport, ClientLifecycleMode::Initialize))
            .await.expect("client init timeout").expect("client serve ok")
    } else {
        tokio::time::timeout(Duration::from_secs(20), cc.serve_with_lifecycle(transport, ClientLifecycleMode::Discover { preferred_versions: vec![pv] }))
            .await.expect("client discover timeout").expect("client discover ok")
    }
}

fn parse_http_rpc_body(text: &str) -> Value {
    let t = text.trim();
    if t.is_empty() {
        return Value::Null;
    }
    if t.starts_with('{') {
        return serde_json::from_str(t).unwrap_or(Value::Null);
    }
    let mut last = Value::Null;
    for line in t.lines() {
        if let Some(d) = line.trim().strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<Value>(d.trim()) {
                last = v;
            }
        }
    }
    last
}

async fn raw_rpc(client: &reqwest::Client, url: &str, token: Option<&str>, body: Value, pv: &str) -> (u16, Option<String>, Value) {
    let method = body["method"].as_str().unwrap_or("").to_string();
    let mut body = body;
    if pv >= "2026-07-28" {
        let params = body.get_mut("params").and_then(Value::as_object_mut);
        if let Some(p) = params {
            p.insert("_meta".into(), json!({
                "io.modelcontextprotocol/protocolVersion": pv,
                "io.modelcontextprotocol/clientInfo": {"name": "raw-http", "version": "1.0"},
                "io.modelcontextprotocol/clientCapabilities": {}
            }));
        }
    }
    let mut rb = client.post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", pv);
    if pv >= "2026-07-28" {
        rb = rb.header("Mcp-Method", &method);
        if let Some(nm) = body["params"]["name"].as_str() {
            rb = rb.header("Mcp-Name", nm);
        } else if let Some(u) = body["params"]["uri"].as_str() {
            rb = rb.header("Mcp-Name", u);
        }
    }
    let mut rb = rb.json(&body);
    if let Some(t) = token {
        rb = rb.bearer_auth(t);
    }
    let r = rb.send().await.expect("http rpc send");
    let st = r.status().as_u16();
    let wa = r.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).map(str::to_string);
    let text = r.text().await.unwrap_or_default();
    (st, wa, parse_http_rpc_body(&text))
}

#[tokio::test]
async fn rmcp_streamable_http_client_dual_protocol_and_contract() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    let http = env.start_http().await;
    let mcp_url = format!("{}/mcp", http.base_url);

    for pv in [ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25] {
        let running = connect_client(&mcp_url, Some(OWNER_TOKEN), pv.clone()).await;
        let negotiated = running.peer().peer_info().map(|i| i.protocol_version.clone());
        assert_eq!(negotiated, Some(pv.clone()), "negotiated protocol version matches requested {pv}");

        let tools1 = running.peer().list_tools(None).await.expect("list_tools");
        assert_eq!(tools1.tools.len(), 12, "exactly 12 tools");
        let names: Vec<String> = tools1.tools.iter().map(|t| t.name.to_string()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "tools listed in deterministic order");
        for t in &tools1.tools {
            assert!(t.output_schema.is_some(), "tool {} must publish outputSchema", t.name);
            let s = serde_json::to_string(&t.input_schema).unwrap();
            assert!(!s.contains("https://schemas.memtrace.dev"), "inputSchema for {} is self-contained without external $ref", t.name);
            let os = serde_json::to_string(&t.output_schema).unwrap();
            assert!(!os.contains("https://schemas.memtrace.dev"), "outputSchema for {} is self-contained", t.name);
        }

        // Side effects do NOT alter the advertised tool list (no per-memory tool synthesis).
        let rem = running.peer().call_tool(CallToolRequestParams::new("memtrace_remember").with_arguments(
            serde_json::from_value::<Map<String, Value>>(json!({
                "kind": "episode", "space_id": space_id, "content": format!("通过 rmcp 客户端写入的情景记忆 pv={pv} 编码测试")
            })).unwrap(),
        )).await.expect("remember via rmcp client");
        assert_eq!(rem.is_error, Some(false), "remember ok: {rem:?}");
        assert!(rem.structured_content.is_some(), "structuredContent present");

        let mount = running.peer().call_tool(CallToolRequestParams::new("memtrace_mount").with_arguments(
            serde_json::from_value::<Map<String, Value>>(json!({
                "action": "create", "name": "mcp-client-mount", "space_refs": [{"space_id": space_id, "mode": "live_ro"}]
            })).unwrap(),
        )).await.expect("mount via rmcp client");
        assert_eq!(mount.is_error, Some(false));

        let tools2 = running.peer().list_tools(None).await.expect("list_tools after writes");
        let names2: Vec<String> = tools2.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, names2, "tools/list unchanged after remember and mount");

        let recall = running.peer().call_tool(CallToolRequestParams::new("memtrace_recall").with_arguments(
            serde_json::from_value::<Map<String, Value>>(json!({"query": "编码测试 情景记忆", "space_ids": [space_id]})).unwrap(),
        )).await.expect("recall via rmcp client");
        assert_eq!(recall.is_error, Some(false));
        assert!(recall.structured_content.as_ref().and_then(|v| v["results"].as_array()).map(|a| !a.is_empty()).unwrap_or(false), "recall returns written memory: {recall:?}");

        // Protocol error: invalid enum value / extra property -> Err(McpError) with -32602.
        let bad_args = serde_json::from_value::<Map<String, Value>>(json!({"kind": "not_a_kind", "content": "x", "bogus_extra": true})).unwrap();
        let e_proto = running.peer().call_tool(CallToolRequestParams::new("memtrace_remember").with_arguments(bad_args)).await;
        match e_proto {
            Err(ServiceError::McpError(ed)) => assert_eq!(ed.code.0, -32602, "schema violation must be -32602, got {ed:?}"),
            other => panic!("expected protocol -32602 error, got {other:?}"),
        }

        // Business error via explicit forbidden space -> Ok(CallToolResult) with isError=true and no structuredContent.
        let biz = running.peer().call_tool(CallToolRequestParams::new("memtrace_recall").with_arguments(
            serde_json::from_value::<Map<String, Value>>(json!({"query": "x", "space_ids": [Uuid::new_v4()]})).unwrap(),
        )).await.expect("business error returns Ok(CallToolResult)");
        assert_eq!(biz.is_error, Some(true), "business error isError=true");
        assert!(biz.structured_content.is_none(), "business error has NO structuredContent");
        assert!(!biz.content.is_empty(), "business error has explanatory text content");

        running.cancel().await.ok();
    }

    let _ = Arc::new(1u8);
}

#[tokio::test]
async fn raw_http_rpc_discover_auth_prm_metrics_and_resource_errors() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    let http = env.start_http().await;
    let mcp_url = format!("{}/mcp", http.base_url);
    let client = reqwest::Client::new();

    // 401 + WWW-Authenticate RFC 9728 challenge.
    let (st, wa, body) = raw_rpc(&client, &mcp_url, None, json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}), "2026-07-28").await;
    assert_eq!(st, 401, "unauthenticated /mcp returns 401: {body}");
    let wa_s = wa.unwrap_or_default();
    assert!(wa_s.contains("Bearer") && wa_s.contains("resource_metadata="), "WWW-Authenticate header valid: {wa_s}");

    // PRM metadata endpoint.
    let prm_resp = client.get(format!("{}/.well-known/oauth-protected-resource", http.base_url)).send().await.unwrap();
    assert_eq!(prm_resp.status(), 200);
    let prm: Value = prm_resp.json().await.unwrap();
    assert_eq!(prm["resource"], format!("{}/mcp", http.base_url));
    assert!(prm["scopes_supported"].as_array().map(|a| a.len() == 7).unwrap_or(false));

    // Health / readiness / metrics.
    assert_eq!(client.get(format!("{}/healthz", http.base_url)).send().await.unwrap().status(), 200);
    assert_eq!(client.get(format!("{}/readyz", http.base_url)).send().await.unwrap().status(), 200);

    // Protocol headers (MCP-Protocol-Version 2026-07-28) + server/discover.
    let headers_init = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"raw-http","version":"1.0"}}
    }), "2025-11-25").await;
    assert_eq!(headers_init.0, 200, "2025-11-25 stateless initialize over HTTP works: {}", headers_init.2);
    assert_eq!(headers_init.2["result"]["protocolVersion"], "2025-11-25");

    let disc = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({"jsonrpc":"2.0","id":2,"method":"server/discover","params":{}}), "2026-07-28").await;
    assert_eq!(disc.0, 200, "server/discover HTTP 200: {}", disc.2);
    assert!(disc.2["result"]["supportedVersions"].as_array().map(|a| a.iter().any(|v| v == "2026-07-28")).unwrap_or(false), "discover supportedVersions includes 2026-07-28: {}", disc.2);

    // Negative: extra arg in tools/call -> -32602 JSON-RPC error.
    let neg = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"x","unknown_param_123":1}}
    }), "2026-07-28").await;
    assert_eq!(neg.0, 200);
    assert_eq!(neg.2["error"]["code"], -32602, "invalid params returns -32602: {}", neg.2);

    // Business error: correct nonexistent item with valid schema -> result.isError=true, structuredContent absent.
    let berr = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memtrace_correct","arguments":{
            "target_kind":"assertion","mode":"invalidate","reason":"missing target check","space_id": space_id, "item_id": Uuid::new_v4()
        }}
    }), "2026-07-28").await;
    assert_eq!(berr.2["result"]["isError"], true, "business error isError=true: {}", berr.2);
    assert!(berr.2["result"].get("structuredContent").is_none(), "no structuredContent on error");
    assert!(berr.2.get("error").is_none(), "not a JSON-RPC error object");

    // Write + read resource happy path; then erase and read fails -32602 (never empty contents).
    let rem = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"memtrace_remember","arguments":{"kind":"episode","space_id":space_id,"content":"资源读取测试情景正文 UNIQUE_EP_RES"}}
    }), "2026-07-28").await;
    let ep_id = rem.2["result"]["structuredContent"]["episode_id"].as_str().unwrap().to_string();
    let ep_uri = format!("memtrace://spaces/{space_id}/episodes/{ep_id}");

    let rread = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri": ep_uri}
    }), "2026-07-28").await;
    assert!(rread.2["result"]["contents"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "resource read returns non-empty contents: {}", rread.2);

    // Cross-agent resource read carries provenance banner.
    let b_tok = env.issue_token("agent:res-reader", &[ScopeName::Read], false, None).await;
    env.grant(space_id, "agent:res-reader", &[ScopeName::Read]).await;
    let r_b = raw_rpc(&client, &mcp_url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":7,"method":"resources/read","params":{"uri": ep_uri}
    }), "2026-07-28").await;
    let b_txt = r_b.2["result"]["contents"][0]["text"].as_str().unwrap_or("");
    assert!(b_txt.contains("经历来源") && b_txt.contains("非当前智能体亲历"), "cross-agent resource read has provenance banner: {b_txt}");

    // Erase episode.
    let er = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"memtrace_correct","arguments":{
            "target_kind":"episode","mode":"erase","reason":"privacy erase test","space_id":space_id,"item_id":ep_id
        }}
    }), "2026-07-28").await;
    assert_eq!(er.2["result"]["structuredContent"]["status"], "applied");

    let r_after = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri": ep_uri}
    }), "2026-07-28").await;
    assert_eq!(r_after.2["error"]["code"], -32602, "erased resource read returns -32602: {}", r_after.2);
    assert!(r_after.2.get("result").is_none() || r_after.2["result"].is_null(), "never return empty contents on missing/erased resource");

    // Nonexistent URI too.
    let r_miss = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":10,"method":"resources/read","params":{"uri": format!("memtrace://spaces/{space_id}/episodes/{}", Uuid::new_v4())}
    }), "2026-07-28").await;
    assert_eq!(r_miss.2["error"]["code"], -32602);

    // Skill resource immutable versioned SKILL.md with Private cache scope.
    let rr = env.call(&env.owner_auth(), "memtrace_remember", json!({
        "kind": "rule", "space_id": space_id, "source_kind": "user_direct", "content": "资源技能发布规范检查"
    })).await;
    env.call(&env.owner_auth(), "memtrace_conflict", json!({"action":"approve","proposal_id": rr["proposal_id"], "space_id": space_id})).await;
    let skills: Vec<(String, i32)> = sqlx::query_as("SELECT name, version_seq FROM procedure_versions WHERE space_id=$1 AND status='active' LIMIT 1")
        .bind(space_id).fetch_all(&env.store.admin_pool).await.unwrap();
    assert!(!skills.is_empty(), "active skill exists for resource read");
    let (snm, sver) = &skills[0];
    let skill_uri = format!("skill://spaces/{space_id}/skills/{snm}/versions/{sver}/SKILL.md");
    let rs = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":11,"method":"resources/read","params":{"uri": skill_uri}
    }), "2026-07-28").await;
    assert!(rs.2["result"]["contents"][0]["text"].as_str().unwrap_or("").contains(&format!("name: {snm}")), "SKILL.md frontmatter present: {}", rs.2);
    let canon_uri = format!("skill://spaces/{space_id}/{snm}/SKILL.md");
    let rs_c = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({"jsonrpc":"2.0","id":12,"method":"resources/read","params":{"uri": canon_uri}}), "2025-11-25").await;
    assert!(rs_c.2["result"]["contents"][0]["text"].as_str().unwrap_or("").contains(&format!("name: {snm}")), "canonical skill://spaces/sid/name/SKILL.md readable: {}", rs_c.2);

    // Native MCP Prompts (prompts/list & prompts/get) via raw JSON-RPC.
    let pl = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({"jsonrpc":"2.0","id":20,"method":"prompts/list","params":{}}), "2025-11-25").await;
    assert!(pl.2["result"]["prompts"].as_array().map(|a| a.len() >= 2).unwrap_or(false), "prompts/list returns prompts: {}", pl.2);
    let pg = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":21,"method":"prompts/get","params":{"name":"memtrace-memory-grounding","arguments":{"query":"发布流程"}}
    }), "2025-11-25").await;
    assert!(pg.2["result"]["messages"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "prompts/get returns messages: {}", pg.2);
    let pg_bad = raw_rpc(&client, &mcp_url, Some(OWNER_TOKEN), json!({
        "jsonrpc":"2.0","id":22,"method":"prompts/get","params":{"name":"memtrace-memory-grounding","arguments":{}}
    }), "2025-11-25").await;
    assert_eq!(pg_bad.2["error"]["code"], -32602, "missing required prompt arg -> -32602");

    // SEP-2640 native Skills extension via official rmcp client (`peer.list_skills` / `peer.get_skill`).
    let running = connect_client(&mcp_url, Some(OWNER_TOKEN), ProtocolVersion::V_2026_07_28).await;
    let info = running.peer().peer_info().unwrap();
    assert!(info.capabilities.supports_skills(), "ServerCapabilities declares io.modelcontextprotocol/skills extension");
    let skills_list = running.peer().list_skills(None).await.expect("client list_skills via Skills extension");
    assert!(skills_list.skills.iter().any(|s| s.name() == snm), "active promoted skill listed in SEP-2640 skills/list: {:?}", skills_list.skills.iter().map(|s| s.name()).collect::<Vec<_>>());
    let skill_target = skills_list.skills.iter().find(|s| s.name() == snm).unwrap();
    let got_skill = running.peer().get_skill(rmcp::model::GetSkillRequestParams::new(skill_target.uri.clone())).await.expect("client get_skill via Skills extension");
    assert_eq!(got_skill.skill.name(), snm);
    assert_eq!(got_skill.skill.uri, skill_target.uri);
    let pl_peer = running.peer().list_prompts(None).await.expect("client list_prompts");
    assert!(pl_peer.prompts.iter().any(|p| p.name == "memtrace-skill-apply"));
    let pg_params: rmcp::model::GetPromptRequestParams = serde_json::from_value(json!({
        "name": "memtrace-skill-apply",
        "arguments": {"skill_name": snm, "task": "发布检查"}
    })).unwrap();
    let res = running.peer().get_prompt(pg_params).await.expect("client get_prompt");
    assert!(!res.messages.is_empty(), "prompt messages non-empty");
    running.cancel().await.ok();

    // Prometheus metrics endpoint low-cardinality labels.
    let mbody = client.get(format!("{}/metrics", http.base_url)).send().await.unwrap().text().await.unwrap();
    assert!(mbody.contains("memtrace_tool_calls_total"), "metrics exposes tool counter");
    assert!(!mbody.contains("space_id="), "metrics must not carry high-cardinality space_id labels");
}

#[tokio::test]
async fn mount_profile_url_over_mcp_narrows_scopes_and_keeps_tool_list_fixed() {
    let env = spawn_env(PG17_HOST).await;
    let a = env.auth_for("agent:OwnerA", ScopeName::all());
    let sp = env.engine().create_space(&a, "agent_experience", &json!({})).await.unwrap();
    let sid = Uuid::parse_str(sp["space_id"].as_str().unwrap()).unwrap();
    env.call(&a, "memtrace_remember", json!({"kind": "episode", "space_id": sid, "content": "OwnerA 挂载给外部访客共享的经验 STAR_MNT"})).await;

    let b = env.auth_for("agent:VisitorB", ScopeName::all());
    env.grant(sid, "agent:VisitorB", &[ScopeName::Read]).await;
    let mp = env.call(&b, "memtrace_mount", json!({
        "action": "create", "name": "shared-readonly", "space_refs": [{"space_id": sid, "mode": "live_ro"}]
    })).await;
    let mp_id = mp["mount_profile_id"].as_str().unwrap().to_string();

    let http = env.start_http().await;
    let url = format!("{}/mcp/mounts/{mp_id}", http.base_url);
    let b_tok = env.issue_token("agent:VisitorB", &[ScopeName::Read], false, None).await;

    let running = connect_client(&url, Some(&b_tok), ProtocolVersion::V_2026_07_28).await;
    let tools = running.peer().list_tools(None).await.unwrap();
    assert_eq!(tools.tools.len(), 12, "MountProfile URL exposes same fixed 12 tools");

    // Recall without space_id/mount_id automatically scopes to MountProfile branches.
    let r = running.peer().call_tool(CallToolRequestParams::new("memtrace_recall").with_arguments(
        serde_json::from_value::<Map<String, Value>>(json!({"query": "STAR_MNT"})).unwrap(),
    )).await.unwrap();
    assert_eq!(r.is_error, Some(false), "mount recall ok: {r:?}");
    let rj = serde_json::to_string(&r.structured_content).unwrap();
    assert!(rj.contains("STAR_MNT") && rj.contains("经历来源"), "mounted memory recalled with provenance banner: {rj}");

    // Attempt write on read-only MountProfile URL is rejected (never commits).
    let w = running.peer().call_tool(CallToolRequestParams::new("memtrace_remember").with_arguments(
        serde_json::from_value::<Map<String, Value>>(json!({"kind": "episode", "space_id": sid, "content": "越权写入尝试"})).unwrap(),
    )).await;
    let rejected = match &w {
        Ok(res) => res.is_error == Some(true),
        Err(ServiceError::McpError(_)) => true,
        _ => false,
    };
    assert!(rejected, "write via read-only MountProfile rejected: {w:?}");
    let ep_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND content->>'inline_text' LIKE '%越权写入尝试%'")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(ep_cnt, 0, "rejected write produced zero episodes");

    // Even on write-capable MountProfile URL, explicit space_id outside profile spaces is forbidden.
    let mp_rw = env.call(&b, "memtrace_mount", json!({
        "action": "create", "name": "shared-fork", "space_refs": [{"space_id": sid, "mode": "fork"}]
    })).await;
    let mp_rw_id = mp_rw["mount_profile_id"].as_str().unwrap().to_string();
    let (other_sid, _) = env.create_space("agent_experience").await;
    let mp_rw_url = format!("{}/mcp/mounts/{}", http.base_url, mp_rw_id);
    let mcp_rw = connect_client(&mp_rw_url, Some(&b_tok), ProtocolVersion::V_2026_07_28).await;
    let w_outside = mcp_rw.peer().call_tool(CallToolRequestParams::new("memtrace_remember").with_arguments(
        serde_json::from_value::<Map<String, Value>>(json!({"kind": "episode", "space_id": other_sid, "content": "URL外空间逃逸写入"})).unwrap(),
    )).await;
    let outside_blocked = match &w_outside {
        Ok(r) => r.is_error == Some(true),
        Err(ServiceError::McpError(_)) => true,
        _ => false,
    };
    assert!(outside_blocked, "MountProfile URL must reject explicit space_id outside profile space set: {w_outside:?}");
    mcp_rw.cancel().await.ok();

    running.cancel().await.ok();

    // Also proxy stdio -> MountProfile HTTP URL!
    let proxy_bin = env!("CARGO_BIN_EXE_memtrace");
    let mut child = Command::new(proxy_bin)
        .args(["mcp", "--stdio", "--proxy", &url, "--bearer", &b_tok])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy stdio child");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"proxy-client","version":"1"}}}), 1).await;
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await.unwrap();
    stdin.flush().await.unwrap();

    let tl = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}), 2).await;
    assert_eq!(tl["result"]["tools"].as_array().map(|a| a.len()).unwrap_or(0), 12, "proxy tools/list has 12 tools: {tl}");

    let rr2 = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"STAR_MNT"}}}), 3).await;
    let rr_txt = serde_json::to_string(&rr2).unwrap();
    assert!(rr_txt.contains("STAR_MNT"), "proxy roundtrip recall via MountProfile URL works: {rr_txt}");

    child.kill().await.ok();
}

async fn proxy_rpc(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut BufReader<tokio::process::ChildStdout>,
    body: Value,
    want_id: i64,
) -> Value {
    let mut s = serde_json::to_string(&body).unwrap();
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();

    for _ in 0..40 {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(25), stdout.read_line(&mut line)).await
            .expect("timeout waiting stdio response line")
            .expect("stdout read error");
        assert!(n > 0, "stdio child closed stdout unexpectedly");
        let t = line.trim();
        let v: Value = serde_json::from_str(t).unwrap_or_else(|e| panic!("stdout line is NOT valid single-line JSON: {e}: {t}"));
        assert_eq!(v["jsonrpc"], "2.0", "line is JSON-RPC 2.0: {t}");
        assert!(line.matches('\n').count() <= 1);
        if v.get("id").and_then(Value::as_i64) == Some(want_id) {
            return v;
        }
    }
    panic!("no response for id {want_id} after 40 lines");
}

#[tokio::test]
async fn native_mcp_stdio_subprocess_jsonl_purity_and_tools() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    env.grant(space_id, "agent:stdio-user", &[ScopeName::Read, ScopeName::Write]).await;
    let bin = env!("CARGO_BIN_EXE_memtrace");

    let mut child = Command::new(bin)
        .args(["mcp", "--stdio", "--database-url", &env.state.cfg.database_url, "--principal", "agent:stdio-user"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn memtrace mcp --stdio");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let init = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"stdio-test","version":"0.1"}}}), 1).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "memtrace");
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await.unwrap();
    stdin.flush().await.unwrap();

    let tl = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}), 2).await;
    assert_eq!(tl["result"]["tools"].as_array().map(|a| a.len()).unwrap_or(0), 12);

    let wr = proxy_rpc(&mut stdin, &mut stdout, json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_remember","arguments":{"kind":"episode","space_id":space_id,"content":"本地 stdio 直连数据库写入成功 STDIO_OK"}}
    }), 3).await;
    assert_eq!(wr["result"]["isError"], false, "stdio remember ok: {wr}");
    assert_eq!(wr["result"]["structuredContent"]["status"], "committed");

    // Protocol error over stdio -> JSON-RPC error -32602, stdout still pure JSON.
    let perr = proxy_rpc(&mut stdin, &mut stdout, json!({
        "jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"x","extra_bad":true}}
    }), 4).await;
    assert_eq!(perr["error"]["code"], -32602, "stdio protocol violation -32602: {perr}");

    let rd = proxy_rpc(&mut stdin, &mut stdout, json!({
        "jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"STDIO_OK","space_ids":[space_id]}}
    }), 5).await;
    let rd_s = serde_json::to_string(&rd).unwrap();
    assert!(rd_s.contains("STDIO_OK"), "stdio recall found STDIO_OK: {rd_s}");

    child.kill().await.ok();
}

#[tokio::test]
async fn jwt_rs256_authentication_scope_and_subject_sanitization() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    let vectors: Value = serde_json::from_str(include_str!("fixtures/jwt_vectors.json")).unwrap();
    let expected_principal = memtrace_server::authn::sanitize_sub_to_principal("user| alice.123@example");
    let reg = SchemaRegistry::global();
    assert!(memtrace_core::types::is_valid_principal_ref(&expected_principal));

    let jwt_cfg = JwtAuthConfig {
        issuer: Some(vectors["issuer"].as_str().unwrap().to_string()),
        audience: Some(vectors["audience"].as_str().unwrap().to_string()),
        jwks_json: Some(vectors["jwks_json"].clone()),
        jwks_url: None,
        default_scopes: vec![],
    };
    let mut cfg = env.state.cfg.clone();
    cfg.jwt = Some(jwt_cfg);
    cfg.local_bearer_token = None;
    cfg.allow_loopback_anonymous = false;
    let state_jwt = build_runtime_with_store(cfg, env.store.clone(), false).await.unwrap();
    let http = start_http_for(state_jwt).await;
    let client = reqwest::Client::new();

    // Anonymous rejected 401 with challenge.
    let r_anon = client.post(format!("{}/v1/tools/memtrace_recall", http.base_url)).json(&json!({"query":"x"})).send().await.unwrap();
    assert_eq!(r_anon.status(), 401);

    let tok_rw = vectors["jwt_rw"].as_str().unwrap();
    let tok_ro = vectors["jwt_ro"].as_str().unwrap();

    // Grant space access to sanitized principal.
    env.grant(space_id, &expected_principal, &[ScopeName::Read, ScopeName::Write]).await;

    // Whoami via inspect effective_access confirms principal mapping.
    let r_who = client.post(format!("{}/v1/tools/memtrace_inspect", http.base_url))
        .bearer_auth(tok_rw).json(&json!({"kind":"effective_access","space_id":space_id})).send().await.unwrap();
    let st_who = r_who.status();
    let body_who = r_who.text().await.unwrap_or_default();
    assert_eq!(st_who, 200, "r_who body: {body_who}");
    let wj: Value = serde_json::from_str(&body_who).unwrap();
    assert_eq!(wj["records"][0]["principal_id"], expected_principal, "JWT sub mapped to expected principal: {wj}");

    // ro token can read, cannot write.
    let r_ro_read = client.post(format!("{}/v1/tools/memtrace_recall", http.base_url))
        .bearer_auth(tok_ro).json(&json!({"query":"测试","space_ids":[space_id]})).send().await.unwrap();
    assert_eq!(r_ro_read.status(), 200);

    let r_ro_write = client.post(format!("{}/v1/tools/memtrace_remember", http.base_url))
        .bearer_auth(tok_ro).json(&json!({"kind":"episode","space_id":space_id,"content":"JWT只读token不应写入"})).send().await.unwrap();
    assert_eq!(r_ro_write.status(), 403, "JWT without memory:write denied write");

    // rw token writes successfully.
    let r_rw_write = client.post(format!("{}/v1/tools/memtrace_remember", http.base_url))
        .bearer_auth(tok_rw).json(&json!({"kind":"episode","space_id":space_id,"content":"JWT读写token写入成功 JWT_RW_OK"})).send().await.unwrap();
    assert_eq!(r_rw_write.status(), 200, "JWT rw write ok");

    // Tampered JWT rejected 401.
    let mut bad = tok_rw.to_string();
    let last = bad.pop().unwrap();
    bad.push(if last == 'A' { 'B' } else { 'A' });
    let r_tamper = client.post(format!("{}/v1/tools/memtrace_recall", http.base_url))
        .bearer_auth(&bad).json(&json!({"query":"测试"})).send().await.unwrap();
    assert_eq!(r_tamper.status(), 401, "tampered JWT signature rejected");

    let _ = reg;
}


#[tokio::test]
async fn mcp_wire_content_text_exposes_full_context_recall_and_banner() {
    let env = spawn_env(PG17_HOST).await;
    let a = env.auth_for("agent:HostA", ScopeName::all());
    let sp = env.engine().create_space(&a, "agent_experience", &json!({})).await.unwrap();
    let sid = Uuid::parse_str(sp["space_id"].as_str().unwrap()).unwrap();

    let tail_marker = "ORCHIDTAIL9Z7K";
    let content = format!("星桥网关限流复盘记录：{} 最终采用的熔断阈值参数代号是 {}", "补充排查过程细节记录。".repeat(30), tail_marker);
    env.call(&a, "memtrace_remember", json!({"kind": "episode", "space_id": sid, "content": content})).await;

    env.grant(sid, "agent:HostB", &[ScopeName::Read]).await;
    let b = env.auth_for("agent:HostB", ScopeName::all());
    let mp = env.call(&b, "memtrace_mount", json!({
        "action": "create", "name": "host-b-ro", "space_refs": [{"space_id": sid, "mode": "live_ro"}]
    })).await;
    let mp_id = mp["mount_profile_id"].as_str().unwrap().to_string();

    let http = env.start_http().await;
    let url = format!("{}/mcp/mounts/{mp_id}", http.base_url);
    let b_tok = env.issue_token("agent:HostB", &[ScopeName::Read], false, None).await;
    let client = reqwest::Client::new();

    let (_, _, init_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"host-sim","version":"1"}}
    }), "2025-11-25").await;
    let instructions = init_v["result"]["instructions"].as_str().unwrap_or("");
    assert!(instructions.contains("身份边界") && instructions.contains("非当前智能体亲历"), "instructions teach provenance boundary: {instructions}");

    let (_, _, ctx_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memtrace_context","arguments":{"query":"星桥网关 熔断阈值", "token_budget": 8000}}
    }), "2025-11-25").await;
    let ctx_txt = ctx_v["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(ctx_v["result"]["isError"] == false || ctx_v["result"]["isError"].is_null(), "context tool not error: {ctx_v}");
    assert!(ctx_txt.contains(tail_marker), "MCP content text contains full episode tail beyond 160 chars (not just pack summary): {ctx_txt}");
    assert!(ctx_txt.contains("<episodes>") && ctx_txt.contains("经历来源") && ctx_txt.contains("非当前智能体亲历"), "context content text keeps rendered provenance banner: {ctx_txt}");
    assert!(ctx_txt.contains("ContextPack ") && ctx_txt.contains("causal_token="), "context footer retains traceability: {ctx_txt}");

    let (_, _, rec_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"星桥网关 熔断阈值", "top_k": 5}}
    }), "2025-11-25").await;
    let rec_txt = rec_v["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(rec_txt.contains(tail_marker) && rec_txt.contains("经历来源") && rec_txt.contains("非当前智能体亲历"), "recall content text carries full text and provenance banner: {rec_txt}");

    let (_, _, insp_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memtrace_inspect","arguments":{"kind":"effective_access","space_id": sid.to_string()}}
    }), "2025-11-25").await;
    let insp_txt = insp_v["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(insp_txt.contains("principal_id") && insp_txt != "memtrace_inspect ok", "inspect content text exposes records to content-only clients: {insp_txt}");

    let proxy_bin = env!("CARGO_BIN_EXE_memtrace");
    let mut child = Command::new(proxy_bin)
        .args(["mcp", "--stdio", "--proxy", &url, "--bearer", &b_tok])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy stdio child");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"claude-proxy-check","version":"1"}}}), 1).await;
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await.unwrap();
    stdin.flush().await.unwrap();

    let c_out = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memtrace_context","arguments":{"query":"星桥网关 熔断阈值","token_budget":8000}}}), 2).await;
    let c_txt = c_out["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(c_txt.contains(tail_marker) && c_txt.contains("非当前智能体亲历"), "stdio --proxy content text delivers grounded context and banner: {c_out}");

    let r_out = proxy_rpc(&mut stdin, &mut stdout, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"星桥网关 熔断阈值","top_k":5}}}), 3).await;
    let r_txt = r_out["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(r_txt.contains(tail_marker) && r_txt.contains("非当前智能体亲历"), "stdio --proxy recall content text delivers full item and banner: {r_out}");

    child.kill().await.ok();
}

#[tokio::test]
async fn jwks_url_force_refreshes_on_unknown_kid_and_keeps_hit_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use axum::extract::State as AxumState;
    use axum::routing::get;
    use axum::{Json as AxumJson, Router};
    use memtrace_server::authn::AuthManager;

    async fn jwks_handler(AxumState(st): AxumState<Arc<(Mutex<Value>, AtomicUsize)>>) -> AxumJson<Value> {
        st.1.fetch_add(1, Ordering::SeqCst);
        let v = st.0.lock().unwrap().clone();
        AxumJson(v)
    }

    let env = spawn_env(PG17_HOST).await;
    let shared = Arc::new((Mutex::new(json!({"keys": []})), AtomicUsize::new(0)));
    let app = Router::new().route("/certs", get(jwks_handler)).with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let vectors: Value = serde_json::from_str(include_str!("fixtures/jwt_vectors.json")).unwrap();
    let expected_principal = memtrace_server::authn::sanitize_sub_to_principal("user| alice.123@example");
    let mut cfg = env.state.cfg.clone();
    cfg.jwt = Some(JwtAuthConfig {
        issuer: Some(vectors["issuer"].as_str().unwrap().to_string()),
        audience: Some(vectors["audience"].as_str().unwrap().to_string()),
        jwks_json: None,
        jwks_url: Some(format!("http://{addr}/certs")),
        default_scopes: vec![],
    });
    cfg.local_bearer_token = None;
    cfg.allow_loopback_anonymous = false;
    let am = AuthManager::new(cfg, env.store.clone());

    let tok_rw = vectors["jwt_rw"].as_str().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {tok_rw}").parse().unwrap());

    let r1 = am.authenticate_headers(&headers).await;
    assert!(r1.is_err(), "empty JWKS must reject token");
    assert_eq!(shared.1.load(Ordering::SeqCst), 2, "unknown kid must trigger exactly one forced JWKS refresh in addition to initial load");

    *shared.0.lock().unwrap() = vectors["jwks_json"].clone();
    let r2 = am.authenticate_headers(&headers).await;
    match r2 {
        Ok(auth) => assert_eq!(auth.principal_id, expected_principal),
        Err(e) => panic!("after key rotation appearance token must verify via forced refresh: {}", e.message),
    }
    assert_eq!(shared.1.load(Ordering::SeqCst), 3, "second call refreshed JWKS once");

    let r3 = am.authenticate_headers(&headers).await;
    assert!(r3.is_ok(), "cached fresh JWKS still works");
    assert_eq!(shared.1.load(Ordering::SeqCst), 3, "cache hit for known kid does not re-fetch JWKS");

    join.abort();
}


#[tokio::test]
async fn snapshot_mount_profile_url_pins_commit_watermark() {
    let env = spawn_env(PG17_HOST).await;
    let a = env.auth_for("agent:SnapOwner", ScopeName::all());
    let sp = env.engine().create_space(&a, "agent_experience", &json!({})).await.unwrap();
    let sid = Uuid::parse_str(sp["space_id"].as_str().unwrap()).unwrap();
    env.call(&a, "memtrace_remember", json!({"kind":"episode","space_id":sid,"sync":"indexed","content":"SNAPBASE77 快照创建前的基础经验"})).await;

    env.grant(sid, "agent:SnapViewer", &[ScopeName::Read]).await;
    let b = env.auth_for("agent:SnapViewer", ScopeName::all());
    let mp = env.call(&b, "memtrace_mount", json!({
        "action": "create", "name": "snap-prof-pin", "identity_policy": "provenance_preserve",
        "space_refs": [{"space_id": sid, "mode": "snapshot"}]
    })).await;
    let mp_id = mp["mount_profile_id"].as_str().unwrap().to_string();

    env.call(&a, "memtrace_remember", json!({"kind":"episode","space_id":sid,"sync":"indexed","content":"SNAPLATER99 快照固定之后才写入的新记忆"})).await;

    let http = env.start_http().await;
    let url = format!("{}/mcp/mounts/{mp_id}", http.base_url);
    let b_tok = env.issue_token("agent:SnapViewer", &[ScopeName::Read], false, None).await;
    let client = reqwest::Client::new();

    let (_, _, later_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"SNAPLATER99","top_k":10}}
    }), "2025-11-25").await;
    let later_txt = content_text_from_mcp(&later_v);
    assert!(!later_txt.contains("SNAPLATER99"), "snapshot MountProfile must NOT see post-snapshot writes: {later_v}");

    let (_, _, base_v) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query":"SNAPBASE77","top_k":10}}
    }), "2025-11-25").await;
    let base_txt = content_text_from_mcp(&base_v);
    assert!(base_txt.contains("SNAPBASE77"), "snapshot MountProfile must still recall pre-snapshot memory: {base_v}");

    let (_, _, ctx_later) = raw_rpc(&client, &url, Some(&b_tok), json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memtrace_context","arguments":{"query":"SNAPLATER99","token_budget":2000}}
    }), "2025-11-25").await;
    let ctx_txt = content_text_from_mcp(&ctx_later);
    assert!(!ctx_txt.contains("SNAPLATER99"), "snapshot MountProfile memtrace_context must also pin watermark: {ctx_later}");
}

fn content_text_from_mcp(v: &Value) -> String {
    v.pointer("/result/content")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

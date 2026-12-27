mod common;

use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_server::http::build_router;
use memtrace_server::AppState;
use memtrace_store::{AuthContext, StoreError};

async fn start_http_custom<F>(base: &Arc<AppState>, mutate: F) -> HttpHandle
where
    F: FnOnce(&mut memtrace_server::MemTraceConfig),
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mut cfg = base.cfg.clone();
    mutate(&mut cfg);
    cfg.public_base_url = format!("http://{addr}");
    let st = Arc::new(AppState {
        store: base.store.clone(),
        engine: base.engine.clone(),
        transfer: base.transfer.clone(),
        auth: base.auth.clone(),
        cfg,
        metrics: base.metrics.clone(),
    });
    let app = build_router(st);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    HttpHandle { base_url: format!("http://{addr}"), join }
}

fn get_auth(client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
    client.get(url).bearer_auth(OWNER_TOKEN)
}

#[tokio::test]
async fn console_static_serving_fallback_gzip_and_meta() {
    let env = spawn_env(PG17_HOST).await;
    let http = env.start_http().await;
    let client = reqwest::Client::new();

    let no_follow = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let r0 = no_follow.get(format!("{}/console", http.base_url)).send().await.unwrap();
    assert_eq!(r0.status(), 302, "bare /console redirects to canonical /console/");
    assert_eq!(r0.headers().get("location").and_then(|v| v.to_str().ok()), Some("/console/"));

    let r = client.get(format!("{}/console", http.base_url)).send().await.expect("GET /console follows redirect to /console/");
    assert_eq!(r.status(), 200);
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert!(ct.starts_with("text/html"), "content-type {ct}");
    assert_eq!(r.headers().get("x-content-type-options").and_then(|v| v.to_str().ok()), Some("nosniff"));
    assert_eq!(r.headers().get("x-frame-options").and_then(|v| v.to_str().ok()), Some("DENY"));
    assert_eq!(r.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("no-cache"));
    let csp = r.headers().get("content-security-policy").and_then(|v| v.to_str().ok()).unwrap_or("");
    assert!(csp.contains("default-src 'self'") && csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"), "strict CSP on console: {csp}");
    let html = r.text().await.expect("html body");
    assert!(html.contains("<div id=\"root\">"), "real built SPA index.html embedded (not fallback placeholder): {html}");
    assert!(html.contains("src=\"/console/assets/"), "served index.html rewrites asset src to absolute /console/ path so bare /console never resolves to root /assets");

    let cb_html: String = client.get(format!("{}/console/auth/callback?code=abc&state=xyz", http.base_url)).send().await.unwrap().text().await.unwrap();
    assert!(cb_html.contains("src=\"/console/assets/"), "OAuth callback page under nested path also gets absolute /console/ asset URLs");

    for p in ["/console/", "/console/auth/callback?code=abc&state=xyz", "/console/spaces/123/lab"] {
        let resp = client.get(format!("{}{}", http.base_url, p)).send().await.expect("spa route");
        assert_eq!(resp.status(), 200, "SPA fallback 200 for {p}");
        let body = resp.text().await.unwrap_or_default();
        assert!(body.contains("<div id=\"root\">"), "SPA fallback serves index.html for {p}");
    }

    let missing = client.get(format!("{}/console/assets/does-not-exist-999.js", http.base_url)).send().await.unwrap();
    assert_eq!(missing.status(), 404, "missing hashed asset must 404, not return HTML 200");
    let traversal = client.get(format!("{}/console/..%2f..%2fCargo.toml", http.base_url)).send().await.unwrap();
    assert_ne!(traversal.status(), 200, "path traversal must not return 200");

    let asset_rel = html.find("assets/").map(|pos| {
        let rest = &html[pos..];
        let end = rest.find('"').or_else(|| rest.find('\'')).unwrap_or(rest.len());
        &rest[..end]
    });
    assert!(asset_rel.is_some(), "hashed asset path found in embedded index.html");
    let asset_rel = asset_rel.unwrap();
    let asset_resp = client
        .get(format!("{}/console/{}", http.base_url, asset_rel))
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .expect("get embedded hashed asset");
    assert_eq!(asset_resp.status(), 200);
    assert_eq!(asset_resp.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("public, max-age=31536000, immutable"));
    assert_eq!(asset_resp.headers().get("content-encoding").and_then(|v| v.to_str().ok()), Some("gzip"), "precompressed gzip served when client accepts gzip");
    let gz_bytes = asset_resp.bytes().await.unwrap();
    assert!(gz_bytes.len() > 2 && gz_bytes[0] == 0x1f && gz_bytes[1] == 0x8b, "valid gzip magic bytes");

    let unauth_meta = client.get(format!("{}/v1/console/meta", http.base_url)).send().await.unwrap();
    assert_eq!(unauth_meta.status(), 401, "meta endpoint requires auth");
    let pub_cfg: Value = client.get(format!("{}/v1/console/public-config", http.base_url)).send().await.unwrap().json().await.unwrap();
    assert_eq!(pub_cfg["console_enabled"], true);

    let meta: Value = get_auth(&client, &format!("{}/v1/console/meta", http.base_url)).send().await.unwrap().json().await.unwrap();
    assert_eq!(meta["auth"]["principal_id"], "local:owner");
    assert_eq!(meta["ui"]["bundle_present"], true);
    assert_eq!(meta["features"]["transfer_enabled"], true);
    assert!(meta["auth"]["token_scopes"].as_array().unwrap().len() == 7);

    let disabled_http = start_http_custom(&env.state, |cfg| cfg.console.enabled = false).await;
    let r_dis = client.get(format!("{}/console", disabled_http.base_url)).send().await.unwrap();
    assert_eq!(r_dis.status(), 401, "/console not served when disabled; unknown path hits auth fallback for unauthenticated client");
    let r_dis_auth = get_auth(&client, &format!("{}/console", disabled_http.base_url)).send().await.unwrap();
    assert_eq!(r_dis_auth.status(), 404, "authenticated request gets 404 fallback when /console is disabled");
}

#[tokio::test]
async fn console_cors_preflight_outer_of_auth_and_whitelist() {
    let env = spawn_env(PG17_HOST).await;

    let mut bad_cfg = env.state.cfg.clone();
    bad_cfg.console.cors_allowed_origins = vec!["*".into()];
    assert!(bad_cfg.validate_console().is_err(), "wildcard CORS origin must fail validation");

    let default_http = env.start_http().await;
    let client = reqwest::Client::new();
    let pre_default = client
        .request(reqwest::Method::OPTIONS, format!("{}/v1/spaces", default_http.base_url))
        .header("Origin", "https://portal.example.com")
        .header("Access-Control-Request-Method", "GET")
        .send()
        .await
        .unwrap();
    assert!(pre_default.headers().get("access-control-allow-origin").is_none(), "no CORS allowed by default (same-origin only)");

    let cors_http = start_http_custom(&env.state, |cfg| {
        cfg.console.cors_allowed_origins = vec!["https://portal.example.com".into(), "http://tauri.localhost".into()];
    })
    .await;
    let pre = client
        .request(reqwest::Method::OPTIONS, format!("{}/v1/spaces", cors_http.base_url))
        .header("Origin", "https://portal.example.com")
        .header("Access-Control-Request-Method", "GET")
        .header("Access-Control-Request-Headers", "authorization")
        .send()
        .await
        .expect("preflight");
    assert_eq!(pre.status(), 200, "CORS preflight short-circuits before auth middleware (200, not 401)");
    assert_eq!(pre.headers().get("access-control-allow-origin").and_then(|v| v.to_str().ok()), Some("https://portal.example.com"));

    let evil = client
        .request(reqwest::Method::OPTIONS, format!("{}/v1/spaces", cors_http.base_url))
        .header("Origin", "https://evil.example.com")
        .header("Access-Control-Request-Method", "GET")
        .send()
        .await
        .unwrap();
    assert!(evil.headers().get("access-control-allow-origin").is_none(), "undeclared origin not granted CORS header");
}

#[tokio::test]
async fn console_space_acl_and_cross_tenant_isolation() {
    let env = spawn_env(PG17_HOST).await;
    let (space_a, _) = env.create_space("agent_experience").await;
    let (space_b, _) = env.create_space("agent_experience").await;

    env.call(
        &env.owner_auth(),
        "memtrace_remember",
        json!({"kind": "episode", "space_id": space_a, "content": "内部机密口令 ALPHASECRET7721 位于地下三层机房", "sync": "indexed"}),
    )
    .await;

    env.grant(space_b, "usr:bob", &[ScopeName::Read, ScopeName::Write]).await;
    let bob_token = env.issue_token("usr:bob", &[ScopeName::Read, ScopeName::Write], false, Some(vec![space_b])).await;

    let http = env.start_http().await;
    let client = reqwest::Client::new();

    for path in ["episodes", "assertions", "procedures", "branches", "summary", "proposals", "conflict-sets", "jobs"] {
        let r = client
            .get(format!("{}/v1/spaces/{}/{}", http.base_url, space_a, path))
            .bearer_auth(&bob_token)
            .send()
            .await
            .unwrap();
        let st = r.status();
        let body_text = r.text().await.unwrap_or_default();
        assert_eq!(st, 403, "usr:bob without grant on space_a must get 403 on {path} (got body: {body_text})");
    }

    let owner_r = get_auth(&client, &format!("{}/v1/spaces/{}/episodes?q=ALPHASECRET7721", http.base_url, space_a)).send().await.unwrap();
    assert_eq!(owner_r.status(), 200);
    let body: Value = owner_r.json().await.unwrap();
    assert_eq!(body["items"].as_array().unwrap().len(), 1, "q filter finds episode by keyword");
    assert!(body["items"][0]["preview_text"].as_str().unwrap_or("").contains("ALPHASECRET7721"));

    let bob_b = client.get(format!("{}/v1/spaces/{}/episodes", http.base_url, space_b)).bearer_auth(&bob_token).send().await.unwrap();
    assert_eq!(bob_b.status(), 200, "usr:bob can list his own granted space_b");

    let cross_tenant_auth = AuthContext::new(Uuid::from_u128(4242), "usr:mallory", [ScopeName::Read]).unwrap();
    let res = env
        .state
        .engine
        .console_list_episodes(&cross_tenant_auth, space_a, &Default::default())
        .await;
    assert!(res.is_err(), "cross-tenant call must not read other tenant's space data");
}

#[tokio::test]
async fn console_gap01_lists_pagination_details_tombstones_and_summary() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _branch_id) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();
    let http = env.start_http().await;
    let client = reqwest::Client::new();

    let mut ep_ids = Vec::new();
    for i in 0..5 {
        let r = env
            .call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": format!("第{i}条关于分布式缓存键空间序号 {i} 的记录内容"), "sync": "indexed"}))
            .await;
        ep_ids.push(r["episode_id"].as_str().unwrap().to_string());
    }

    let page1: Value = get_auth(&client, &format!("{}/v1/spaces/{}/episodes?limit=2", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    let items1 = page1["items"].as_array().unwrap();
    assert_eq!(items1.len(), 2);
    assert!(page1["next_cursor"].is_string(), "page 1 returns next_cursor");
    let cur = page1["next_cursor"].as_str().unwrap().to_string();

    let page2: Value = get_auth(&client, &format!("{}/v1/spaces/{}/episodes?limit=2&cursor={}", http.base_url, space_id, cur)).send().await.unwrap().json().await.unwrap();
    let items2 = page2["items"].as_array().unwrap();
    assert_eq!(items2.len(), 2);
    for a in items1 {
        for b in items2 {
            assert_ne!(a["episode_id"], b["episode_id"], "cursor pages must not overlap");
        }
    }

    let detail: Value = get_auth(&client, &format!("{}/v1/spaces/{}/episodes/{}", http.base_url, space_id, ep_ids[0])).send().await.unwrap().json().await.unwrap();
    assert!(detail["content"]["inline_text"].as_str().unwrap_or("").contains("分布式缓存"));

    // Entity + two revisions of assertion value via correct.
    let subj = env.create_entity(space_id, "张三", "Person").await;
    let w1 = env
        .call(&owner, "memtrace_remember", json!({
            "kind": "fact", "space_id": space_id, "content": "张三目前住在杭州",
            "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": "杭州"}
        }))
        .await;
    assert_eq!(w1["status"], "committed");
    let list_a1: Value = get_auth(&client, &format!("{}/v1/spaces/{}/assertions?predicate_id=lives_in_city&limit=5", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    assert_eq!(list_a1["items"].as_array().unwrap().len(), 1, "assertion listed with object_value and effective_state");
    assert_eq!(list_a1["items"][0]["object_value"], json!("杭州"));
    assert!(list_a1["items"][0]["effective_state"].is_string());
    let aid = list_a1["items"][0]["assertion_id"].as_str().unwrap().to_string();

    let corr = env
        .call(&owner, "memtrace_correct", json!({
            "target_kind": "assertion", "mode": "correct", "space_id": space_id, "item_id": aid,
            "reason": "用户搬到上海", "replacement": {"object_value": "上海"}
        }))
        .await;
    assert_eq!(corr["status"], "applied");

    let adetail: Value = get_auth(&client, &format!("{}/v1/spaces/{}/assertions/{}", http.base_url, space_id, aid)).send().await.unwrap().json().await.unwrap();
    let revs = adetail["revisions"].as_array().unwrap();
    assert!(revs.len() >= 2, "assertion detail includes all revisions");
    let vals: Vec<String> = revs.iter().map(|r| r["object_value"].as_str().unwrap_or("").to_string()).collect();
    assert!(vals.contains(&"杭州".to_string()) && vals.contains(&"上海".to_string()), "revisions include both old and new object_value: {vals:?}");

    // Rule -> creates candidate procedure AND activate_rule proposal.
    let rule_out = env
        .call(&owner, "memtrace_remember", json!({
            "kind": "rule", "space_id": space_id, "content": "当收到退款工单时先核对订单流水再执行退款核对"
        }))
        .await;
    let _ = rule_out;

    let props: Value = get_auth(&client, &format!("{}/v1/spaces/{}/proposals?status=pending", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    let pitems = props["items"].as_array().unwrap();
    assert!(!pitems.is_empty(), "GAP-03 proposals endpoint lists pending proposals");
    assert!(pitems.iter().any(|p| p["kind"] == "activate_rule"), "activate_rule proposal listed (invisible via old conflict list)");
    let pid = pitems[0]["proposal_id"].as_str().unwrap().to_string();
    let pone: Value = get_auth(&client, &format!("{}/v1/spaces/{}/proposals/{}", http.base_url, space_id, pid)).send().await.unwrap().json().await.unwrap();
    assert_eq!(pone["proposal_id"], pid);
    assert!(pone["payload"].is_object());

    let procs: Value = get_auth(&client, &format!("{}/v1/spaces/{}/procedures?limit=20", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    let procs_arr = procs["items"].as_array().unwrap();
    assert!(!procs_arr.is_empty(), "procedures listed from rule write");
    let proc_id = procs_arr[0]["procedure_id"].as_str().unwrap().to_string();
    let pcd: Value = get_auth(&client, &format!("{}/v1/spaces/{}/procedures/{}", http.base_url, space_id, proc_id)).send().await.unwrap().json().await.unwrap();
    assert_eq!(pcd["procedure_id"], proc_id);
    assert!(pcd["current"].is_object());
    assert!(!pcd["versions"].as_array().unwrap().is_empty());

    // Episode erase tombstone + legal_hold block.
    let legal_ep = env
        .call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "受法律保留保护的证据材料", "sync": "indexed"}))
        .await;
    let legal_id = legal_ep["episode_id"].as_str().unwrap();
    let held_uuid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO episodes (tenant_id, space_id, episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content, blob_sha256, blob_bytes, content_sha256, search_body, sensitivity, retention_until, legal_hold, erased_at, import_batch_id, created_at)
         SELECT tenant_id, space_id, $3, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content, blob_sha256, blob_bytes, content_sha256, search_body, sensitivity, retention_until, true, erased_at, import_batch_id, clock_timestamp()
         FROM episodes WHERE space_id=$1 AND episode_id=$2",
    )
    .bind(space_id)
    .bind(Uuid::parse_str(legal_id).unwrap())
    .bind(held_uuid)
    .execute(&env.store.admin_pool)
    .await
    .unwrap();
    let legal_target = held_uuid.to_string();
    let hold_err = env
        .call_err(&owner, "memtrace_correct", json!({"target_kind": "episode", "mode": "erase", "space_id": space_id, "item_id": legal_target, "reason": "should fail"}))
        .await;
    assert_eq!(hold_err.code, "MTX-LEGAL-HOLD", "legal_hold blocks erasure at DB layer: {hold_err:?}");

    let erase_target = ep_ids[4].clone();
    env.call(&owner, "memtrace_correct", json!({"target_kind": "episode", "mode": "erase", "space_id": space_id, "item_id": erase_target, "reason": "user deletion"})).await;
    let after_erase: Value = get_auth(&client, &format!("{}/v1/spaces/{}/episodes/{}", http.base_url, space_id, erase_target)).send().await.unwrap().json().await.unwrap();
    assert_eq!(after_erase["episode_id"], erase_target, "erased episode metadata still readable");
    assert!(after_erase["erased_at"].is_string());
    assert!(after_erase["content"].is_null());

    let excl: Value = get_auth(&client, &format!("{}/v1/spaces/{}/episodes?include_erased=false&limit=50", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    assert!(excl["items"].as_array().unwrap().iter().all(|e| e["episode_id"] != json!(erase_target)), "include_erased=false hides erased episode");

    let branches: Value = get_auth(&client, &format!("{}/v1/spaces/{}/branches", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    assert!(branches["default_branch_id"].is_string());
    assert!(!branches["branches"].as_array().unwrap().is_empty());

    let summary: Value = get_auth(&client, &format!("{}/v1/spaces/{}/summary", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    assert!(summary["jobs_by_status"]["queued"].is_number());
    assert_eq!(summary["jobs_by_status"].as_object().unwrap().len(), 7);
    assert!(summary["latest_commit"]["author_principal_id"].is_string());
    assert!(summary["latest_commit"]["local_seq"].as_i64().unwrap() > 0);

    let jobs: Value = get_auth(&client, &format!("{}/v1/spaces/{}/jobs?status=queued", http.base_url, space_id)).send().await.unwrap().json().await.unwrap();
    assert!(jobs["items"].is_array() && jobs["counts_by_status"].is_object());
}

#[tokio::test]
async fn console_gap04_and_gap09_safety_hardening() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, branch_id) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    for i in 0..6 {
        env.call(
            &owner,
            "memtrace_remember",
            json!({"kind": "episode", "space_id": space_id, "content": format!("上海 居住 城市 用户地址 详细记录第{}段，包含较多填充文本用于消耗上下文预算。", i).repeat(6), "sync": "indexed"}),
        )
        .await;
    }

    // ContextPack channels ablation via contextInput new optional channels/top_k fields.
    let ctx_bm25 = env
        .call(&owner, "memtrace_context", json!({"space_ids": [space_id], "query": "用户住在上海", "token_budget": 256, "channels": ["bm25"], "top_k": 30}))
        .await;
    assert!(ctx_bm25["pack_id"].is_string());
    assert!(ctx_bm25["sections"].is_array());

    let ctx_dense = env
        .call(&owner, "memtrace_context", json!({"space_ids": [space_id], "query": "上海", "token_budget": 256, "channels": ["dense"], "top_k": 30}))
        .await;
    assert!(ctx_dense["pack_id"].is_string());

    let why = env
        .call(&owner, "memtrace_inspect", json!({"kind": "why_recalled", "space_id": space_id, "pack_id": ctx_bm25["pack_id"], "limit": 5}))
        .await;
    assert!(why["records"].is_array(), "inspect envelope uses records");
    let tr_items = why["records"][0]["trace"]["items"].as_array().expect("trace items");
    assert!(!tr_items.is_empty());
    assert!(tr_items[0]["uri"].is_string(), "trace items include uri for exact correlation");
    assert!(tr_items[0]["channels"].is_object() || tr_items[0]["channels"].is_null(), "trace items carry channels map");

    let hist = env.call(&owner, "memtrace_inspect", json!({"kind": "history", "space_id": space_id, "limit": 3})).await;
    assert!(hist["records"][0]["author_principal_id"].is_string(), "inspect history now returns author_principal_id");
    assert!(hist["records"][0].get("parent_commit_id").is_some());


    // GAP-09b: accept_edit without edited_content must be rejected and leave conflict open.
    let p1 = env.auth_for("agent:p1", &[ScopeName::Read, ScopeName::Write]);
    let p2 = env.auth_for("agent:p2", &[ScopeName::Read, ScopeName::Write]);
    env.grant(space_id, "agent:p1", &[ScopeName::Read, ScopeName::Write]).await;
    env.grant(space_id, "agent:p2", &[ScopeName::Read, ScopeName::Write]).await;
    let subj = env.create_entity(space_id, "测试人", "Person").await;
    env.call(&p1, "memtrace_remember", json!({"kind": "fact", "space_id": space_id, "content": "p1称住南京", "source_kind": "peer_agent", "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": "南京"}})).await;
    env.call(&p2, "memtrace_remember", json!({"kind": "fact", "space_id": space_id, "content": "p2称住武汉", "source_kind": "peer_agent", "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": "武汉"}})).await;

    let revs_inspect = env.call(&owner, "memtrace_inspect", json!({"kind": "revisions", "space_id": space_id, "limit": 2})).await;
    assert!(revs_inspect["records"][0].get("epistemic_origin").is_some());
    assert!(revs_inspect["records"][0].get("object_value").is_some());

    let cs = env.call(&owner, "memtrace_conflict", json!({"action": "list", "space_id": space_id})).await;
    let open_before: Vec<&Value> = cs["conflicts"].as_array().unwrap().iter().filter(|c| c["status"] == "open").collect();
    assert!(!open_before.is_empty(), "conflict set created");
    let cid = open_before[0]["conflict_id"].as_str().unwrap().to_string();

    let err_missing = env
        .call_err(&owner, "memtrace_conflict", json!({"action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_edit"}))
        .await;
    assert!(err_missing.is_protocol || err_missing.code.starts_with("MTX-"));

    let err_ws = env
        .call_err(&owner, "memtrace_conflict", json!({"action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_edit", "edited_content": "   "}))
        .await;
    let _ = err_ws;

    // Verify conflict status is STILL open after invalid accept_edit attempts!
    let st_after: String = sqlx::query_scalar("SELECT status FROM conflict_sets WHERE space_id=$1 AND conflict_id=$2")
        .bind(space_id)
        .bind(Uuid::parse_str(&cid).unwrap())
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(st_after, "open", "failed accept_edit must NOT mark conflict as resolved");

    // Unknown resolution rejected by schema enum.
    let err_bad = env
        .call_err(&owner, "memtrace_conflict", json!({"action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "totally_unknown_value"}))
        .await;
    assert!(err_bad.is_protocol || err_bad.code.contains("PARAM") || err_bad.code.starts_with("MTX-"), "unknown resolution rejected: {}", err_bad.code);

    // Valid accept_edit succeeds.
    let ok_res = env
        .call(&owner, "memtrace_conflict", json!({"action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_edit", "edited_content": "上海（核实后）"}))
        .await;
    assert_eq!(ok_res["resolved"], true);

    // GAP-09c: propose mode does NOT apply dedupe/hierarchy immediate writes.
    let con_p = env
        .call(&owner, "memtrace_consolidate", json!({"target": "space", "mode": "propose", "space_id": space_id}))
        .await;
    assert_eq!(con_p["status"], "completed");
    assert_eq!(con_p["summary"]["mode_commit"], false);
    assert_eq!(con_p["summary"]["dedupe_links"], 0, "propose mode must not apply dedupe writes");
    assert_eq!(con_p["summary"]["dirty_summaries_recomputed"], 0, "propose mode must not recompute hierarchy writes");

    // GAP-09d: branch merge output includes target_branch_id and passes branchOutput schema validation.
    let f = env.call(&owner, "memtrace_branch", json!({"action": "fork", "space_id": space_id, "new_branch_name": "test-merge-src"})).await;
    let src_bid = f["branch_id"].as_str().unwrap().to_string();
    assert_ne!(src_bid, branch_id.to_string());
    let m = env
        .call(&owner, "memtrace_branch", json!({"action": "merge", "space_id": space_id, "branch_id": src_bid, "target_branch_id": branch_id.to_string(), "dry_run": true}))
        .await;
    assert_eq!(m["status"], "dry_run");
    assert_eq!(m["target_branch_id"], json!(branch_id.to_string()), "branch merge output includes target_branch_id");
}

#[tokio::test]
async fn console_gap01_outputs_pass_engine_schema_and_unexpected_shapes() {
    // Direct Engine methods (non-tool REST endpoints) use SResult<Value> and never touch mcp tool schemas.
    // Cross-space proposal detail must not leak other space proposals in same tenant.
    let env = spawn_env(PG17_HOST).await;
    let (sa, _) = env.create_space("agent_experience").await;
    let (sb, _) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    env.call(&owner, "memtrace_remember", json!({"kind": "rule", "space_id": sa, "content": "报销前先检查发票抬头"})).await;
    let props_a = env.state.engine.console_list_proposals(&owner, sa, &Default::default()).await.unwrap();
    let items_a = props_a["items"].as_array().unwrap();
    assert_eq!(items_a.len(), 1);
    let pid = items_a[0]["proposal_id"].as_str().unwrap();

    // Same owner querying proposal via space_b scope must not find it.
    let err = env.state.engine.console_get_proposal(&owner, sb, Uuid::parse_str(pid).unwrap()).await;
    assert!(err.is_err(), "proposal from space_a not readable via space_b path: {err:?}");
    assert_eq!(err.err().map(|e: StoreError| e.code).unwrap_or_default(), "MTX-NOT-FOUND");
}

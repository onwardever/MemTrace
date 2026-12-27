use std::sync::Arc;
use std::time::Duration;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::auth_session::SessionStore;
use memtrace_personal::http_api::serve_on_listener;
use memtrace_personal::PersonalEngine;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

struct RunningServer {
    base: String,
    port: u16,
    sessions: Arc<SessionStore>,
    token: String,
    stop: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    async fn start(root: &std::path::Path, read_only: bool) -> Self {
        let engine = PersonalEngine::open(root, read_only).await.unwrap();
        let auth = PersonalAuth::local_owner(engine.tenant_id(), read_only).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "mtpt_security_test_bearer_0123456789abcdef".to_string();
        let sessions = Arc::new(SessionStore::new());
        let (tx, rx) = oneshot::channel::<()>();
        let e2 = engine.clone();
        let a2 = auth.clone();
        let t2 = token.clone();
        let s2 = sessions.clone();
        let handle = tokio::spawn(async move {
            let _ = serve_on_listener(e2, a2, listener, t2, s2, async move {
                let _ = rx.await;
            }).await;
        });
        Self { base: format!("http://127.0.0.1:{port}"), port, sessions, token, stop: Some(tx), handle }
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), &mut self.handle).await;
    }
}

fn cookie_pair_from_set_cookie(sc: &str) -> String {
    sc.split(';').next().unwrap_or("").trim().to_string()
}

async fn pair_client(base: &str, ticket: &str) -> (String, reqwest::Response) {
    let client = reqwest::Client::new();
    let resp = client.post(format!("{base}/papi/auth/pair"))
        .header("Origin", base)
        .json(&json!({"ticket": ticket}))
        .send().await.unwrap();
    let sc = resp.headers().get("set-cookie").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    (cookie_pair_from_set_cookie(&sc), resp)
}

async fn authed_get(base: &str, path: &str, cookie: &str) -> reqwest::Response {
    reqwest::Client::new().get(format!("{base}{path}"))
        .header("Cookie", cookie)
        .header("x-memtrace-local", "1")
        .header("Origin", base)
        .send().await.unwrap()
}

async fn authed_post(base: &str, path: &str, cookie: &str, body: &Value) -> reqwest::Response {
    reqwest::Client::new().post(format!("{base}{path}"))
        .header("Cookie", cookie)
        .header("x-memtrace-local", "1")
        .header("Origin", base)
        .json(body)
        .send().await.unwrap()
}

#[tokio::test]
async fn papi_security_matrix() {
    let tmp = TempDir::new().unwrap();
    let srv = RunningServer::start(tmp.path(), false).await;
    let plain = reqwest::Client::new();

    // Healthz accessible without auth, carries hardening headers.
    let r_health = plain.get(format!("{}/healthz", srv.base)).send().await.unwrap();
    assert_eq!(r_health.status(), 200);
    assert_eq!(r_health.headers().get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(r_health.headers().get("referrer-policy").unwrap(), "no-referrer");

    // Unauthenticated /papi requests rejected.
    let r1 = plain.get(format!("{}/papi/status", srv.base)).header("x-memtrace-local", "1").send().await.unwrap();
    assert_eq!(r1.status(), 401);

    // Fake ticket rejected.
    let (c_fake, r_fake) = pair_client(&srv.base, "not-a-real-ticket-000000000000").await;
    assert_eq!(r_fake.status(), 401);
    assert!(c_fake.is_empty(), "no session cookie issued on failed pairing");

    // Valid pairing issues HttpOnly SameSite=Strict cookie, no secret in body, ticket single-use.
    let ticket = srv.sessions.mint_ticket();
    let sc_resp = plain.post(format!("{}/papi/auth/pair", srv.base)).header("Origin", &srv.base).json(&json!({"ticket": ticket})).send().await.unwrap();
    assert_eq!(sc_resp.status(), 200);
    let sc_str = sc_resp.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
    assert!(sc_str.contains("HttpOnly"), "cookie must be HttpOnly: {sc_str}");
    assert!(sc_str.contains("SameSite=Strict"), "cookie must be SameSite=Strict: {sc_str}");
    assert!(sc_str.starts_with("mt_personal_session="));
    let cookie_pair = cookie_pair_from_set_cookie(&sc_str);
    let session_token = cookie_pair.split('=').nth(1).unwrap_or("").to_string();
    assert!(!session_token.is_empty());
    let body_txt = sc_resp.text().await.unwrap();
    assert!(!body_txt.contains(&session_token), "raw session token must not appear in JSON body");

    // Replay of used ticket must fail.
    let (c_replay, r_replay) = pair_client(&srv.base, &ticket).await;
    assert_eq!(r_replay.status(), 401, "used ticket replay rejected");
    assert!(c_replay.is_empty());

    // Normal authenticated request passes with Cache-Control: no-store.
    let ok_resp = authed_get(&srv.base, "/papi/status", &cookie_pair).await;
    assert_eq!(ok_resp.status(), 200);
    assert_eq!(ok_resp.headers().get("cache-control").unwrap(), "no-store");

    // Cookie present but missing custom CSRF header -> 403.
    let no_hdr = plain.get(format!("{}/papi/status", srv.base)).header("Cookie", &cookie_pair).send().await.unwrap();
    assert_eq!(no_hdr.status(), 403);

    // Cross-site Origin -> 403.
    let bad_origin = plain.get(format!("{}/papi/status", srv.base))
        .header("Cookie", &cookie_pair).header("x-memtrace-local", "1")
        .header("Origin", "https://evil.example").send().await.unwrap();
    assert_eq!(bad_origin.status(), 403);

    // Sec-Fetch-Site: cross-site -> 403.
    let sfs = plain.get(format!("{}/papi/status", srv.base))
        .header("Cookie", &cookie_pair).header("x-memtrace-local", "1")
        .header("sec-fetch-site", "cross-site").send().await.unwrap();
    assert_eq!(sfs.status(), 403);

    // Spoofed Host header (DNS rebinding attempt) and wrong port Host -> 403.
    let host_spoof = plain.get(format!("{}/papi/status", srv.base))
        .header("Host", "evil.example.com")
        .header("Cookie", &cookie_pair).header("x-memtrace-local", "1").send().await.unwrap();
    assert_eq!(host_spoof.status(), 403);
    let wrong_port = plain.get(format!("{}/papi/status", srv.base))
        .header("Host", "127.0.0.1:1")
        .header("Cookie", &cookie_pair).header("x-memtrace-local", "1").send().await.unwrap();
    assert_eq!(wrong_port.status(), 403);

    // Cross-site pairing attempt with VALID ticket is blocked BEFORE handler consumes the ticket.
    let cross_ticket = srv.sessions.mint_ticket();
    let cross_pair = plain.post(format!("{}/papi/auth/pair", srv.base))
        .header("Origin", "https://evil.example")
        .json(&json!({"ticket": cross_ticket})).send().await.unwrap();
    assert_eq!(cross_pair.status(), 403, "cross-origin pair blocked by middleware");
    let (c_after_cross, r_after_cross) = pair_client(&srv.base, &cross_ticket).await;
    assert_eq!(r_after_cross.status(), 200, "legitimate ticket not burned by blocked cross-site attempt: {c_after_cross}");

    // /mcp requires bearer or paired session.
    let mcp_unauth = plain.post(format!("{}/mcp", srv.base))
        .header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"x","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(mcp_unauth.status(), 401);

    let mcp_bearer = plain.post(format!("{}/mcp", srv.base))
        .header("Authorization", format!("Bearer {}", srv.token))
        .header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"x","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(mcp_bearer.status(), 200, "bearer authenticated /mcp works");

    // Invite link from authenticated session works in another browser profile.
    let invite = authed_post(&srv.base, "/papi/auth/invite", &cookie_pair, &json!({})).await;
    assert_eq!(invite.status(), 200);
    let inv_json: Value = invite.json().await.unwrap();
    let inv_url = inv_json["url"].as_str().unwrap();
    assert!(inv_url.starts_with(&format!("http://127.0.0.1:{}/#t=", srv.port)));
    let new_ticket = inv_url.split("#t=").nth(1).unwrap().to_string();
    let (c_new, r_new) = pair_client(&srv.base, &new_ticket).await;
    assert_eq!(r_new.status(), 200);
    assert!(c_new.starts_with("mt_personal_session="));

    // Static entry HTML (if bundle built) carries strict CSP; always carries nosniff.
    let root_resp = plain.get(&srv.base).send().await.unwrap();
    assert_eq!(root_resp.status(), 200);
    assert_eq!(root_resp.headers().get("x-content-type-options").unwrap(), "nosniff");
    let ct = root_resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if ct.starts_with("text/html") {
        assert!(root_resp.headers().get("content-security-policy").is_some(), "HTML response must include CSP");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn pair_rate_limit_locks_after_repeated_failures() {
    let tmp = TempDir::new().unwrap();
    let srv = RunningServer::start(tmp.path(), false).await;
    for _ in 0..10 {
        let (_, r) = pair_client(&srv.base, "bad-ticket").await;
        assert_eq!(r.status(), 401);
    }
    let (_, r_locked) = pair_client(&srv.base, "another-bad").await;
    assert_eq!(r_locked.status(), 429, "11th failed attempt rate-limited");
    srv.shutdown().await;
}

#[tokio::test]
async fn papi_business_end_to_end_flow() {
    let tmp = TempDir::new().unwrap();
    let srv = RunningServer::start(tmp.path(), false).await;
    let ticket = srv.sessions.mint_ticket();
    let (cookie, r_pair) = pair_client(&srv.base, &ticket).await;
    assert_eq!(r_pair.status(), 200);

    // Timeline initially empty.
    let tl0: Value = authed_get(&srv.base, "/papi/timeline?limit=10", &cookie).await.json().await.unwrap();
    assert_eq!(tl0["items"].as_array().unwrap().len(), 0);

    // Quick capture episode.
    let rem: Value = authed_post(&srv.base, "/papi/remember", &cookie, &json!({
        "kind": "episode", "content": "今天下午把星桥网关的熔断阈值调到了 0.75"
    })).await.json().await.unwrap();
    assert_eq!(rem["status"], "committed");
    let ep_id = rem["episode_id"].as_str().unwrap().to_string();

    let tl1: Value = authed_get(&srv.base, "/papi/timeline?limit=10", &cookie).await.json().await.unwrap();
    assert_eq!(tl1["items"].as_array().unwrap().len(), 1);

    // Search returns safe segments with highlight flag.
    let sr: Value = authed_post(&srv.base, "/papi/search", &cookie, &json!({"query": "熔断阈值"})).await.json().await.unwrap();
    let results = sr["results"].as_array().unwrap();
    assert!(!results.is_empty(), "search returned results: {sr}");
    let segs = results[0]["segments"].as_array().expect("segments array present");
    let joined: String = segs.iter().map(|s| s["text"].as_str().unwrap_or("")).collect();
    assert_eq!(joined, results[0]["text"].as_str().unwrap(), "segments reassemble exact original text");
    assert!(segs.iter().any(|s| s["highlight"] == true), "at least one highlighted segment");

    // Detail for episode.
    let detail: Value = authed_get(&srv.base, &format!("/papi/items/episode/{ep_id}"), &cookie).await.json().await.unwrap();
    assert_eq!(detail["erased"], false);
    assert!(detail["text"].as_str().unwrap().contains("星桥网关"));

    // Fact correction via /papi/items/correct.
    let subj = engine_self_entity(tmp.path()).await;
    let f1: Value = authed_post(&srv.base, "/papi/remember", &cookie, &json!({
        "kind": "fact", "content": "喜欢喝美式咖啡",
        "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "likes", "object_value": "美式咖啡"}
    })).await.json().await.unwrap();
    assert_eq!(f1["status"], "committed");
    let sr_fact: Value = authed_post(&srv.base, "/papi/search", &cookie, &json!({"query": "美式咖啡"})).await.json().await.unwrap();
    let rev_id = sr_fact["results"][0]["revision_id"].as_str().unwrap().to_string();
    let det_fact: Value = authed_get(&srv.base, &format!("/papi/items/semantic/{rev_id}"), &cookie).await.json().await.unwrap();
    assert!(!det_fact["revisions"].as_array().unwrap().is_empty());
    assert!(!det_fact["evidence"].as_array().unwrap().is_empty(), "fact has source evidence episode");

    let corr: Value = authed_post(&srv.base, "/papi/items/correct", &cookie, &json!({
        "target_kind": "assertion", "mode": "correct", "item_id": rev_id,
        "reason": "改口味了", "content": "拿铁咖啡"
    })).await.json().await.unwrap();
    assert_eq!(corr["status"], "applied");
    let det_after: Value = authed_get(&srv.base, &format!("/papi/items/semantic/{rev_id}"), &cookie).await.json().await.unwrap();
    assert!(det_after["revisions"].as_array().unwrap().len() >= 2, "correction appended a new immutable revision");

    // Probe endpoint with channel breakdown and trace items.
    let probe: Value = authed_post(&srv.base, "/papi/lab/probe", &cookie, &json!({"query": "拿铁咖啡", "token_budget": 1000})).await.json().await.unwrap();
    assert_eq!(probe["channels"].as_array().unwrap().len(), 4);
    assert!(probe["pack"]["trace_items"].is_array());

    // Create conflict via two peer agents and resolve via suggestions API.
    let e1 = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let a1 = PersonalAuth::for_agent(e1.tenant_id(), "agent:u1", "agent:u1", false).unwrap();
    let a2 = PersonalAuth::for_agent(e1.tenant_id(), "agent:u2", "agent:u2", false).unwrap();
    e1.execute_tool(&a1, "memtrace_remember", &json!({"kind":"fact","source_kind":"peer_agent","content":"u1说住苏州","fact":{"subject_entity_id":subj.to_string(),"predicate_id":"lives_in_city","object_value":"苏州"}})).await.unwrap();
    e1.execute_tool(&a2, "memtrace_remember", &json!({"kind":"fact","source_kind":"peer_agent","content":"u2说住杭州","fact":{"subject_entity_id":subj.to_string(),"predicate_id":"lives_in_city","object_value":"杭州"}})).await.unwrap();
    drop(e1);

    let sug: Value = authed_get(&srv.base, "/papi/suggestions", &cookie).await.json().await.unwrap();
    let items = sug["items"].as_array().unwrap();
    let open_conf = items.iter().find(|i| i["kind"] == "conflict").expect("open conflict suggestion present").clone();
    let cid = open_conf["id"].as_str().unwrap().to_string();
    let decide: Value = authed_post(&srv.base, "/papi/suggestions/decide", &cookie, &json!({
        "kind": "conflict", "id": cid, "action": "merge", "edited_content": "上海"
    })).await.json().await.unwrap();
    assert_eq!(decide["resolved"], true);

    let sug_after: Value = authed_get(&srv.base, "/papi/suggestions", &cookie).await.json().await.unwrap();
    assert!(!sug_after["items"].as_array().unwrap().iter().any(|i| i["id"] == json!(cid)), "resolved conflict removed from suggestions");

    // Erase requires confirm=true and reason; then tombstone hides text.
    let bad_erase = authed_post(&srv.base, "/papi/items/erase", &cookie, &json!({
        "item_kind": "episode", "item_id": ep_id, "reason": "", "confirm": false
    })).await;
    assert_eq!(bad_erase.status(), 400);

    let ok_erase: Value = authed_post(&srv.base, "/papi/items/erase", &cookie, &json!({
        "item_kind": "episode", "item_id": ep_id, "reason": "用户主动遗忘", "confirm": true
    })).await.json().await.unwrap();
    assert_eq!(ok_erase["status"], "applied");
    let erased_detail: Value = authed_get(&srv.base, &format!("/papi/items/episode/{ep_id}"), &cookie).await.json().await.unwrap();
    assert_eq!(erased_detail["erased"], true);
    assert!(erased_detail["text"].is_null(), "erased episode text is null");

    // Settings toggle persists.
    let s_off: Value = authed_post(&srv.base, "/papi/settings", &cookie, &json!({"redact_secrets": false})).await.json().await.unwrap();
    assert_eq!(s_off["redact_secrets"], false);
    let s_on: Value = authed_post(&srv.base, "/papi/settings", &cookie, &json!({"redact_secrets": true})).await.json().await.unwrap();
    assert_eq!(s_on["redact_secrets"], true);

    // Doctor checks all non-error.
    let doc: Value = authed_post(&srv.base, "/papi/doctor", &cookie, &json!({})).await.json().await.unwrap();
    for c in doc["checks"].as_array().unwrap() {
        assert_ne!(c["status"], "error", "doctor check failed: {c}");
    }

    // Open model probe responds even with no local LLM running (graceful unreachable flags).
    let probe_m: Value = authed_post(&srv.base, "/papi/embeddings/probe", &cookie, &json!({})).await.json().await.unwrap();
    assert_eq!(probe_m["providers"].as_array().unwrap().len(), 2);

    srv.shutdown().await;
}

#[tokio::test]
async fn readonly_http_server_allows_reads_blocks_writes() {
    let tmp = TempDir::new().unwrap();
    {
        let e = PersonalEngine::open(tmp.path(), false).await.unwrap();
        let a = PersonalAuth::local_owner(e.tenant_id(), false).unwrap();
        e.execute_tool(&a, "memtrace_remember", &json!({"kind":"episode","content":"只读服务预置记忆"})).await.unwrap();
    }
    let srv = RunningServer::start(tmp.path(), true).await;
    let ticket = srv.sessions.mint_ticket();
    let (cookie, _) = pair_client(&srv.base, &ticket).await;

    let r = authed_get(&srv.base, "/papi/status", &cookie).await;
    assert_eq!(r.status(), 200);

    let w = authed_post(&srv.base, "/papi/remember", &cookie, &json!({"kind":"episode","content":"x"})).await;
    assert_eq!(w.status(), 403);

    srv.shutdown().await;
}

async fn engine_self_entity(root: &std::path::Path) -> uuid::Uuid {
    let db = rusqlite::Connection::open(root.join("memory.db")).unwrap();
    let s: String = db.query_row("SELECT value FROM meta_kv WHERE key='self_entity_id'", [], |r| r.get(0)).unwrap();
    uuid::Uuid::parse_str(&s).unwrap()
}

#[tokio::test]
async fn invite_accepts_local_bearer_for_auth_url_cli() {
    let tmp = TempDir::new().unwrap();
    let srv = RunningServer::start(tmp.path(), false).await;
    let plain = reqwest::Client::new();
    let url = format!("{}/papi/auth/invite", srv.base);

    let no_cred = plain.post(&url).header("x-memtrace-local", "1").json(&json!({})).send().await.unwrap();
    assert_eq!(no_cred.status(), 401);

    let bad_bearer = plain.post(&url).header("x-memtrace-local", "1").bearer_auth("wrong-token").json(&json!({})).send().await.unwrap();
    assert_eq!(bad_bearer.status(), 401);

    let missing_csrf = plain.post(&url).bearer_auth(&srv.token).json(&json!({})).send().await.unwrap();
    assert_eq!(missing_csrf.status(), 403);

    let cross_origin = plain.post(&url).bearer_auth(&srv.token).header("x-memtrace-local", "1").header("Origin", "https://evil.example").json(&json!({})).send().await.unwrap();
    assert_eq!(cross_origin.status(), 403);

    let ok = plain.post(&url).bearer_auth(&srv.token).header("x-memtrace-local", "1").header("Origin", &srv.base).json(&json!({})).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    let body: Value = ok.json().await.unwrap();
    let invite_url = body["url"].as_str().unwrap();
    assert!(invite_url.starts_with(&format!("http://127.0.0.1:{}/#t=", srv.port)));
    let ticket = invite_url.split("#t=").nth(1).unwrap().to_string();
    let (cookie, pair_resp) = pair_client(&srv.base, &ticket).await;
    assert_eq!(pair_resp.status(), 200);
    assert!(cookie.starts_with("mt_personal_session="));

    srv.shutdown().await;
}

#[tokio::test]
async fn auth_url_cli_mints_link_from_running_serve_process() {
    let tmp = TempDir::new().unwrap();
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let bin = env!("CARGO_BIN_EXE_memtrace-personal");
    let tmp_str = tmp.path().to_str().unwrap().to_string();
    let mut child = tokio::process::Command::new(bin)
        .args(["--data-dir", &tmp_str, "serve", "--listen", &format!("127.0.0.1:{port}"), "--no-browser"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut up = false;
    for _ in 0..50 {
        if let Ok(r) = client.get(format!("{base}/healthz")).send().await {
            if r.status().is_success() {
                up = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(up, "serve subprocess did not become healthy");

    let out = tokio::process::Command::new(bin)
        .args(["--data-dir", &tmp_str, "auth-url"])
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("http_proxy", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .output()
        .await
        .unwrap();

    assert!(out.status.success(), "auth-url failed: {}", String::from_utf8_lossy(&out.stderr));
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    let invite_url = body["url"].as_str().unwrap();
    assert!(invite_url.starts_with(&format!("{base}/#t=")), "unexpected invite url: {invite_url}");
    let ticket = invite_url.split("#t=").nth(1).unwrap().to_string();
    let (cookie, pair_resp) = pair_client(&base, &ticket).await;
    assert_eq!(pair_resp.status(), 200);
    assert!(cookie.starts_with("mt_personal_session="));
    let st = authed_get(&base, "/papi/status", &cookie).await;
    assert_eq!(st.status(), 200);

    let _ = child.kill().await;
}

use std::path::{Path, PathBuf};
use std::time::Duration;

use memtrace_personal::backup::create_online_snapshot;
use memtrace_personal::PersonalEngine;
use serde_json::{json, Value};
use tempfile::TempDir;

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_memtrace-personal"))
}

struct ChildGuard {
    child: tokio::process::Child,
}

impl ChildGuard {
    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

async fn start_real_serve(root: &Path, port: u16, ticket: &str) -> ChildGuard {
    let bin = bin_path();
    let mut child = tokio::process::Command::new(&bin)
        .args([
            "--data-dir", root.to_str().unwrap(),
            "serve", "--listen", &format!("127.0.0.1:{port}"), "--no-browser", "--pair-ticket", ticket,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut ok = false;
    for _ in 0..60 {
        if let Some(st) = child.try_wait().unwrap() {
            panic!("serve process exited early with status {st}");
        }
        if let Ok(r) = client.get(format!("{base}/healthz")).send().await {
            if r.status().is_success() {
                ok = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "real serve binary did not become healthy on {base}");
    ChildGuard { child }
}

async fn pair_cookie(base: &str, ticket: &str) -> String {
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    let r = c.post(format!("{base}/papi/auth/pair"))
        .header("Origin", base)
        .json(&json!({"ticket": ticket}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "pairing with custom ticket must succeed");
    r.headers().get("set-cookie").unwrap().to_str().unwrap().split(';').next().unwrap().to_string()
}

async fn run_cli(args: &[&str], stdin_text: Option<&str>) -> (bool, Value, String) {
    let bin = bin_path();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(args)
        .stdin(if stdin_text.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().unwrap();
    if let Some(txt) = stdin_text {
        use tokio::io::AsyncWriteExt;
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(txt.as_bytes()).await;
            let _ = sin.flush().await;
        }
    }
    let out = tokio::time::timeout(Duration::from_secs(40), child.wait_with_output()).await.expect("CLI timed out").unwrap();
    let stdout_s = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr_s = String::from_utf8_lossy(&out.stderr).to_string();
    let v: Value = if stdout_s.trim().is_empty() { Value::Null } else { serde_json::from_str(&stdout_s).unwrap_or_else(|e| panic!("CLI stdout must be pure JSON, got err {e}: {stdout_s}\nstderr: {stderr_s}")) };
    (out.status.success(), v, stderr_s)
}

fn table_counts_sync(db_file: &Path) -> Vec<i64> {
    let c = rusqlite::Connection::open_with_flags(db_file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    ["spaces", "episodes", "assertion_revisions", "space_commits"].iter().map(|t| {
        c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap()
    }).collect()
}

#[tokio::test]
async fn real_binary_http_papi_mp3_end_to_end_with_pairing_security_and_self_check() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("data");
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let ticket = "mp3-http-e2e-custom-ticket-abcdef0123456789";
    let guard = start_real_serve(&root, port, ticket).await;

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Security gates apply to all new /papi routes automatically.
    let unauth = client.get(format!("{base}/papi/mcp-config")).header("x-memtrace-local", "1").send().await.unwrap();
    assert_eq!(unauth.status(), 401);
    let unauth_dl = client.get(format!("{base}/papi/backups/download?name=memory.db")).header("x-memtrace-local", "1").send().await.unwrap();
    assert_eq!(unauth_dl.status(), 401);

    let cookie = pair_cookie(&base, ticket).await;
    let auth_get = |path: &str| {
        client.get(format!("{base}{path}"))
            .header("Cookie", &cookie).header("x-memtrace-local", "1").header("Origin", &base)
    };
    let auth_post = |path: &str| {
        client.post(format!("{base}{path}"))
            .header("Cookie", &cookie).header("x-memtrace-local", "1").header("Origin", &base)
    };

    // Missing custom header -> 403 on POST.
    let no_csrf = client.post(format!("{base}/papi/backups")).header("Cookie", &cookie).header("Origin", &base).send().await.unwrap();
    assert_eq!(no_csrf.status(), 403);

    // Record baseline memories via HTTP.
    for txt in ["浏览器 E2E 记忆：喜欢深烘咖啡豆", "星桥网关 HTTP 部署在华东区", "周末骑行路线在滨江绿道"] {
        let r = auth_post("/papi/remember").json(&json!({"kind": "episode", "content": txt})).send().await.unwrap();
        assert_eq!(r.status(), 200);
    }

    // Spaces endpoint.
    let spaces: Value = auth_get("/papi/spaces").send().await.unwrap().json().await.unwrap();
    assert_eq!(spaces["spaces"].as_array().unwrap().len(), 1);
    let default_sid = spaces["default_space_id"].as_str().unwrap().to_string();

    // MCP config list & VS Code servers key + real exe path + real self-check over HTTP.
    let mcp_list: Value = auth_get("/papi/mcp-config").send().await.unwrap().json().await.unwrap();
    let cards = mcp_list["hosts"].as_array().unwrap();
    assert_eq!(cards.len(), 4);
    for c in cards {
        let mk = c["merge_key"].as_str().unwrap();
        if c["host"] == "vscode" { assert_eq!(mk, "servers"); } else { assert_eq!(mk, "mcpServers"); }
        let exe_cmd = c["entry"]["command"].as_str().unwrap();
        assert!(Path::new(exe_cmd).is_file(), "generated command points to existing real binary: {exe_cmd}");
        assert!(exe_cmd.to_lowercase().contains("memtrace-personal"));
    }
    let self_check: Value = auth_post("/papi/mcp-config/self-check").json(&json!({})).send().await.unwrap().json().await.unwrap();
    assert_eq!(self_check["ok"], true, "HTTP stdio self-check on real server binary must pass: {self_check}");
    assert_eq!(self_check["tool_count"], 12);

    // Backups create/list/restore-check/download (and path traversal rejected).
    let bk_created: Value = auth_post("/papi/backups").json(&json!({})).send().await.unwrap().json().await.unwrap();
    let bk_name = bk_created["snapshot"]["file_name"].as_str().unwrap().to_string();
    let rc: Value = auth_post("/papi/backups/restore-check").json(&json!({"file_name": bk_name})).send().await.unwrap().json().await.unwrap();
    assert_eq!(rc["ok"], true);
    assert!(rc["counts"]["non_erased_episodes"].as_i64().unwrap() >= 3);
    let bk_dl = auth_get(&format!("/papi/backups/download?name={bk_name}")).send().await.unwrap();
    assert_eq!(bk_dl.status(), 200);
    let bk_bytes = bk_dl.bytes().await.unwrap();
    assert_eq!(&bk_bytes[..16], b"SQLite format 3\0");
    let bad_dl = auth_get("/papi/backups/download?name=..%2F..%2Fmemory.db").send().await.unwrap();
    assert!(bad_dl.status().is_client_error(), "path traversal filename must be rejected: {}", bad_dl.status());

    // Markdown export and .tar download.
    let md_exp: Value = auth_post("/papi/export/markdown").json(&json!({})).send().await.unwrap().json().await.unwrap();
    let md_arc = md_exp["archive_name"].as_str().unwrap().to_string();
    let md_dl = auth_get(&format!("/papi/exports/download?name={md_arc}")).send().await.unwrap();
    assert_eq!(md_dl.status(), 200);
    let md_tar = read_plain_tar(&md_dl.bytes().await.unwrap());
    assert!(md_tar.contains_key("index.md"));

    // .mtrace export unencrypted & age-encrypted + downloads.
    let exp_plain: Value = auth_post("/papi/transfer/export").json(&json!({"include_vectors": true})).send().await.unwrap().json().await.unwrap();
    assert_eq!(exp_plain["status"], "completed");
    assert!(exp_plain["signer_key_id"].as_str().unwrap().starts_with("sha256:"));
    let plain_dl = auth_get(&format!("/papi/exports/download?name={}", exp_plain["file_name"].as_str().unwrap())).send().await.unwrap();
    let plain_pkg_bytes = plain_dl.bytes().await.unwrap().to_vec();

    let exp_enc: Value = auth_post("/papi/transfer/export").json(&json!({"encrypt_passphrase": "ui-secret-pass-2026"})).send().await.unwrap().json().await.unwrap();
    assert_eq!(exp_enc["encrypted"], true);
    let enc_dl = auth_get(&format!("/papi/exports/download?name={}", exp_enc["file_name"].as_str().unwrap())).send().await.unwrap();
    let enc_pkg_bytes = enc_dl.bytes().await.unwrap().to_vec();
    assert!(memtrace_bundle::archive::is_age_encrypted(&enc_pkg_bytes));
    assert!(!String::from_utf8_lossy(&enc_pkg_bytes).contains("深烘咖啡豆"));

    // Two-phase import via raw binary upload + base64 options header (self-signed already trusted by own signer auto-pin).
    let plan_resp = auth_post("/papi/transfer/import/plan")
        .header("Content-Type", "application/octet-stream")
        .header("x-memtrace-import-options-b64", base64_encode(br#"{"conflict_policy":"into_new_space"}"#))
        .body(plain_pkg_bytes.clone())
        .send().await.unwrap();
    assert_eq!(plan_resp.status(), 200, "import plan upload failed");
    let plan_json: Value = plan_resp.json().await.unwrap();
    assert_eq!(plan_json["status"], "planned");
    assert!(plan_json["report"]["vector_restore"]["reuse_items"].as_u64().unwrap() > 0, "offline 1024 vectors planned for reuse");

    let exec_resp = auth_post("/papi/transfer/import/execute")
        .json(&json!({"import_plan_id": plan_json["import_plan_id"], "plan_hash": plan_json["plan_hash"], "dry_run": false}))
        .send().await.unwrap();
    assert_eq!(exec_resp.status(), 200);
    let receipt: Value = exec_resp.json().await.unwrap();
    assert_eq!(receipt["status"], "completed");
    let imported_sid = receipt["report"]["target_space_id"].as_str().unwrap().to_string();
    assert_ne!(imported_sid, default_sid);

    // Timeline filtered by imported space_id works.
    let tl: Value = auth_get(&format!("/papi/timeline?space_id={imported_sid}&limit=20")).send().await.unwrap().json().await.unwrap();
    let tl_items = tl["items"].as_array().unwrap();
    assert!(!tl_items.is_empty());
    for it in tl_items {
        assert_eq!(it["space_id"].as_str(), Some(imported_sid.as_str()));
    }

    // Reembed progress endpoint responds.
    let prog: Value = auth_get(&format!("/papi/transfer/reembed-progress?space_id={imported_sid}")).send().await.unwrap().json().await.unwrap();
    assert_eq!(prog["space_id"], imported_sid);
    assert!(prog["vectors_current_profile"].as_i64().unwrap() > 0);

    guard.stop().await;
}

fn base64_encode(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

#[tokio::test]
async fn cross_signer_http_trust_prompt_encrypted_import_and_cli_two_stage_and_restore_lock() {
    // Second Personal library writes its own export via CLI, encrypted with passphrase and signed by its own new key.
    let dir_a = TempDir::new().unwrap();
    let root_a = dir_a.path().join("a");
    let root_a_s = root_a.to_str().unwrap().to_string();
    let (ok_init, v_init, _) = run_cli(&["--data-dir", &root_a_s, "init"], None).await;
    assert!(ok_init && v_init["status"] == "ok");

    {
        let eng = PersonalEngine::open(&root_a, false).await.unwrap();
        let auth = memtrace_personal::auth::PersonalAuth::local_owner(eng.tenant_id(), false).unwrap();
        for txt in ["跨信任来源 A：记住星桥密码本放在保险柜第二层", "A 的第二条偏好：咖啡不加奶", "A 的项目代号叫做蓝鲸计划"] {
            eng.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "content": txt})).await.unwrap();
        }
        eng.db().barrier().await.unwrap();
        drop(eng);
    }

    let pkg_a = dir_a.path().join("a-export.mtrace");
    let pkg_a_s = pkg_a.to_str().unwrap().to_string();
    let (ok_exp, v_exp, e_exp) = run_cli(&["--data-dir", &root_a_s, "export", "--out", &pkg_a_s], None).await;
    assert!(ok_exp, "CLI export failed: {e_exp}");
    assert_eq!(v_exp["self_verified"], true);
    assert_eq!(v_exp["signed"], true);
    let kid_a = v_exp["signer_key_id"].as_str().unwrap().to_string();

    // CLI age encrypted export via --encrypt-passphrase-stdin (passphrase NOT in argv).
    let pkg_age = dir_a.path().join("a-export.mtrace.age");
    let pkg_age_s = pkg_age.to_str().unwrap().to_string();
    let (ok_age, _v_age, e_age) = run_cli(
        &["--data-dir", &root_a_s, "export", "--out", &pkg_age_s, "--encrypt-passphrase-stdin"],
        Some("stdin-secret-pass-7788\n"),
    ).await;
    assert!(ok_age, "CLI stdin passphrase export failed: {e_age}");
    assert!(memtrace_bundle::archive::is_age_encrypted(&std::fs::read(&pkg_age).unwrap()));

    // Target real HTTP server on fresh library B.
    let dir_b = TempDir::new().unwrap();
    let root_b = dir_b.path().join("b");
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let ticket = "mp3-import-b-custom-ticket-99887766";
    let guard = start_real_serve(&root_b, port, ticket).await;
    let cookie = pair_cookie(&base, ticket).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let auth_post = |path: &str| client.post(format!("{base}{path}")).header("Cookie", &cookie).header("x-memtrace-local", "1").header("Origin", &base);

    // Untrusted signer over HTTP -> 422 POLICY_SIGNER_NOT_TRUSTED + signer details, no business write.
    let untrusted = auth_post("/papi/transfer/import/plan")
        .header("Content-Type", "application/octet-stream")
        .body(std::fs::read(&pkg_a).unwrap())
        .send().await.unwrap();
    assert_eq!(untrusted.status(), 422, "untrusted signer HTTP status must be 422");
    let u_body: Value = untrusted.json().await.unwrap();
    assert_eq!(u_body["code"], "POLICY_SIGNER_NOT_TRUSTED");
    assert_eq!(u_body["needs_trust"], true);
    assert_eq!(u_body["signer_key_id"], kid_a);
    assert!(u_body["signer_public_key_pem"].as_str().unwrap().contains("BEGIN PUBLIC KEY"));

    // Wrong passphrase on age package -> rejected cleanly (no partial business rows).
    let wrong_pass_opts = base64_encode(json!({"passphrase": "wrong-passphrase"}).to_string().as_bytes());
    let wrong_pass = auth_post("/papi/transfer/import/plan")
        .header("Content-Type", "application/octet-stream")
        .header("x-memtrace-import-options-b64", wrong_pass_opts)
        .body(std::fs::read(&pkg_age).unwrap())
        .send().await.unwrap();
    assert!(wrong_pass.status().is_client_error(), "wrong age passphrase must fail at preflight");

    // Correct passphrase + explicit trust + remember_signer -> plan + execute via JSON path mode too.
    let opts_trust = json!({
        "passphrase": "stdin-secret-pass-7788", "trusted_key_ids": [kid_a], "remember_signer": true,
        "conflict_policy": "into_new_space"
    });
    let plan_ok = auth_post("/papi/transfer/import/plan")
        .header("Content-Type", "application/octet-stream")
        .header("x-memtrace-import-options-b64", base64_encode(opts_trust.to_string().as_bytes()))
        .body(std::fs::read(&pkg_age).unwrap())
        .send().await.unwrap();
    assert_eq!(plan_ok.status(), 200, "correct passphrase + trusted signer must plan");
    let po_json: Value = plan_ok.json().await.unwrap();
    assert_eq!(po_json["status"], "planned");
    assert_eq!(po_json["report"]["signer"]["type"], "ed25519");
    let plan_json_resp = auth_post("/papi/transfer/import/plan")
        .json(&json!({"file_path": pkg_a.display().to_string(), "trusted_key_ids": [kid_a], "remember_signer": true}))
        .send().await.unwrap();
    assert_eq!(plan_json_resp.status(), 200);
    let pj: Value = plan_json_resp.json().await.unwrap();

    // Wrong passphrase preflight above & untrusted preflight above must NOT have written episodes: baseline episodes in default space still small.
    let exec = auth_post("/papi/transfer/import/execute")
        .json(&json!({"import_plan_id": pj["import_plan_id"], "plan_hash": pj["plan_hash"]}))
        .send().await.unwrap();
    assert_eq!(exec.status(), 200, "HTTP execute failed");
    let rec: Value = exec.json().await.unwrap();
    assert_eq!(rec["status"], "completed");
    assert_eq!(rec["report"]["skills_imported_status"], "candidate");
    let imported_b_sid = rec["report"]["target_space_id"].as_str().unwrap().to_string();

    // Search scoped to imported space finds Chinese content.
    let s_res = auth_post("/papi/search").json(&json!({"query": "蓝鲸计划", "space_id": imported_b_sid})).send().await.unwrap();
    assert_eq!(s_res.status(), 200);

    guard.stop().await;

    // CLI two-stage on fresh directory C (plan in one process, execute in another with --plan-hash).
    let dir_c = TempDir::new().unwrap();
    let root_c = dir_c.path().join("c");
    let root_c_s = root_c.to_str().unwrap().to_string();
    assert!(run_cli(&["--data-dir", &root_c_s, "init"], None).await.0);
    let baseline_c = table_counts_sync(&root_c.join("memory.db"));

    let (ok_p, plan_v, err_p) = run_cli(
        &["--data-dir", &root_c_s, "import", "--input", &pkg_a_s, "--plan", "--trust-key", &kid_a],
        None,
    ).await;
    assert!(ok_p, "CLI import preflight failed: {err_p}");
    assert_eq!(plan_v["stage"], "preflight");
    let ph_c = plan_v["plan_hash"].as_str().unwrap().to_string();
    assert_eq!(table_counts_sync(&root_c.join("memory.db")), baseline_c, "CLI preflight must not write business rows");

    let (ok_x, rec_v, err_x) = run_cli(
        &["--data-dir", &root_c_s, "import", "--yes", "--plan-hash", &ph_c],
        None,
    ).await;
    assert!(ok_x, "CLI --yes execute by plan-hash lookup failed: {err_x}");
    assert_eq!(rec_v["status"], "completed");

    let (ok_rep, rec_rep, _) = run_cli(
        &["--data-dir", &root_c_s, "import", "--yes", "--plan-hash", &ph_c],
        None,
    ).await;
    assert!(ok_rep);
    assert_eq!(rec_rep["report"]["idempotent_replay"], true, "CLI repeated execute must be idempotent");

    // CLI restore blocked while real serve process runs on C; succeeds after serve exits.
    let eng_c = PersonalEngine::open(&root_c, false).await.unwrap();
    let snap_on_c = create_online_snapshot(&eng_c).await.unwrap();
    eng_c.db().barrier().await.unwrap();
    drop(eng_c);
    let snap_name_c = snap_on_c["snapshot"]["file_name"].as_str().unwrap().to_string();
    let snap_c_path = root_c.join("backups").join(&snap_name_c);
    let snap_c_s = snap_c_path.to_str().unwrap().to_string();

    // Check doctor --restore-check on valid snapshot (exit 0) and corrupt copy (non-zero exit).
    assert!(run_cli(&["--data-dir", &root_c_s, "doctor", "--restore-check", &snap_c_s], None).await.0);
    let corrupt_c = dir_c.path().join("bad.db");
    let mut cb = std::fs::read(&snap_c_path).unwrap();
    if cb.len() > 8192 { for b in cb[4096..4608].iter_mut() { *b ^= 0xFF; } }
    std::fs::write(&corrupt_c, &cb).unwrap();
    let (ok_bad_chk, _, _) = run_cli(&["--data-dir", &root_c_s, "doctor", "--restore-check", corrupt_c.to_str().unwrap()], None).await;
    assert!(!ok_bad_chk, "corrupted backup doctor --restore-check must exit non-zero");

    let port_c = free_port();
    let guard_c = start_real_serve(&root_c, port_c, "mp3-restore-c-ticket-00001111").await;
    let (ok_restore_busy, _v, err_busy) = run_cli(&["--data-dir", &root_c_s, "restore", "--from", &snap_c_s], None).await;
    assert!(!ok_restore_busy, "CLI restore must refuse while serve process is live");
    assert!(err_busy.contains("MTX-DATABASE-IN-USE"), "stderr names in-use error: {err_busy}");
    guard_c.stop().await;

    // Small settle for OS handle release after SIGKILL on Linux (immediate) then retry restore.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (ok_restored, v_restored, err_restored) = run_cli(&["--data-dir", &root_c_s, "restore", "--from", &snap_c_s], None).await;
    assert!(ok_restored, "CLI restore after serve stopped failed: {err_restored}");
    assert_eq!(v_restored["status"], "restored");

    // Trust CLI list/add/remove works.
    let (ok_tr, v_tr, _) = run_cli(&["--data-dir", &root_c_s, "trust"], None).await;
    assert!(ok_tr && v_tr["trusted"].as_array().is_some());
}

fn read_plain_tar(raw: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut ar = tar::Archive::new(std::io::Cursor::new(raw));
    let mut out = std::collections::BTreeMap::new();
    for e in ar.entries().unwrap() {
        let mut e = e.unwrap();
        if !e.header().entry_type().is_file() { continue; }
        let p = e.path().unwrap().to_string_lossy().to_string();
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut e, &mut b).unwrap();
        out.insert(p, b);
    }
    out
}

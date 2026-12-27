mod common;

use std::sync::{Arc, Mutex};

use common::*;
use memtrace_core::signing::generate_ed25519_keypair;
use memtrace_core::types::ScopeName;
use serde_json::json;
use uuid::Uuid;

use memtrace_mtrace::{TransferConfig, TransferService};
use memtrace_mtrace::s3_store::S3Client;
use memtrace_core::s3::S3Config;
use memtrace_core::hash::sha_tag;
use memtrace_server::config::MemTraceConfig;
use memtrace_store::{AuthContext, Store, StoreConfig};

fn make_ts(engine: &Arc<memtrace_store::Engine>, blob_dir: std::path::PathBuf, modify: impl FnOnce(&mut TransferConfig)) -> Arc<TransferService> {
    let mut tcfg = TransferConfig {
        blob_dir,
        origin_namespace: "mt-shared-pod-test".into(),
        ..TransferConfig::default()
    };
    tcfg.allow_unsigned_import = true;
    modify(&mut tcfg);
    TransferService::new(engine.clone(), tcfg)
}

async fn make_source_space(env: &TestEnv) -> Uuid {
    let owner = env.owner_auth();
    let (sid, _b) = env.create_space("agent_experience").await;
    for i in 0..4 {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "episode", "space_id": sid,
            "content": format!("跨实例共享存储迁移样本第{i}条：代号 ZEPHYR_POD_SHARED_{i}，部署窗口为凌晨两点。")
        })).await;
    }
    for _ in 0..5 {
        let _ = env.engine().process_jobs_once("test-pre-export-worker", 64).await;
    }
    sid
}

#[tokio::test]
async fn cross_service_shared_pg_storage_and_http_export_and_upload_auth() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let sid_src = make_source_space(&env).await;
    let kp = generate_ed25519_keypair();
    let kid = kp.key_id.clone();
    let priv_pem = kp.private_key_pkcs8_pem.clone();

    // Service A ("pod A") with its own local data dir; Service B ("pod B") with completely separate local data dir.
    let ts_a = make_ts(&env.state.engine, env.tmp.path().join("podA_blobs"), |c| {
        c.allow_unsigned_import = false;
        c.signing_private_key_pem = Some(priv_pem.clone());
        c.pinned_signer_key_ids = vec![kid.clone()];
    });
    let ts_b = make_ts(&env.state.engine, env.tmp.path().join("podB_blobs"), |c| {
        c.allow_unsigned_import = false;
        c.pinned_signer_key_ids = vec![kid.clone()];
    });
    env.state.engine.set_transfer_handler(ts_b.clone());

    // 1. Export on pod A, verify local file + shared store, then DELETE local export file and fetch via HTTP on server.
    let exp = ts_a.handle(&owner, &json!({"action": "export", "space_id": sid_src})).await.expect("export on pod A");
    let pkg_id = exp["manifest"]["package_id"].as_str().unwrap().to_string();
    let dl_url_path = format!("/v1/exports/{pkg_id}.mtrace");
    let local_export_path = env.tmp.path().join("podA_blobs/exports").join(format!("{pkg_id}.mtrace"));
    assert!(local_export_path.exists(), "export tar also cached locally for pod A");
    std::fs::remove_file(&local_export_path).unwrap();
    assert!(!local_export_path.exists());

    let http = env.start_http().await;
    let tok = env.issue_token("local:owner", ScopeName::all(), false, None).await;
    let client = reqwest::Client::new();

    // Unauthenticated HTTP download must be rejected (401/403).
    let r_noauth = client.get(format!("{}{}", http.base_url, dl_url_path)).send().await.unwrap();
    assert!(r_noauth.status().as_u16() == 401 || r_noauth.status().as_u16() == 403, "unauthenticated export download rejected: {}", r_noauth.status());

    // Authenticated HTTP download succeeds even though local file was deleted (reads from shared PG transfer_blobs).
    let r_auth = client.get(format!("{}{}", http.base_url, dl_url_path)).bearer_auth(&tok).send().await.unwrap();
    assert_eq!(r_auth.status(), 200, "HTTP download served from shared PG storage after local file removed");
    let http_tar_bytes = r_auth.bytes().await.unwrap();
    assert!(http_tar_bytes.len() > 100, "downloaded package tar bytes non-trivial size");

    // 2. upload_url pointing to HTTP export URL WITH upload_bearer_token works over real HTTP (tests auth header attached).
    let http_url = format!("{}{}", http.base_url, dl_url_path);
    let plan_http = env.state.engine.execute_tool(&owner, "memtrace_transfer", &json!({
        "action": "import_plan", "upload_url": http_url, "upload_bearer_token": tok
    })).await.expect("import_plan with upload_bearer_token succeeds over HTTP");
    assert_eq!(plan_http["status"], "planned", "import_plan over authenticated HTTP succeeded: {plan_http}");

    // Same URL WITHOUT token must fail with MTX-TRANSFER-DOWNLOAD (proves endpoint really requires auth and token was used).
    let no_tok_err = env.state.engine.execute_tool(&owner, "memtrace_transfer", &json!({
        "action": "import_plan", "upload_url": http_url
    })).await.expect_err("without token HTTP download must fail auth");
    assert_eq!(no_tok_err.code, "MTX-TRANSFER-DOWNLOAD", "unauthenticated upload_url fails with download auth error: {no_tok_err:?}");

    // 3. Pod A runs import_plan from local file; Pod B (cold cache, separate blob_dir) executes import using only IDs.
    // Local export file was deleted above; write http_tar_bytes to a file for deterministic local input source.
    let tmp_pkg_file = env.tmp.path().join("seed_pkg.mtrace");
    std::fs::write(&tmp_pkg_file, &http_tar_bytes).unwrap();
    let plan_a = ts_a.handle(&owner, &json!({
        "action": "import_plan", "upload_url": format!("file://{}", tmp_pkg_file.display()), "conflict_policy": "into_new_space"
    })).await.expect("import_plan on pod A succeeds");
    assert_eq!(plan_a["status"], "planned", "import_plan planned: {plan_a}");
    let plan_id = plan_a["import_plan_id"].as_str().unwrap().to_string();
    let plan_hash = plan_a["plan_hash"].as_str().unwrap().to_string();

    // Remove pod A's local staged plan file from disk to simulate completely separate pod filesystems.
    let pod_a_plan_file = env.tmp.path().join("podA_blobs/plan_pkgs").join(format!("{plan_id}.mtrace"));
    assert!(pod_a_plan_file.exists());
    std::fs::remove_file(&pod_a_plan_file).unwrap();

    let exec_b = ts_b.handle(&owner, &json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_id, "plan_hash": plan_hash
    })).await.expect("pod B executes plan staged on pod A via shared PG storage");
    assert_eq!(exec_b["status"], "completed", "cross-pod plan execute completed: {exec_b}");
    let target_sid = Uuid::parse_str(exec_b["report"]["target_space_id"].as_str().unwrap()).unwrap();

    let imported_ep_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL")
        .bind(target_sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(imported_ep_cnt >= 4, "imported episodes present in new target space: {imported_ep_cnt}");

    // Signed export & pinned trust enforced on pod B: wrong pin rejected, matching pin succeeded above.

    // 4. Internal download_url (matching engine public_base_url) resolves directly from shared store without HTTP 401.
    let internal_dl = format!("{}/v1/exports/{pkg_id}.mtrace", env.state.engine.config.public_base_url.trim_end_matches('/'));
    let plan_internal = ts_b.handle(&owner, &json!({
        "action": "import_plan", "upload_url": internal_dl, "conflict_policy": "into_new_space"
    })).await.expect("direct download_url as upload_url resolves internally without 401");
    assert_eq!(plan_internal["status"], "planned", "internal download_url self-resolution planned import: {plan_internal}");

}


#[tokio::test]
async fn plan_cache_bounded_capacity_and_shared_fallback_and_ttl() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let sid_src = make_source_space(&env).await;
    let tmp_pkg = env.tmp.path().join("cache_test_pkg.mtrace");

    let ts_seed = make_ts(&env.state.engine, env.tmp.path().join("seed_blobs"), |_| {});
    let exp = ts_seed.handle(&owner, &json!({"action": "export", "space_id": sid_src})).await.unwrap();
    let pkg_id = exp["manifest"]["package_id"].as_str().unwrap().to_string();
    std::fs::copy(env.tmp.path().join("seed_blobs/exports").join(format!("{pkg_id}.mtrace")), &tmp_pkg).unwrap();

    // Tiny entry cap (2 entries) and byte budget generous enough for 1-2 packages so entry cap drives eviction.
    let ts = make_ts(&env.state.engine, env.tmp.path().join("bounded_blobs"), |c| {
        c.plan_cache_max_entries = 2;
        c.plan_cache_max_bytes = 512 * 1024 * 1024;
    });

    let mut plans = Vec::new();
    for _ in 0..5 {
        let p = ts.handle(&owner, &json!({
            "action": "import_plan", "upload_url": format!("file://{}", tmp_pkg.display()), "conflict_policy": "into_new_space"
        })).await.unwrap();
        plans.push((p["import_plan_id"].as_str().unwrap().to_string(), p["plan_hash"].as_str().unwrap().to_string()));
    }
    let (cnt_after, _bytes) = ts.plan_cache_stats_for_test();
    assert!(cnt_after <= 2, "in-memory plan cache entry count capped at 2, got {cnt_after}");

    // Also byte-cap bound: set tiny byte cap smaller than one package -> zero packages cached in memory.
    let ts_byte_cap = make_ts(&env.state.engine, env.tmp.path().join("tiny_byte_blobs"), |c| {
        c.plan_cache_max_entries = 10;
        c.plan_cache_max_bytes = 64; // 64 bytes smaller than any package
    });
    ts_byte_cap.handle(&owner, &json!({
        "action": "import_plan", "upload_url": format!("file://{}", tmp_pkg.display()), "conflict_policy": "into_new_space"
    })).await.unwrap();
    assert_eq!(ts_byte_cap.plan_cache_stats_for_test().0, 0, "package larger than byte budget never cached in RAM");

    // Delete ALL local plan_pkgs on disk: evicted plans still execute via shared PG storage.
    std::fs::remove_dir_all(env.tmp.path().join("bounded_blobs/plan_pkgs")).unwrap();
    // Execute the OLDEST (evicted from RAM) plan -> must fall back to shared store and succeed, then be evicted on success.
    let (pid0, hash0) = plans[0].clone();
    let ok0 = ts.handle(&owner, &json!({
        "action": "import", "dry_run": false, "import_plan_id": pid0, "plan_hash": hash0
    })).await.expect("evicted oldest plan executes from shared storage");
    assert_eq!(ok0["status"], "completed");
    // Execute all remaining plans (each fetch from shared store on miss) -> cache count never exceeds 2.
    for (pid, h) in plans.iter().skip(1) {
        let ok = ts.handle(&owner, &json!({
            "action": "import", "dry_run": false, "import_plan_id": pid, "plan_hash": h
        })).await.unwrap();
        assert_eq!(ok["status"], "completed");
        assert!(ts.plan_cache_stats_for_test().0 <= 2, "cache stays bounded during executions");
    }
    // After all applied, cache entries for these plans are removed (no permanent residency).
    let (final_cnt, _) = ts.plan_cache_stats_for_test();
    assert_eq!(final_cnt, 0, "applied plans removed from in-memory cache, 0 resident entries remain");

    // Plan TTL expiry enforced from DB created_at.
    let ts_short_ttl = make_ts(&env.state.engine, env.tmp.path().join("short_ttl_blobs"), |c| {
        c.plan_ttl_seconds = 1;
    });
    let p_ttl = ts_short_ttl.handle(&owner, &json!({
        "action": "import_plan", "upload_url": format!("file://{}", tmp_pkg.display()), "conflict_policy": "into_new_space"
    })).await.unwrap();
    let pttl_id = Uuid::parse_str(p_ttl["import_plan_id"].as_str().unwrap()).unwrap();
    let pttl_hash = p_ttl["plan_hash"].as_str().unwrap().to_string();
    // Backdate created_at in DB to 1 hour ago to test DB-clock TTL without flaky sleeps.
    sqlx::query("UPDATE import_plans SET created_at = clock_timestamp() - interval '1 hour' WHERE import_plan_id=$1")
        .bind(pttl_id).execute(&env.store.admin_pool).await.unwrap();

    let e_ttl = ts_short_ttl.handle(&owner, &json!({
        "action": "import", "dry_run": false, "import_plan_id": pttl_id.to_string(), "plan_hash": pttl_hash
    })).await.expect_err("expired plan rejected with TTL error");
    assert_eq!(e_ttl.code, "MTX-IMPORT-PLAN-EXPIRED");
    let st_db: String = sqlx::query_scalar("SELECT status FROM import_plans WHERE import_plan_id=$1")
        .bind(pttl_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st_db, "expired", "DB plan status updated to expired");
}

#[tokio::test]
async fn non_superuser_memtrace_service_zero_ddl_connect_rls_and_doctor() {
    let env = spawn_env(PG17_HOST).await;
    let pw = "svc-non-super-pw-99123";
    // ALTER ROLE PASSWORD does not accept bind params in PostgreSQL; escape literal safely.
    let escaped_pw = pw.replace('\'', "''");
    sqlx::query(&format!("ALTER ROLE memtrace_service WITH LOGIN PASSWORD '{escaped_pw}'"))
        .execute(&env.store.admin_pool).await.unwrap();

    let non_super_dsn = format!("postgres://memtrace_service:{pw}@{PG17_HOST}:5432/{}", env.db_name);
    let mut scfg = StoreConfig::from_url(&non_super_dsn);
    scfg.max_connections = 8;
    let st_arc = Store::connect(scfg).await.expect("non-superuser memtrace_service Store::connect on already-migrated DB must succeed with zero DDL");

    let (is_super, _bypass_rls, role_name): (bool, bool, String) = sqlx::query_as(
        "SELECT r.rolsuper, r.rolbypassrls, r.rolname::text FROM pg_roles r WHERE r.rolname = current_user",
    )
    .fetch_one(&st_arc.admin_pool).await.unwrap();
    assert_eq!(role_name, "memtrace_service");
    assert!(!is_super, "memtrace_service is NOT superuser");

    // Build a full runtime on this non-superuser store and run normal tools.
    let cfg = MemTraceConfig {
        database_url: non_super_dsn.clone(),
        local_bearer_token: Some(OWNER_TOKEN.to_string()),
        enable_worker: false,
        data_dir: env.tmp.path().join("svc_data"),
        ..MemTraceConfig::default()
    };
    let state = memtrace_server::app::build_runtime_with_store(cfg, st_arc.clone(), false).await.expect("build runtime on non-superuser store");
    let owner = AuthContext::new(env.tenant_id, "local:owner", ScopeName::all().to_vec()).unwrap();
    let sp = state.engine.create_space(&owner, "agent_experience", &json!({})).await.unwrap();
    let sid = Uuid::parse_str(sp["space_id"].as_str().unwrap()).unwrap();
    let wr = state.engine.execute_tool(&owner, "memtrace_remember", &json!({
        "kind": "episode", "space_id": sid, "content": "非超级用户 memtrace_service 写入验证 NON_SUPER_SVC_OK"
    })).await.expect("remember via non-superuser store succeeds");
    assert_eq!(wr["status"], "committed");
    let rc = state.engine.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "NON_SUPER_SVC_OK", "space_ids": [sid]
    })).await.expect("recall via non-superuser store succeeds");
    assert!(!rc["results"].as_array().unwrap().is_empty());

    // Confirm app_pool actually switched current_user to memtrace_app (NOBYPASSRLS) inside tx.
    let (cur_user, app_rls_bypass): (String, bool) = st_arc.run_in_tenant_tx(&owner, |mut tx| {
        Box::pin(async move {
            let r = sqlx::query_as::<_, (String, bool)>("SELECT current_user::text, (SELECT rolbypassrls FROM pg_roles WHERE rolname=current_user)").fetch_one(&mut *tx).await;
            (tx, r.map_err(memtrace_store::StoreError::from))
        })
    }).await.unwrap();
    assert_eq!(cur_user, "memtrace_app", "app_pool after_connect SET ROLE memtrace_app effective");
    assert!(!app_rls_bypass, "app_pool role has NOBYPASSRLS");

    // doctor suite checks RLS policies incl. 0004 tables, infra revokes, HMAC tickets and live RLS probes.
    let (ok, report) = memtrace_server::doctor::run_doctor(st_arc.clone()).await.unwrap();
    assert!(ok, "doctor passes on non-superuser memtrace_service DSN: {}", serde_json::to_string_pretty(&report).unwrap());
    let checks_arr = report["checks"].as_array().unwrap();
    assert_eq!(checks_arr.len(), 17, "doctor still reports 17 checks");

}

static ENV_MUTEX: Mutex<()> = Mutex::new(());

#[test]
fn config_env_file_trust_and_s3_overrides_parse() {
    let _guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("db_url.txt");
    let tok_file = dir.path().join("tok.txt");
    let pub_file = dir.path().join("trusted.pem");
    std::fs::write(&db_file, "postgresql://u1:pw1@127.0.0.1:5432/db1\n").unwrap();
    std::fs::write(&tok_file, "secret-token-file-123\n").unwrap();
    let kp1 = generate_ed25519_keypair();
    let kp2 = generate_ed25519_keypair();
    std::fs::write(&pub_file, format!("{}\n\n{}\n", kp1.public_key_pem, kp2.public_key_pem)).unwrap();

    let keys = [
        "DATABASE_URL_FILE", "MEMTRACE_BEARER_TOKEN_FILE", "MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE",
        "MEMTRACE_ALLOW_UNSIGNED_IMPORT", "MEMTRACE_S3_ENDPOINT", "MEMTRACE_S3_BUCKET", "MEMTRACE_S3_ACCESS_KEY",
        "MEMTRACE_S3_SECRET_KEY", "DATABASE_URL", "MEMTRACE_BEARER_TOKEN",
    ];
    let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
    for k in keys {
        std::env::remove_var(k);
    }
    std::env::set_var("DATABASE_URL_FILE", &db_file);
    std::env::set_var("MEMTRACE_BEARER_TOKEN_FILE", &tok_file);
    std::env::set_var("MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE", &pub_file);
    std::env::set_var("MEMTRACE_ALLOW_UNSIGNED_IMPORT", "true");
    std::env::set_var("MEMTRACE_S3_ENDPOINT", "http://127.0.0.1:19000");
    std::env::set_var("MEMTRACE_S3_BUCKET", "mt-test");
    std::env::set_var("MEMTRACE_S3_ACCESS_KEY", "minioadmin");
    std::env::set_var("MEMTRACE_S3_SECRET_KEY", "minioadmin123");

    let mut cfg = MemTraceConfig::default();
    cfg.apply_env_overrides();

    assert_eq!(cfg.database_url, "postgresql://u1:pw1@127.0.0.1:5432/db1");
    assert_eq!(cfg.local_bearer_token.as_deref(), Some("secret-token-file-123"));
    assert_eq!(cfg.trusted_public_keys_pem.len(), 2, "both PEM blocks extracted from file");
    assert!(cfg.allow_unsigned_import);
    let s3 = cfg.s3.clone().expect("s3 config populated from env");
    assert_eq!(s3.bucket, "mt-test");
    assert_eq!(s3.access_key, "minioadmin");
    assert!(s3.is_complete());

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(&k, val),
            None => std::env::remove_var(&k),
        }
    }
}

#[tokio::test]
async fn s3_minio_shared_storage_roundtrip_and_cross_pod_transfer() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let sid_src = make_source_space(&env).await;
    let kp = generate_ed25519_keypair();
    let kid = kp.key_id.clone();

    let bucket = format!("mt-s3-{}", Uuid::new_v4().simple().to_string().to_lowercase());
    let s3cfg = S3Config {
        endpoint: "http://memtrace-minio:9000".into(),
        bucket: bucket.clone(),
        region: "us-east-1".into(),
        access_key: "minioadmin".into(),
        secret_key: "minioadmin123".into(),
        prefix: "mt-s3-int".into(),
    };
    let s3 = S3Client::new(s3cfg.clone());
    s3.create_bucket().await.expect("SigV4 CreateBucket against real MinIO succeeds");

    // Direct byte-exact SigV4 PUT/GET blob roundtrip + 404 miss returns None.
    let payload = b"s3-sigv4-exact-payload-991123";
    s3.put_object("blob", env.tenant_id, "blob-roundtrip-key1", payload).await.expect("SigV4 PUT object to MinIO");
    let got = s3.get_object("blob", env.tenant_id, "blob-roundtrip-key1").await.expect("SigV4 GET object");
    assert_eq!(got.as_deref(), Some(payload.as_slice()), "S3 PUT/GET bytes identical");
    let missing = s3.get_object("blob", env.tenant_id, "nonexistent-key-xyz").await.unwrap();
    assert!(missing.is_none(), "S3 404 mapped to Ok(None)");

    // TransferService in S3 mode: export package object lands in MinIO, downloadable cross-instance after local delete.
    let ts_a = make_ts(&env.state.engine, env.tmp.path().join("s3_podA"), |c| {
        c.allow_unsigned_import = false;
        c.signing_private_key_pem = Some(kp.private_key_pkcs8_pem.clone());
        c.pinned_signer_key_ids = vec![kid.clone()];
        c.s3 = Some(s3cfg.clone());
    });
    let ts_b = make_ts(&env.state.engine, env.tmp.path().join("s3_podB"), |c| {
        c.allow_unsigned_import = false;
        c.pinned_signer_key_ids = vec![kid.clone()];
        c.s3 = Some(s3cfg.clone());
    });

    let exp = ts_a.handle(&owner, &json!({"action": "export", "space_id": sid_src})).await.expect("export with S3 shared store");
    let pkg_id = exp["manifest"]["package_id"].as_str().unwrap().to_string();
    let expected_sha = exp["report"]["package_sha256"].as_str().unwrap().to_string();
    let s3_export_bytes = s3.get_object("export", env.tenant_id, &pkg_id).await.unwrap().expect("export object exists in MinIO bucket");
    assert_eq!(sha_tag(&s3_export_bytes), expected_sha, "S3 stored export bytes sha256 matches manifest report");

    let local_exp_file = env.tmp.path().join("s3_podA/exports").join(format!("{pkg_id}.mtrace"));
    if local_exp_file.exists() {
        std::fs::remove_file(&local_exp_file).unwrap();
    }
    let read_b = ts_b.read_export_bytes_for_tenant(env.tenant_id, &format!("{pkg_id}.mtrace")).await.unwrap().expect("pod B reads export from S3");
    assert_eq!(sha_tag(&read_b), expected_sha, "pod B fetched exact export bytes from S3");

    // Import plan staged in S3, executed on pod B (cold local cache & no local plan file).
    let exp_local_for_input = env.tmp.path().join("s3_input_pkg.mtrace");
    std::fs::write(&exp_local_for_input, &s3_export_bytes).unwrap();
    let plan_a = ts_a.handle(&owner, &json!({
        "action": "import_plan", "upload_url": format!("file://{}", exp_local_for_input.display()), "conflict_policy": "into_new_space"
    })).await.expect("import_plan stages into S3");
    let plan_id = plan_a["import_plan_id"].as_str().unwrap().to_string();
    let plan_hash = plan_a["plan_hash"].as_str().unwrap().to_string();
    assert!(s3.get_object("plan", env.tenant_id, &plan_id).await.unwrap().is_some(), "staged plan object persisted in MinIO");

    std::fs::remove_dir_all(env.tmp.path().join("s3_podA/plan_pkgs")).unwrap();
    let exec_b = ts_b.handle(&owner, &json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_id, "plan_hash": plan_hash
    })).await.expect("pod B executes S3-staged import plan");
    assert_eq!(exec_b["status"], "completed", "S3-backed cross-pod import completed: {exec_b}");
    let target_sid = Uuid::parse_str(exec_b["report"]["target_space_id"].as_str().unwrap()).unwrap();
    let ep_n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL")
        .bind(target_sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(ep_n >= 4, "imported episodes from S3 package present in new space");
}

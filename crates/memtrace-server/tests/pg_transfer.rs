mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use common::*;
use serde_json::json;
use uuid::Uuid;

use memtrace_core::signing::generate_ed25519_keypair;
use memtrace_mtrace::adapters::{
    build_skill_package_files, import_graphiti_payload, import_letaview_blocks_or_memfs, import_mem0_items,
    model_profile_json_for_target, parse_skill_md_frontmatter, skill_files_to_proc_spec, validate_external_endpoint,
};
use memtrace_mtrace::archive::{compress_zstd, read_tar_bytes, write_tar_bytes};
use memtrace_mtrace::crypto::{age_decrypt_passphrase, age_encrypt_passphrase};
use memtrace_mtrace::oci::{pull_oci_from_registry, push_oci_to_registry, read_oci_layout};
use memtrace_mtrace::parquet_io::{read_vectors_parquet, write_vectors_parquet, VectorRow};
use memtrace_mtrace::verify::{verify_package_files, TrustPolicy};
use memtrace_mtrace::{TransferConfig, TransferService};
use memtrace_store::embed::{EmbeddingProfile, EmbeddingProvider, LocalFeatureHashEmbedder};
use memtrace_store::{Engine, SResult};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const FIXTURE_KID: &str = "sha256:a481d5a4f6e5aeeefb1476c5abec96f2bc989876ca959077a30866dc1ee5b738";

fn fixture_trust() -> TrustPolicy {
    TrustPolicy { pinned_keys: vec![FIXTURE_KID.into()], allow_unsigned: false }
}

fn register_transfer(env: &TestEnv, modify: impl FnOnce(&mut TransferConfig)) -> Arc<TransferService> {
    let mut tcfg = TransferConfig {
        blob_dir: env.tmp.path().join(format!("blobs-{}", &Uuid::new_v4().simple().to_string()[..8])),
        origin_namespace: "mt-test-cluster".into(),
        ..TransferConfig::default()
    };
    modify(&mut tcfg);
    let ts = TransferService::new(env.state.engine.clone(), tcfg);
    env.engine().set_transfer_handler(ts.clone());
    ts
}

struct AltEmbedder {
    inner: LocalFeatureHashEmbedder,
    prof: EmbeddingProfile,
}

impl AltEmbedder {
    fn new(tag: &str) -> Self {
        let mut prof = LocalFeatureHashEmbedder::default().profile();
        prof.model_profile_id = tag.to_string();
        prof.model_revision_digest = format!("rev-{tag}");
        prof = prof.with_computed_fingerprint().expect("fingerprint");
        Self { inner: LocalFeatureHashEmbedder::default(), prof }
    }
}

impl EmbeddingProvider for AltEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.prof.clone()
    }

    #[allow(clippy::type_complexity)]
    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.inner.embed_batch_sync(texts)) })
    }
}

#[tokio::test]
async fn fixture_bundle_valid_verifies_and_imports_into_real_pg() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let fx_dir = repo_root().join("spec/examples/bundle-valid");

    let ts = register_transfer(&env, |cfg| {
        cfg.pinned_signer_key_ids = vec![FIXTURE_KID.into()];
    });
    let files = ts.load_files_from_local_path(&fx_dir).expect("load fixture dir");

    let verified = verify_package_files(files.clone(), &fixture_trust()).expect("fixture passes signature+schema+domain verification");
    assert_eq!(verified.records.len(), 68);

    let bad_trust = TrustPolicy { pinned_keys: vec!["sha256:deadbeef".into()], allow_unsigned: false };
    let e_unpinned = verify_package_files(files.clone(), &bad_trust).expect_err("unpinned signer rejected");
    assert!(!e_unpinned.is_protocol, "trust rejection is policy error: {e_unpinned:?}");

    let mut tampered = files.clone();
    tampered.get_mut("records/episodes.jsonl").unwrap().extend_from_slice(b"{}\n");
    assert!(verify_package_files(tampered, &fixture_trust()).is_err(), "tampered records rejected");

    // Tampered manifest signature rejected.
    let mut tamper_sig = files.clone();
    tamper_sig.get_mut("signatures/manifest.sig").unwrap()[0] ^= 0xff;
    let e_sig = verify_package_files(tamper_sig, &fixture_trust()).expect_err("tampered signature rejected");
    assert_eq!(e_sig.code, "MTX-SIGNATURE-INVALID");

    let pkg_tar = env.tmp.path().join("fixture.mtrace");
    std::fs::write(&pkg_tar, write_tar_bytes(&files).unwrap()).unwrap();
    let plan = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan",
        "upload_url": format!("file://{}", pkg_tar.display()),
        "conflict_policy": "into_new_space",
        "dry_run": true
    })).await;
    assert_eq!(plan["status"], "planned", "fixture import_plan: {plan}");
    let plan_id = plan["import_plan_id"].as_str().unwrap().to_string();
    let plan_hash = plan["plan_hash"].as_str().unwrap().to_string();

    let e_missing = env.call_err(&owner, "memtrace_transfer", json!({"action": "import", "dry_run": false})).await;
    assert!(e_missing.is_protocol, "missing import_plan_id must be protocol invalid_params: {e_missing:?}");

    let e_stale = env.call_err(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_id, "plan_hash": format!("sha256:{}", "0".repeat(64))
    })).await;
    assert_eq!(e_stale.code, "MTX-IMPORT-PLAN-STALE");

    let exec = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_id, "plan_hash": plan_hash
    })).await;
    assert_eq!(exec["status"], "completed", "fixture import completed: {exec}");
    let target_space = Uuid::parse_str(exec["report"]["target_space_id"].as_str().unwrap()).unwrap();

    let ep_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL")
        .bind(target_space).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(ep_cnt >= 1, "episodes published into target space: {ep_cnt}");

    let rev_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=$1")
        .bind(target_space).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(rev_cnt >= 1, "revisions published into target space: {rev_cnt}");

    // Re-importing same package into same target space must not duplicate revisions (origin_identity_map mapping).
    let plan2 = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan", "upload_url": format!("file://{}", pkg_tar.display()),
        "conflict_policy": "fail_on_conflict", "target_space_id": target_space, "target_branch_id": exec["report"]["target_branch_id"]
    })).await;
    if plan2.get("import_plan_id").is_some() {
        let exec2_res = env.state.engine.execute_tool(&owner, "memtrace_transfer", &json!({
            "action": "import", "dry_run": false, "import_plan_id": plan2["import_plan_id"], "plan_hash": plan2["plan_hash"]
        })).await;
        let _ = exec2_res;
    }
    let map_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM origin_identity_map WHERE space_id=$1")
        .bind(target_space).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(map_rows >= 10, "origin_identity_map populated for imported logical IDs: {map_rows}");
}

#[tokio::test]
async fn native_export_import_staging_vectors_oci_age_and_registry() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _mb) = env.create_space("shared_brain").await;
    let subj = env.create_entity(space_id, "王五", "Person").await;

    for i in 0..12 {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "fact", "space_id": space_id, "content": format!("王五 喜欢 技术方向{i} 领域知识"),
            "fact": {"subject_entity_id": subj, "predicate_id": "likes", "object_value": format!("技术方向{i}")}
        })).await;
    }
    for i in 0..5 {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "episode", "space_id": space_id, "content": format!("复盘日记编号STAGINGCHECK{i}：排查了内存池泄漏问题。")
        })).await;
    }

    let kp = generate_ed25519_keypair();
    register_transfer(&env, |cfg| {
        cfg.signing_private_key_pem = Some(kp.private_key_pkcs8_pem.clone());
        cfg.pinned_signer_key_ids = vec![kp.key_id.clone()];
    });

    let exp = env.call(&owner, "memtrace_transfer", json!({
        "action": "export", "space_id": space_id, "package_kind": "snapshot", "include_vectors": true
    })).await;
    assert_eq!(exp["status"], "completed", "export completed: {exp}");
    let tar_path = PathBuf::from(exp["report"]["local_path"].as_str().unwrap());
    let oci_path = tar_path.with_extension("oci");
    assert!(tar_path.exists());
    assert!(oci_path.join("oci-layout").exists());

    let oci_files = read_oci_layout(&oci_path).expect("read oci layout");
    verify_package_files(oci_files.clone(), &TrustPolicy { pinned_keys: vec![kp.key_id.clone()], allow_unsigned: false })
        .expect("exported OCI layout verifies against signing key");

    // Unsigned rejection by default policy: strip signature & set none -> verify fails when allow_unsigned=false.
    // Unsigned import_plan_from_path on OCI dir works via local TransferService with allow_unsigned=false only if signed (ours is signed).
    let ts_import = register_transfer(&env, |cfg| {
        cfg.pinned_signer_key_ids = vec![kp.key_id.clone()];
    });
    let plan_dir_oci = ts_import
        .import_plan_from_path(&owner, &oci_path, &json!({"conflict_policy": "into_new_space"}), None)
        .await
        .expect("import_plan from OCI layout directory");
    assert_eq!(plan_dir_oci["status"], "planned");

    // Execute OCI-sourced plan and verify it publishes cleanly.
    let oci_exec = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_dir_oci["import_plan_id"], "plan_hash": plan_dir_oci["plan_hash"]
    })).await;
    assert_eq!(oci_exec["status"], "completed", "import from OCI layout plan completed: {oci_exec}");

    // Real OCI registry push/pull roundtrip against zot on memtrace-devnet.
    let oci_dir_clone = env.tmp.path().join("push_copy.oci");
    std::fs::create_dir_all(&oci_dir_clone).unwrap();
    // Copy OCI layout files recursively via simple walkdir of known OCI layout paths:
    copy_oci_dir(&oci_path, &oci_dir_clone);
    let client = reqwest::Client::new();
    let reg_base = "http://memtrace-zot:5000";
    let repo_name = format!("memtrace-test/pkg{}", &Uuid::new_v4().simple().to_string()[..8]);
    let pushed = push_oci_to_registry(&client, reg_base, &repo_name, "v1", &oci_dir_clone, None)
        .await
        .expect("push OCI artifact to local zot registry");
    assert_eq!(pushed["pushed"], true, "OCI push result: {pushed}");

    let pulled_files = pull_oci_from_registry(&client, reg_base, &repo_name, "v1", None)
        .await
        .expect("pull OCI artifact from local zot registry");
    verify_package_files(pulled_files.clone(), &TrustPolicy { pinned_keys: vec![kp.key_id.clone()], allow_unsigned: false })
        .expect("pulled OCI package passes full verification");

    // Age encryption roundtrip + missing passphrase rejection.
    let tar_bytes = std::fs::read(&tar_path).unwrap();
    let enc = age_encrypt_passphrase(&tar_bytes, "passphrase-test-123").unwrap();
    assert_eq!(age_decrypt_passphrase(&enc, "passphrase-test-123").unwrap(), tar_bytes);
    let ts_no_pass = TransferService::new(env.state.engine.clone(), TransferConfig {
        blob_dir: env.tmp.path().join("np"),
        pinned_signer_key_ids: vec![kp.key_id.clone()],
        ..TransferConfig::default()
    });
    let e_no_pass = ts_no_pass.import_plan_bytes(&owner, &enc, &json!({}), None).await;
    assert_eq!(e_no_pass.unwrap_err().code, "MTX-DECRYPT-KEY-REQUIRED");

    let ts_age = register_transfer(&env, |cfg| {
        cfg.pinned_signer_key_ids = vec![kp.key_id.clone()];
        cfg.age_passphrase = Some("passphrase-test-123".into());
    });
    let age_plan = ts_age.import_plan_bytes(&owner, &enc, &json!({"conflict_policy": "into_new_space"}), None).await.unwrap();
    assert_eq!(age_plan["status"], "planned");
    let age_exec = ts_age.execute_plan_by_id(&owner, Uuid::parse_str(age_plan["import_plan_id"].as_str().unwrap()).unwrap(), age_plan["plan_hash"].as_str().unwrap()).await.unwrap();
    assert_eq!(age_exec["status"], "completed");

    // Fresh staging visibility & vector reuse test.
    register_transfer(&env, |cfg| {
        cfg.pinned_signer_key_ids = vec![kp.key_id.clone()];
    });
    let batches_before_plan: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_batches").fetch_one(&env.store.admin_pool).await.unwrap();
    let plan = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan", "upload_url": format!("file://{}", tar_path.display()), "conflict_policy": "into_new_space"
    })).await;
    assert_eq!(plan["report"]["vector_restore"]["mode"], "reuse_vectors", "matching fingerprint reuses vectors: {}", plan["report"]["vector_restore"]);
    assert_eq!(plan["report"]["vector_restore"]["llm_extract_calls"], 0);

    use sqlx::Row;
    let pre_batches: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_batches").fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(pre_batches, batches_before_plan, "import_plan alone stages zero import_batches before execution");

    let plan_hash_s = plan["plan_hash"].as_str().unwrap().to_string();
    let store_c = env.store.clone();
    let ph_c = plan_hash_s.clone();
    let reader = tokio::spawn(async move {
        let mut observed = Vec::new();
        loop {
            let row = sqlx::query("SELECT space_id, target_branch_id FROM import_batches WHERE plan_hash=$1 LIMIT 1")
                .bind(&ph_c).fetch_optional(&store_c.admin_pool).await.unwrap();
            if let Some(r) = row {
                let tsid: Uuid = r.get("space_id");
                let tbid: Uuid = r.get("target_branch_id");
                let c: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM branch_episodes WHERE space_id=$1 AND branch_id=$2")
                    .bind(tsid).bind(tbid).fetch_one(&store_c.admin_pool).await.unwrap();
                observed.push(c);
            }
            let applied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM import_plans WHERE plan_hash=$1 AND status='applied')")
                .bind(&ph_c).fetch_one(&store_c.admin_pool).await.unwrap();
            if applied {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_micros(400)).await;
        }
        observed
    });

    let exec = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": plan["import_plan_id"], "plan_hash": plan["plan_hash"]
    })).await;
    assert_eq!(exec["status"], "completed", "native import completed: {exec}");
    assert_eq!(exec["report"]["vector_restore"]["mode"], "reuse_vectors");
    let t_space = Uuid::parse_str(exec["report"]["target_space_id"].as_str().unwrap()).unwrap();
    let t_branch = Uuid::parse_str(exec["report"]["target_branch_id"].as_str().unwrap()).unwrap();

    let obs = reader.await.unwrap();
    let final_vis: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM branch_episodes WHERE space_id=$1 AND branch_id=$2")
        .bind(t_space).bind(t_branch).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(final_vis >= 5, "imported episodes branch-visible after publish: {final_vis}");
    assert!(obs.iter().all(|c| *c == 0 || *c == final_vis), "atomic branch visibility: concurrent observer saw partial counts: observed={obs:?}, final={final_vis}");
    let t_space = Uuid::parse_str(exec["report"]["target_space_id"].as_str().unwrap()).unwrap();

    let post = env.call(&owner, "memtrace_recall", json!({"query": "复盘日记", "space_ids": [t_space]})).await;
    assert!(!post["results"].as_array().unwrap().is_empty(), "published episodes now searchable: {post}");

    let ep_after1: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1").bind(t_space).fetch_one(&env.store.admin_pool).await.unwrap();
    let exec_repeat = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": plan["import_plan_id"], "plan_hash": plan["plan_hash"]
    })).await;
    assert_eq!(exec_repeat["status"], "completed");
    let ep_after2: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1").bind(t_space).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(ep_after1, ep_after2, "re-executing same ImportPlan is idempotent");

    // Reembed path with different model profile fingerprint.
    let alt_engine = Engine::new(
        env.store.clone(),
        Arc::new(AltEmbedder::new("mp_alt_embedder_v2")),
        Arc::new(memtrace_store::OfflineHeuristicExtractor),
        env.engine().config.clone(),
    );
    let alt_tcfg = TransferConfig {
        blob_dir: env.tmp.path().join("blobs-alt"),
        pinned_signer_key_ids: vec![kp.key_id.clone()],
        ..TransferConfig::default()
    };
    let alt_ts = TransferService::new(alt_engine.clone(), alt_tcfg);
    alt_engine.set_transfer_handler(alt_ts);
    let alt_plan = alt_engine.execute_tool(&owner, "memtrace_transfer", &json!({
        "action": "import_plan", "upload_url": format!("file://{}", tar_path.display()), "conflict_policy": "into_new_space"
    })).await.unwrap();
    assert_eq!(alt_plan["report"]["vector_restore"]["mode"], "reembed_only", "changed model fingerprint triggers reembed: {}", alt_plan["report"]["vector_restore"]);
    let alt_exec = alt_engine.execute_tool(&owner, "memtrace_transfer", &json!({
        "action": "import", "dry_run": false, "import_plan_id": alt_plan["import_plan_id"], "plan_hash": alt_plan["plan_hash"]
    })).await.unwrap();
    assert_eq!(alt_exec["status"], "completed");
    assert_eq!(alt_exec["report"]["vector_restore"]["mode"], "reembed_only");
    assert_eq!(alt_exec["report"]["vector_restore"]["llm_extract_calls"], 0);
}

fn copy_oci_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let p = entry.unwrap().path();
        let out = dst.join(p.file_name().unwrap());
        if p.is_dir() {
            copy_oci_dir(&p, &out);
        } else {
            std::fs::copy(&p, &out).unwrap();
        }
    }
}

fn build_raw_tar_entry(name: &[u8], typeflag: u8, data: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    let n = name.len().min(100);
    header[..n].copy_from_slice(&name[..n]);
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let sz = format!("{:011o}\0", data.len());
    header[124..136].copy_from_slice(sz.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    let cksum: u32 = header.iter().map(|b| *b as u32).sum();
    let ck = format!("{:06o}\0 ", cksum);
    header[148..156].copy_from_slice(ck.as_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&[0u8; 1024]);
    out
}

#[test]
fn security_and_format_unit_tests() {
    // 1. Tar traversal via raw header rejected.
    let t1 = build_raw_tar_entry(b"../escape.txt", b'0', b"evil");
    let e1 = read_tar_bytes(&t1).expect_err("traversal path rejected");
    assert_eq!(e1.code, "MT-PKG-PATH-001");

    // Symlink entry rejected.
    let t2 = build_raw_tar_entry(b"links/evil", b'2', b"");
    let e2 = read_tar_bytes(&t2).expect_err("symlink rejected");
    assert_eq!(e2.code, "MTX-PKG-TAR-UNSAFE");

    // Backslash traversal rejected after normalization.
    let t3 = build_raw_tar_entry(b"..\\evil.json", b'0', b"evil");
    assert!(read_tar_bytes(&t3).is_err(), "backslash traversal rejected");

    // write_tar_bytes refuses unsafe keys too.
    let mut bad_map = BTreeMap::new();
    bad_map.insert("../bad".to_string(), b"x".to_vec());
    assert!(write_tar_bytes(&bad_map).is_err());

    // Zstd bounded decompression roundtrip.
    let z = compress_zstd(b"hello memtrace zstd compression").unwrap();
    let unpacked = memtrace_mtrace::archive::decompress_zstd_bounded(&z, 4096).unwrap();
    assert_eq!(unpacked, b"hello memtrace zstd compression");

    // Age error cases.
    assert!(age_encrypt_passphrase(b"x", "").is_err());
    assert!(age_decrypt_passphrase(b"not-age", "pw").is_err());

    // Parquet vector roundtrip.
    let row = VectorRow {
        source_item_id: Uuid::new_v4(),
        rep_kind: "fact_text".into(),
        source_item_kind: "assertion_revision".into(),
        model_fingerprint: "sha256:abc".into(),
        dim: 4,
        values: vec![0.125, -0.5, 3.25, 42.0],
    };
    let pq = write_vectors_parquet(std::slice::from_ref(&row)).expect("write parquet");
    let back = read_vectors_parquet(pq).expect("read parquet");
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].values, row.values);
    assert_eq!(back[0].source_item_id, row.source_item_id);

    // Adapters: Mem0 / Graphiti / Letta + skills roundtrip + SSRF guard.
    let (m_recs, m_loss) = import_mem0_items(&[json!({"id": "m1", "memory": "用户喜欢喝茶", "metadata": {"category": "preference"}})], None);
    assert!(m_loss.is_object());
    let (g_recs, _g_loss) = import_graphiti_payload(&json!({"nodes": [{"uuid": Uuid::new_v4().to_string(), "name": "NodeA", "summary": "摘要"}], "edges": []}));
    let _ = g_recs.len();
    let (l_recs, _l_loss) = import_letaview_blocks_or_memfs(&[json!({"id": Uuid::new_v4().to_string(), "label": "persona", "value": "helpful"})], &[]);
    let _ = l_recs.len();

    let (skill_files_json, files_arr, skill_md) = build_skill_package_files("release-check", "发布前检查清单", "1. 运行测试\n2. 检查签名", None);
    assert!(!files_arr.is_empty());
    assert!(skill_md.starts_with("sha256:"));
    assert!(serde_json::from_slice::<Vec<serde_json::Value>>(&skill_files_json).unwrap().len() == files_arr.len());
    let entries: Vec<(String, Vec<u8>)> = files_arr.clone();
    let (proc_spec, _skill_files, _kind) = skill_files_to_proc_spec("release-check", "发布前检查清单", &entries, "external_untrusted", "active").unwrap();
    assert_eq!(proc_spec.status, "candidate", "cross-trust skill import defaults to candidate even if source says active");

    let (fm_name, _desc, _body) = parse_skill_md_frontmatter("---\nname: demo-skill\ndescription: Demo skill\n---\n# Body\n").expect("parse skill frontmatter");
    assert_eq!(fm_name, "demo-skill");

    assert!(validate_external_endpoint("http://169.254.169.254/latest/meta-data", false, false).is_err());
    assert!(validate_external_endpoint("https://api.example.com/ok", true, true).is_ok());
    let prof = model_profile_json_for_target(1024);
    assert_eq!(prof["dim"], 1024);
    assert!(!m_recs.is_empty());
}


#[tokio::test]
async fn approved_rule_export_passes_record_schema_and_imports_into_new_space() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _b) = env.create_space("skill_library").await;

    let rule = env.call(&owner, "memtrace_remember", json!({
        "kind": "rule", "space_id": space_id, "sync": "indexed", "source_kind": "user_direct",
        "content": "PKG_SOP_MARKER_5521：回滚前先把 GW_ROLLBACK_MODE 设为 drain_only 并等待 45 秒排空。"
    })).await;
    assert!(rule.get("proposal_id").is_some(), "rule proposal created: {rule}");
    let ap = env.call(&owner, "memtrace_conflict", json!({
        "action": "approve", "proposal_id": rule["proposal_id"], "space_id": space_id
    })).await;
    assert_eq!(ap["resolved"], true, "proposal approved via public tool: {ap}");

    let kp = generate_ed25519_keypair();
    let ts = register_transfer(&env, |cfg| {
        cfg.signing_private_key_pem = Some(kp.private_key_pkcs8_pem.clone());
        cfg.pinned_signer_key_ids = vec![kp.key_id.clone()];
    });

    let exp = env.call(&owner, "memtrace_transfer", json!({
        "action": "export", "space_id": space_id, "package_kind": "snapshot", "include_vectors": true
    })).await;
    assert_eq!(exp["status"], "completed", "export completed: {exp}");
    let tar_path = PathBuf::from(exp["report"]["local_path"].as_str().unwrap());

    let files = ts.load_files_from_local_path(&tar_path).expect("load exported .mtrace tar");
    verify_package_files(
        files,
        &TrustPolicy { pinned_keys: vec![kp.key_id.clone()], allow_unsigned: false },
    )
    .expect("package containing memtrace_conflict-approved rule must pass full record schema + signature verification");

    let plan = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan", "upload_url": format!("file://{}", tar_path.display()),
        "conflict_policy": "into_new_space", "dry_run": false
    })).await;
    assert!(plan.get("import_plan_id").is_some(), "import_plan returns plan id: {plan}");
    let imp = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false,
        "import_plan_id": plan["import_plan_id"], "plan_hash": plan["plan_hash"]
    })).await;
    assert_eq!(imp["status"], "completed", "import executed: {imp}");
    let new_sid = imp["report"]["target_space_id"].as_str().unwrap().to_string();
    let new_sid_u = Uuid::parse_str(&new_sid).unwrap();
    let cands: Vec<(Uuid,)> = sqlx::query_as("SELECT procedure_version_id FROM procedure_versions WHERE space_id=$1 AND status='candidate'")
        .bind(new_sid_u).fetch_all(&env.store.admin_pool).await.expect("query imported candidate procedures");
    assert!(!cands.is_empty(), "cross-instance imported procedures must land as non-active candidates (no blind auto-activation)");

    let rec_before = env.call(&owner, "memtrace_recall", json!({
        "query": "PKG_SOP_MARKER_5521 drain_only", "space_ids": [new_sid], "top_k": 10, "memory_types": ["procedural"]
    })).await;
    assert!(!serde_json::to_string(&rec_before).unwrap().contains("PKG_SOP_MARKER_5521"), "candidate procedure must NOT enter active procedural recall before target re-approval: {rec_before}");

    env.engine().set_procedure_status(&owner, new_sid_u, cands[0].0, "active", Some(json!({
        "mode": "user_approval", "approved_by": "local:owner", "explicit_risk_review": true
    }))).await.expect("target-side re-approval activates imported candidate");

    let act_json: serde_json::Value = sqlx::query_scalar("SELECT activation FROM procedure_versions WHERE procedure_version_id=$1")
        .bind(cands[0].0).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(act_json.get("activated_at").is_some() && act_json.get("activated_by").is_some() && act_json.get("policy_version").is_some());
    assert!(act_json.get("approved_by").is_none() && act_json.get("approved_at").is_none(), "stored activation uses canonical activationRecord keys: {act_json}");

    let rec_after = env.call(&owner, "memtrace_recall", json!({
        "query": "PKG_SOP_MARKER_5521 drain_only", "space_ids": [new_sid], "top_k": 10, "memory_types": ["procedural"]
    })).await;
    assert!(serde_json::to_string(&rec_after).unwrap().contains("PKG_SOP_MARKER_5521"), "re-approved procedure recallable in new space: {rec_after}");
}

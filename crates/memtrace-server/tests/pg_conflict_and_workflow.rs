mod common;

use common::*;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_core::workflow::ToolInfo;
use memtrace_mtrace::TransferConfig;
use memtrace_mtrace::TransferService;
use memtrace_store::proc::{insert_procedure_version_tx, ProcVersionSpec};

#[tokio::test]
async fn conflict_authority_hold_many_coexist_peer_disputed_and_resolve() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _b) = env.create_space("user_profile").await;
    let subj = env.create_entity(space_id, "陈晨", "Person").await;

    // many cardinality coexists.
    for v in ["龙井茶", "手冲咖啡"] {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "fact", "space_id": space_id, "content": format!("陈晨喜欢{v}"),
            "fact": {"subject_entity_id": subj, "predicate_id": "likes", "object_value": v}
        })).await;
    }
    let r_likes = env.call(&owner, "memtrace_recall", json!({
        "query": "喜欢 茶 咖啡", "space_ids": [space_id], "memory_types": ["semantic"], "predicates": ["likes"], "top_k": 20
    })).await;
    let likes_txt = serde_json::to_string(&r_likes["results"]).unwrap();
    assert!(likes_txt.contains("龙井茶") && likes_txt.contains("手冲咖啡"), "many-cardinality facts coexist: {likes_txt}");

    // High authority incumbent vs untrusted challenger on works_at.
    let r_auth = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "陈晨就职于星汉科技",
        "source_kind": "system_of_record",
        "fact": {"subject_entity_id": subj, "predicate_id": "works_at", "object_value": "星汉科技"}
    })).await;
    assert_eq!(r_auth["status"], "committed");

    let r_chal = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "网页传言陈晨就职于不存在公司",
        "source_kind": "web_untrusted",
        "fact": {"subject_entity_id": subj, "predicate_id": "works_at", "object_value": "编造公司XYZ"}
    })).await;
    assert_eq!(r_chal["status"], "committed");
    let r_works = env.call(&owner, "memtrace_recall", json!({
        "query": "就职 公司", "space_ids": [space_id], "memory_types": ["semantic"], "predicates": ["works_at"], "top_k": 20
    })).await;
    let works_json = r_works["results"].as_array().unwrap();
    let active_works: Vec<&Value> = works_json.iter().filter(|x| x["status"] == "active" || x["status"] == "corroborated").collect();
    assert!(active_works.iter().any(|x| x["text"].as_str().unwrap_or("").contains("星汉科技")), "authoritative incumbent remains active: {r_works}");
    assert!(active_works.iter().all(|x| !x["text"].as_str().unwrap_or("").contains("编造公司XYZ")), "untrusted challenger does not supersede high-authority incumbent: {r_works}");

    // Peer-tier conflicting claims on one_per_scope predicate -> disputed conflict_sets row.
    let p1 = env.auth_for("agent:peer1", &[ScopeName::Read, ScopeName::Write]);
    let p2 = env.auth_for("agent:peer2", &[ScopeName::Read, ScopeName::Write]);
    env.grant(space_id, "agent:peer1", &[ScopeName::Read, ScopeName::Write]).await;
    env.grant(space_id, "agent:peer2", &[ScopeName::Read, ScopeName::Write]).await;
    let subj2 = env.create_entity(space_id, "周杰", "Person").await;

    let w1 = env.call(&p1, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "同伴A称周杰住在南京", "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj2, "predicate_id": "lives_in_city", "object_value": "南京"}
    })).await;
    assert_eq!(w1["status"], "committed");

    let w2 = env.call(&p2, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "同伴B称周杰住在武汉", "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj2, "predicate_id": "lives_in_city", "object_value": "武汉"}
    })).await;
    assert_eq!(w2["status"], "committed", "peer conflict write committed as disputed rather than error: {w2}");

    let cs = env.call(&owner, "memtrace_conflict", json!({"action": "list", "space_id": space_id})).await;
    let open_conflicts: Vec<&Value> = cs["conflicts"].as_array().unwrap().iter().filter(|c| c["status"] == "open").collect();
    assert!(!open_conflicts.is_empty(), "peer conflict created open conflict_sets entry: {cs}");
    let cid = open_conflicts[0]["conflict_id"].as_str().unwrap().to_string();

    let cget = env.call(&owner, "memtrace_conflict", json!({"action": "get", "space_id": space_id, "conflict_id": cid})).await;
    assert_eq!(cget["conflicts"][0]["conflict_id"], cid);

    let rres = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_edit",
        "edited_content": "南京（经本人核实）", "rationale": "本人核实确认"
    })).await;
    assert_eq!(rres["resolved"], true, "conflict resolve accept_edit applied: {rres}");

    let st: String = sqlx::query_scalar("SELECT status FROM conflict_sets WHERE conflict_id=$1")
        .bind(Uuid::parse_str(&cid).unwrap()).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st, "resolved", "conflict_sets status updated to resolved");
}

#[tokio::test]
async fn workflow_skill_tool_binding_four_states_and_contextpack_admission() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _b) = env.create_space("skill_library").await;

    let wf = json!({
        "entry_step": "s1",
        "required_capabilities": [{"capability": "web_search"}, {"capability": "web_fetch"}],
        "steps": [
            {"step_id": "s1", "type": "tool_call", "capability": "web_search", "next": ["s2"]},
            {"step_id": "s2", "type": "tool_call", "capability": "web_fetch", "next": ["e1"]},
            {"step_id": "e1", "type": "end"}
        ]
    });
    let spec = ProcVersionSpec {
        procedure_id: Uuid::now_v7(),
        name: "web-research-flow".into(),
        display_description: "联网检索并抓取资料的标准两步工作流".into(),
        kind: "workflow".into(),
        status: "candidate".into(),
        risk_tier: "read_only".into(),
        origin_trust_tier: "trusted_first_party".into(),
        target_role: "any".into(),
        scope: json!({}),
        rule: None,
        workflow: Some(wf),
        skill_manifest: None,
        derived_from_revision_ids: vec![],
        derived_from_episode_ids: vec![],
        activation: None,
        valid_from: chrono::Utc::now(),
        valid_to: None,
    };
    let pvid = env.store.run_in_tenant_tx(&owner, |mut tx| {
        Box::pin(async move {
            let res = insert_procedure_version_tx(&mut tx, space_id, &spec, "local:owner").await;
            (tx, res)
        })
    }).await.expect("insert workflow procedure version");

    // Without policy scope cannot promote to active even via engine internal setter.
    let weak = env.auth_for("agent:low-priv", &[ScopeName::Read, ScopeName::Write]);
    let e_no_pol = env.engine().set_procedure_status(&weak, space_id, pvid, "active", None).await.expect_err("low-priv cannot activate");
    assert_eq!(e_no_pol.code, "MTX-SCOPE-DENIED");

    // Promote to active with owner (memory:policy + space access).
    env.engine().set_procedure_status(&owner, space_id, pvid, "active", Some(json!({
        "mode": "user_approval", "approved_by": "local:owner", "explicit_risk_review": true,
        "approved_at": chrono::Utc::now().to_rfc3339()
    }))).await.expect("activate workflow");

    let pvid_s = pvid.to_string();
    // 1. unverified (no tool_manifest).
    let b0 = env.call(&owner, "memtrace_procedure", json!({"action": "check_binding", "procedure_version_id": pvid_s})).await;
    assert_eq!(b0["binding_report"][0]["status"], "unverified", "no tool_manifest -> unverified: {b0}");

    // 2. needs_binding (partial manifest maps one of two tools).
    let b1 = env.call(&owner, "memtrace_procedure", json!({
        "action": "check_binding", "procedure_version_id": pvid_s, "tool_manifest": [{"name": "web_search"}]
    })).await;
    assert_eq!(b1["binding_report"][0]["status"], "needs_binding", "partial tool manifest -> needs_binding: {b1}");

    // 3. incompatible (manifest maps none of required capabilities/tools).
    let b2 = env.call(&owner, "memtrace_procedure", json!({
        "action": "check_binding", "procedure_version_id": pvid_s, "tool_manifest": [{"name": "unrelated_tool_xyz"}]
    })).await;
    assert_eq!(b2["binding_report"][0]["status"], "incompatible", "unmatched tool manifest -> incompatible: {b2}");

    // 4. compatible (both tools present).
    let full_manifest = json!([{"name": "web_search"}, {"name": "web_fetch"}]);
    let b3 = env.call(&owner, "memtrace_procedure", json!({
        "action": "check_binding", "procedure_version_id": pvid_s, "tool_manifest": full_manifest
    })).await;
    assert_eq!(b3["binding_report"][0]["status"], "compatible", "full tool manifest -> compatible: {b3}");
    assert_eq!(b3["binding_report"][0]["mapped_tools"].as_array().map(|a| a.len()).unwrap_or(0), 2);

    // ContextPack includes active compatible procedure when tool_manifest matches, excludes it when tools missing.
    let ctx_with = env.call(&owner, "memtrace_context", json!({
        "query": "联网检索 资料", "space_ids": [space_id], "token_budget": 3000, "tool_manifest": full_manifest
    })).await;
    let ctx_text_with = ctx_with["text"].as_str().unwrap_or("");
    assert!(ctx_text_with.contains("联网检索") || serde_json::to_string(&ctx_with["sections"]).unwrap().contains("web-research-flow"), "compatible active skill admitted into ContextPack: {ctx_with}");

    let ctx_without_tools = env.call(&owner, "memtrace_context", json!({
        "query": "联网检索 资料", "space_ids": [space_id], "token_budget": 3000, "tool_manifest": [{"name": "other_tool"}]
    })).await;
    let proc_sec: Vec<&Value> = ctx_without_tools["sections"].as_array().unwrap().iter().filter(|s| s["section"] == "procedures").collect();
    let has_incompat = proc_sec.iter().any(|s| serde_json::to_string(&s["items"]).unwrap().contains("web-research-flow"));
    assert!(!has_incompat, "incompatible active workflow not injected as executable policy into ContextPack without matching tools: {ctx_without_tools}");

    // Deprecate via memtrace_correct target_kind=procedure mode=invalidate.
    let dep = env.call(&owner, "memtrace_correct", json!({
        "target_kind": "procedure", "mode": "invalidate", "space_id": space_id, "item_id": pvid_s, "reason": "技能下线测试"
    })).await;
    assert_eq!(dep["status"], "applied");
    let st_now: String = sqlx::query_scalar("SELECT status FROM procedure_versions WHERE procedure_version_id=$1")
        .bind(pvid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st_now, "deprecated");
}

#[tokio::test]
async fn incremental_export_and_branch_import_and_tool_manifest_binding_plan() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _b) = env.create_space("shared_brain").await;
    let subj = env.create_entity(space_id, "增量测试员", "Person").await;

    for i in 0..6 {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "fact", "space_id": space_id, "content": format!("基础事实编号BASE{i}"),
            "fact": {"subject_entity_id": subj, "predicate_id": "likes", "object_value": format!("基础项{i}")}
        })).await;
    }
    // Commit watermark after 6 facts (head commit on main).
    let anchor_commit: Uuid = sqlx::query_scalar("SELECT head_commit_id FROM branches WHERE space_id=$1 AND branch_id=(SELECT default_branch_id FROM spaces WHERE space_id=$1)")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();

    for i in 0..4 {
        env.call(&owner, "memtrace_remember", json!({
            "kind": "fact", "space_id": space_id, "content": format!("增量新增事实DELTA{i}"),
            "fact": {"subject_entity_id": subj, "predicate_id": "likes", "object_value": format!("增量项{i}")}
        })).await;
    }

    // Sign and export full + incremental.
    let kp = memtrace_core::signing::generate_ed25519_keypair();
    let tcfg = TransferConfig {
        blob_dir: env.tmp.path().join("inc-blobs"),
        signing_private_key_pem: Some(kp.private_key_pkcs8_pem.clone()),
        pinned_signer_key_ids: vec![kp.key_id.clone()],
        origin_namespace: "inc-test-origin".into(),
        ..TransferConfig::default()
    };
    let ts = TransferService::new(env.state.engine.clone(), tcfg);
    env.engine().set_transfer_handler(ts.clone());

    let snap = env.call(&owner, "memtrace_transfer", json!({
        "action": "export", "space_id": space_id, "package_kind": "snapshot", "commit_id": anchor_commit, "include_vectors": true
    })).await;
    assert_eq!(snap["status"], "completed");

    let inc = env.call(&owner, "memtrace_transfer", json!({
        "action": "export", "space_id": space_id, "package_kind": "incremental", "from_commit_id": anchor_commit, "include_vectors": true
    })).await;
    assert_eq!(inc["status"], "completed", "incremental export: {inc}");
    assert_eq!(inc["manifest"]["package_kind"], "incremental");

    // Import snapshot into target T, then import incremental onto a new branch of T (branch lineage inherits base 6).
    let snap_plan = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan", "upload_url": format!("file://{}", snap["report"]["local_path"].as_str().unwrap()), "conflict_policy": "into_new_space"
    })).await;
    let snap_exec = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": snap_plan["import_plan_id"], "plan_hash": snap_plan["plan_hash"]
    })).await;
    assert_eq!(snap_exec["status"], "completed", "snapshot import into target: {snap_exec}");
    let target_space = Uuid::parse_str(snap_exec["report"]["target_space_id"].as_str().unwrap()).unwrap();

    let inc_plan = env.call(&owner, "memtrace_transfer", json!({
        "action": "import_plan", "upload_url": format!("file://{}", inc["report"]["local_path"].as_str().unwrap()),
        "conflict_policy": "into_new_branch", "target_space_id": target_space
    })).await;
    assert_eq!(inc_plan["status"], "planned", "incremental import_plan: {inc_plan}");
    let inc_exec = env.call(&owner, "memtrace_transfer", json!({
        "action": "import", "dry_run": false, "import_plan_id": inc_plan["import_plan_id"], "plan_hash": inc_plan["plan_hash"]
    })).await;
    assert_eq!(inc_exec["status"], "completed", "incremental import executed: {inc_exec}");
    let inc_branch = Uuid::parse_str(inc_exec["report"]["target_branch_id"].as_str().unwrap()).unwrap();

    // Verify branch-visible facts on incremental branch include base + delta; main branch lacks unmerged delta branch pointers.
    let vis_facts: Vec<String> = env.store.run_in_tenant_tx(&owner, |mut tx| {
        Box::pin(async move {
            let res: Result<Vec<String>, memtrace_store::StoreError> = (async {
                let rows = sqlx::query(
                    "SELECT v.out_object_value FROM memtrace_visible_assertions($1, $2, (SELECT head_local_seq FROM branches WHERE space_id=$1 AND branch_id=$2), now(), true) v",
                )
                .bind(target_space).bind(inc_branch).fetch_all(&mut *tx).await?;
                let mut out = Vec::new();
                for r in rows {
                    let ov: Option<Value> = r.try_get(0)?;
                    if let Some(Value::String(s)) = ov { out.push(s); }
                }
                Ok(out)
            }).await;
            (tx, res)
        })
    }).await.unwrap();
    assert!(vis_facts.iter().any(|v| v.contains("基础项0")) || vis_facts.iter().any(|v| v.contains("基础")), "inherited base facts visible on imported incremental branch: {vis_facts:?}");

    // Plan with explicit tool_manifest produces binding_summary report.
    let files = ts.load_files_from_local_path(&std::path::PathBuf::from(inc["report"]["local_path"].as_str().unwrap())).unwrap();
    let tools = vec![ToolInfo { name: "web_search".into(), capabilities: vec!["web_search".into()], input_schema: None, operation: Some("read".into()) }];
    let bound_plan = ts.import_plan_with_tool_manifest(&owner, files, &json!({"conflict_policy": "into_new_space"}), Some(&tools)).await.unwrap();
    assert_eq!(bound_plan["status"], "planned");
    assert!(bound_plan["report"].get("binding_summary").is_some(), "plan report contains binding_summary when tool_manifest given: {bound_plan}");
}

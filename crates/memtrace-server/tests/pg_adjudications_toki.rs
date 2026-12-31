mod common;

use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use common::*;
use memtrace_core::types::ScopeName;

async fn seed_peer_open_conflict(env: &TestEnv, tag: &str) -> String {
    let owner = env.owner_auth();
    let (sid, _b) = env.create_space("user_profile").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;
    let subj = env.create_entity(sid, &format!("冲突人{tag}"), "Person").await;

    let p1_name = format!("agent:toki-peer1-{tag}");
    let p2_name = format!("agent:toki-peer2-{tag}");
    env.grant(sid, &p1_name, &[ScopeName::Read, ScopeName::Write]).await;
    env.grant(sid, &p2_name, &[ScopeName::Read, ScopeName::Write]).await;
    let p1 = env.auth_for(&p1_name, &[ScopeName::Read, ScopeName::Write]);
    let p2 = env.auth_for(&p2_name, &[ScopeName::Read, ScopeName::Write]);

    env.call(&p1, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": format!("A称{tag}住在南京"),
        "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": format!("南京{tag}")}
    })).await;
    env.call(&p2, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": format!("B称{tag}住在武汉"),
        "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": format!("武汉{tag}")}
    })).await;

    let cs = env.call(&owner, "memtrace_conflict", json!({"action": "list", "space_id": sid})).await;
    let open: Vec<&Value> = cs["conflicts"].as_array().unwrap().iter().filter(|c| c["status"] == json!("open")).collect();
    assert!(!open.is_empty(), "peer conflict created open conflict set: {cs}");
    open[0]["conflict_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn server_toki_adjudication_receipts_replay_cas_privacy_and_db_guards() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();

    let (sid_owner, _b0) = env.create_space("user_profile").await;
    env.grant(sid_owner, &owner.principal_id, ScopeName::all()).await;
    // Seed conflict in a dedicated space so filters are deterministic.
    let sid_seed = seed_peer_open_conflict(&env, "A1").await;
    let _ = sid_owner;

    // Find space of cid from admin_pool.
    let cid_u = Uuid::parse_str(&sid_seed).unwrap();
    let cid: Uuid = sqlx::query_scalar("SELECT conflict_id FROM conflict_sets WHERE conflict_id=$1")
        .bind(cid_u).fetch_one(&env.store.admin_pool).await.unwrap();
    let space_id: Uuid = sqlx::query_scalar("SELECT space_id FROM conflict_sets WHERE conflict_id=$1")
        .bind(cid).fetch_one(&env.store.admin_pool).await.unwrap();

    let cs = env.call(&owner, "memtrace_conflict", json!({"action": "list", "space_id": space_id})).await;
    let row = cs["conflicts"].as_array().unwrap().iter().find(|c| c["conflict_id"].as_str() == Some(sid_seed.as_str())).unwrap();
    let h_open = row["input_state_hash"].as_str().unwrap().to_string();
    assert!(h_open.starts_with("sha256:"));

    let cg = env.call(&owner, "memtrace_conflict", json!({"action": "get", "space_id": space_id, "conflict_id": sid_seed})).await;
    assert_eq!(cg["conflicts"][0]["input_state_hash"], json!(h_open));

    // defer -> no adjudication row
    env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "defer"
    })).await;
    let n0: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adjudications WHERE space_id=$1 AND kind='conflict_resolution' AND subject_id=$2")
        .bind(space_id).bind(&sid_seed).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(n0, 0);

    // Stale CAS rejected before mutation.
    let stale = env.call_err(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": "sha256:badbadbad", "idempotency_key": "stale-1"
    })).await;
    assert!(stale.code.contains("MTX-ADJUDICATION-STALE"), "got code {} msg {}", stale.code, stale.message);
    let st_after: String = sqlx::query_scalar("SELECT status FROM conflict_sets WHERE conflict_id=$1")
        .bind(cid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st_after, "open");

    // First resolve with CAS + idempotency key.
    let r1 = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": h_open, "idempotency_key": "toki-pg-1", "rationale": "核对确认"
    })).await;
    assert_eq!(r1["resolved"], json!(true));
    assert_eq!(r1["conflicts"][0]["input_state_hash"], json!(h_open));
    let adj_id1 = r1["conflicts"][0]["adjudication_id"].as_str().unwrap().to_string();

    // Replay returns same adjudication_id + replayed=true.
    let r2 = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": h_open, "idempotency_key": "toki-pg-1", "rationale": "核对确认"
    })).await;
    assert_eq!(r2["conflicts"][0]["adjudication_id"].as_str().unwrap(), adj_id1);
    assert_eq!(r2["conflicts"][0]["replayed"], json!(true));

    // Reused idempotency key with different payload -> 409 MTX-IDEMPOTENCY-KEY-REUSED.
    let reuse = env.call_err(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_b", "idempotency_key": "toki-pg-1"
    })).await;
    assert!(reuse.code.contains("MTX-IDEMPOTENCY-KEY-REUSED"), "got {}", reuse.code);

    // Non-keyed repeat preserves legacy behavior and no extra row.
    let nonkey = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid, "resolution": "accept_b"
    })).await;
    assert_eq!(nonkey["resolved"], json!(true));

    let n1: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adjudications WHERE space_id=$1 AND kind='conflict_resolution' AND subject_id=$2")
        .bind(space_id).bind(&sid_seed).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(n1, 1);

    let insp = env.call(&owner, "memtrace_inspect", json!({
        "kind": "adjudications", "space_id": space_id, "item_id": sid_seed, "limit": 50
    })).await;
    let recs: Vec<&Value> = insp["records"].as_array().unwrap().iter().filter(|r| r["kind"] == json!("conflict_resolution")).collect();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["policy_version"], json!("memtrace-conflict-policy-v1"));

    // accept_edit privacy boundary: edited plaintext must NOT appear in adjudications verdict.
    let cid2_s = seed_peer_open_conflict(&env, "B2").await;
    let secret_edit = "私密编辑正文 TOKISECRET778899";
    let space2: Uuid = sqlx::query_scalar("SELECT space_id FROM conflict_sets WHERE conflict_id=$1")
        .bind(Uuid::parse_str(&cid2_s).unwrap()).fetch_one(&env.store.admin_pool).await.unwrap();
    let re = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space2, "conflict_id": cid2_s, "resolution": "accept_edit",
        "edited_content": secret_edit, "rationale": "本人核实"
    })).await;
    assert_eq!(re["resolved"], json!(true));
    let verdict_txt: String = sqlx::query_scalar("SELECT verdict::text FROM adjudications WHERE space_id=$1 AND kind='conflict_resolution' ORDER BY created_at DESC LIMIT 1")
        .bind(space2).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(!verdict_txt.contains(secret_edit), "adjudications verdict must not embed edited plaintext: {verdict_txt}");
    let insp2 = env.call(&owner, "memtrace_inspect", json!({
        "kind": "adjudications", "space_id": space2, "limit": 20
    })).await;
    assert!(!serde_json::to_string(&insp2).unwrap().contains(secret_edit));

    // auto_policy adjudications exist in DB.
    let auto_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adjudications WHERE kind='auto_policy'")
        .fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(auto_cnt >= 4, "auto_policy adjudications logged: {auto_cnt}");

    // DB-level guards: triggers reject UPDATE/DELETE even for superuser; memtrace_app lacks UPDATE/DELETE grants; RLS forced.
    let upd = sqlx::query("UPDATE adjudications SET policy_version='x' WHERE space_id=$1")
        .bind(space_id).execute(&env.store.admin_pool).await;
    assert!(upd.is_err(), "trigger must forbid UPDATE on adjudications");
    let del = sqlx::query("DELETE FROM adjudications WHERE space_id=$1")
        .bind(space_id).execute(&env.store.admin_pool).await;
    assert!(del.is_err(), "trigger must forbid DELETE on adjudications");
    let privs = sqlx::query(
        "SELECT has_table_privilege('memtrace_app', 'public.adjudications', 'SELECT') AS sel, \
         has_table_privilege('memtrace_app', 'public.adjudications', 'INSERT') AS ins, \
         has_table_privilege('memtrace_app', 'public.adjudications', 'UPDATE') AS upd, \
         has_table_privilege('memtrace_app', 'public.adjudications', 'DELETE') AS del, \
         (SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid='public.adjudications'::regclass) AS rls_ok",
    ).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(privs.get::<bool, _>("sel") && privs.get::<bool, _>("ins"));
    assert!(!privs.get::<bool, _>("upd") && !privs.get::<bool, _>("del"));
    assert!(privs.get::<bool, _>("rls_ok"));
}

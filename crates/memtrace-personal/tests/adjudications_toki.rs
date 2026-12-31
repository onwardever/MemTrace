use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::PersonalEngine;

async fn seed_open_conflict(engine: &PersonalEngine, auth: &PersonalAuth, subj_name: &str) -> String {
    let sid = engine.default_space_id();
    let subj = Uuid::now_v7();
    let subj_name_s = subj_name.to_string();
    engine.db().write(move |conn| {
        conn.execute(
            "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Person',?3,?3,?4)",
            rusqlite::params![subj.to_string(), sid.to_string(), subj_name_s, memtrace_personal::db::now_micros()],
        )?;
        Ok(())
    }).await.unwrap();

    for city in ["城市甲Alpha", "城市乙Beta"] {
        engine.execute_tool(auth, "memtrace_remember", &json!({
            "kind": "fact", "space_id": sid.to_string(), "content": format!("{subj_name}住在{city}"),
            "source_kind": "peer_agent",
            "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "lives_in_city", "object_value": city}
        })).await.unwrap();
    }

    let cs = engine.execute_tool(auth, "memtrace_conflict", &json!({
        "action": "list", "space_id": sid.to_string()
    })).await.unwrap();
    let open: Vec<&Value> = cs["conflicts"].as_array().unwrap().iter().filter(|c| c["status"] == json!("open")).collect();
    assert!(!open.is_empty(), "expected open conflict set on personal: {cs}");
    open[0]["conflict_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn personal_toki_adjudication_receipts_replay_cas_and_privacy_boundary() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();

    let cid = seed_open_conflict(&engine, &auth, "冲突主体甲").await;

    // list exposes input_state_hash matching CAS expectations.
    let cs1 = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "list", "space_id": sid.to_string()
    })).await.unwrap();
    let row = cs1["conflicts"].as_array().unwrap().iter().find(|c| c["conflict_id"].as_str() == Some(cid.as_str())).unwrap();
    let h_open = row["input_state_hash"].as_str().unwrap().to_string();
    assert!(h_open.starts_with("sha256:"), "input_state_hash sha256 tag: {h_open}");

    let cget = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "list", "space_id": sid.to_string(), "conflict_id": cid
    })).await.unwrap();
    assert_eq!(cget["conflicts"][0]["input_state_hash"], json!(h_open));

    // defer is non-adjudicating: no conflict_resolution receipt written.
    let def = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "defer"
    })).await.unwrap();
    assert_eq!(def["resolved"], json!(false));
    let insp0 = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "adjudications", "space_id": sid.to_string(), "item_id": cid, "limit": 50
    })).await.unwrap();
    assert_eq!(insp0["records"].as_array().unwrap().iter().filter(|r| r["kind"] == json!("conflict_resolution")).count(), 0);

    // Stale CAS rejected before any mutation, conflict remains open, no receipt written.
    let stale = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": "sha256:deadbeefdeadbeef", "idempotency_key": "stale-cas-key"
    })).await;
    let serr = stale.unwrap_err();
    assert!(serr.code.contains("MTX-ADJUDICATION-STALE"), "expected MTX-ADJUDICATION-STALE, got {}", serr.code);

    let after_stale = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "list", "space_id": sid.to_string(), "conflict_id": cid
    })).await.unwrap();
    assert_eq!(after_stale["conflicts"][0]["status"], json!("open"));

    // First resolution with matching CAS + idempotency key.
    let r1 = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": h_open, "idempotency_key": "toki-idem-1", "rationale": "核实无误"
    })).await.unwrap();
    assert_eq!(r1["resolved"], json!(true));
    assert_eq!(r1["conflicts"][0]["status"], json!("resolved"));
    assert_eq!(r1["conflicts"][0]["input_state_hash"], json!(h_open));
    let adj_id1 = r1["conflicts"][0]["adjudication_id"].as_str().unwrap().to_string();
    assert!(Uuid::parse_str(&adj_id1).is_ok());
    assert!(r1.get("deduplicated").is_none(), "receipt fields stay inside conflict items allowed by schema");

    // Exact replay with same idempotency_key + decision payload -> same adjudication_id, replayed=true, still 1 row.
    let r2 = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "accept_a",
        "expected_input_state_hash": h_open, "idempotency_key": "toki-idem-1", "rationale": "核实无误"
    })).await.unwrap();
    assert_eq!(r2["conflicts"][0]["adjudication_id"].as_str().unwrap(), adj_id1);
    assert_eq!(r2["conflicts"][0]["replayed"], json!(true));

    // Same idempotency_key with different resolution -> MTX-IDEMPOTENCY-KEY-REUSED.
    let reuse = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "accept_b",
        "idempotency_key": "toki-idem-1"
    })).await.unwrap_err();
    assert!(reuse.code.contains("MTX-IDEMPOTENCY-KEY-REUSED"), "got {}", reuse.code);

    // Non-keyed repeat on already resolved conflict keeps legacy non-error behavior and no new row.
    let nonkey = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid, "resolution": "accept_b"
    })).await.unwrap();
    assert_eq!(nonkey["resolved"], json!(true));
    assert_eq!(nonkey["conflicts"][0]["status"], json!("resolved"));

    let insp1 = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "adjudications", "space_id": sid.to_string(), "item_id": cid, "limit": 50
    })).await.unwrap();
    let recs1: Vec<&Value> = insp1["records"].as_array().unwrap().iter().filter(|r| r["kind"] == json!("conflict_resolution")).collect();
    assert_eq!(recs1.len(), 1, "exactly one conflict_resolution adjudication recorded: {insp1}");
    assert_eq!(recs1[0]["policy_version"], json!("memtrace-conflict-policy-v1"));
    assert_eq!(recs1[0]["input_state_hash"], json!(h_open));

    // accept_edit receipt NEVER embeds edited plaintext (only revision ids + hashes).
    let secret_edit = "编辑正文绝密串 PRIVATERESOLVE8821";
    let cid2 = seed_open_conflict(&engine, &auth, "冲突主体乙").await;
    let re = engine.execute_tool(&auth, "memtrace_conflict", &json!({
        "action": "resolve", "space_id": sid.to_string(), "conflict_id": cid2, "resolution": "accept_edit",
        "edited_content": secret_edit, "rationale": "本人修正"
    })).await.unwrap();
    assert_eq!(re["resolved"], json!(true));
    let insp2 = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "adjudications", "space_id": sid.to_string(), "item_id": cid2, "limit": 50
    })).await.unwrap();
    let ser_all = serde_json::to_string(&insp2).unwrap();
    assert!(!ser_all.contains(secret_edit), "adjudications ledger must not store edited plaintext: {ser_all}");

    // Auto policy adjudications recorded during remember fact.
    let auto_count: i64 = engine.db().read(move |conn| {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM adjudications WHERE space_id=?1 AND kind='auto_policy'", rusqlite::params![sid.to_string()], |r| r.get(0))?;
        Ok(n)
    }).await.unwrap();
    assert!(auto_count >= 4, "auto policy adjudications recorded for fact writes: {auto_count}");

    // Append-only triggers forbid UPDATE and DELETE even via direct SQL.
    let upd = engine.db().write(move |conn| {
        conn.execute("UPDATE adjudications SET subject_id='tampered' WHERE space_id=?1", rusqlite::params![sid.to_string()])?;
        Ok(())
    }).await;
    assert!(upd.is_err(), "UPDATE on adjudications must abort");
    let del = engine.db().write(move |conn| {
        conn.execute("DELETE FROM adjudications WHERE space_id=?1", rusqlite::params![sid.to_string()])?;
        Ok(())
    }).await;
    assert!(del.is_err(), "DELETE on adjudications must abort");
}

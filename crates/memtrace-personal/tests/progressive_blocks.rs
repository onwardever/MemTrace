use serde_json::json;
use tempfile::TempDir;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::PersonalEngine;

#[tokio::test]
async fn progressive_index_topic_blocks_cas_and_erase_via_mcp_tools() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();

    let b1 = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "prefs/food.md", "content": "爱吃潮汕牛肉火锅，对花生过敏", "description": "饮食偏好与过敏", "pinned": true
    })).await.unwrap();
    let bid1 = b1["proposed_diff"][0]["block_id"].as_str().unwrap().to_string();
    assert_eq!(b1["proposed_diff"][0]["version"], json!(1));
    assert_eq!(b1["proposed_diff"][0]["path"], json!("/memories/prefs/food.md"));

    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "prefs/travel.md", "content": "旅行喜欢去云南大理徒步", "description": "旅行目的地偏好"
    })).await.unwrap();

    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "session/private-note.md", "content": "SESSION_ONLY_SECRET_ZQW77", "session_id": "sess-A"
    })).await.unwrap();

    // view="index" with NO query/token_budget (tests conditional allOf required rules).
    let idx = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "index"})).await.unwrap();
    let idx_txt = idx["text"].as_str().unwrap();
    assert!(idx_txt.contains("/memories/prefs/food.md") && idx_txt.contains("饮食偏好与过敏"), "index text: {idx_txt}");
    assert!(idx_txt.contains("/memories/prefs/travel.md"), "index text: {idx_txt}");
    assert!(!idx_txt.contains("SESSION_ONLY_SECRET_ZQW77"), "session block must not leak into anonymous index: {idx_txt}");
    let sec_items = idx["sections"][0]["items"].as_array().unwrap();
    assert!(sec_items.iter().any(|i| i["text"].as_str() == Some("爱吃潮汕牛肉火锅，对花生过敏") || i["text"].as_str().unwrap().contains("爱吃潮汕牛肉火锅")));

    // view="topic" exact file and folder prefix.
    let t_file = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "/memories/prefs/food.md"})).await.unwrap();
    assert!(t_file["text"].as_str().unwrap().contains("爱吃潮汕牛肉火锅") && t_file["text"].as_str().unwrap().contains("version=1"));

    let t_folder = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "/memories/prefs"})).await.unwrap();
    let tf_txt = t_folder["text"].as_str().unwrap();
    assert!(tf_txt.contains("prefs/food.md") && tf_txt.contains("prefs/travel.md"), "folder topic view: {tf_txt}");

    // pack view includes <memory_index> and excludes other-session blocks unless session_id matches.
    let pack_anon = engine.execute_tool(&auth, "memtrace_context", &json!({"query": "饮食偏好", "token_budget": 2000})).await.unwrap();
    assert!(pack_anon["text"].as_str().unwrap().contains("<memory_index>"), "pack includes memory_index: {}", pack_anon["text"]);
    assert!(!pack_anon["text"].as_str().unwrap().contains("SESSION_ONLY_SECRET_ZQW77"));

    let pack_sess_a = engine.execute_tool(&auth, "memtrace_context", &json!({"query": "SESSION_ONLY_SECRET_ZQW77", "token_budget": 2000, "session_id": "sess-A"})).await.unwrap();
    assert!(serde_json::to_string(&pack_sess_a["sections"]).unwrap().contains("SESSION_ONLY_SECRET_ZQW77"), "matching session block visible: {pack_sess_a}");

    // CAS update with expected_version=1 succeeds -> version 2; stale expected_version=1 fails.
    let u = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "prefs/food.md", "content": "爱吃潮汕牛肉火锅和砂锅粥，对花生过敏", "expected_version": 1
    })).await.unwrap();
    assert_eq!(u["proposed_diff"][0]["version"], json!(2));
    assert_eq!(u["proposed_diff"][0]["action"], json!("updated"));

    let stale = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "prefs/food.md", "content": "过期并发写", "expected_version": 1
    })).await;
    assert!(stale.is_err(), "stale expected_version must fail CAS");
    let after_cas = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "prefs/food.md"})).await.unwrap();
    assert!(after_cas["text"].as_str().unwrap().contains("砂锅粥"), "successful CAS update preserved, stale write rejected");

    // Path traversal rejected by engine.
    for bad_label in ["../escape.md", "/memories/../../etc/passwd", "/memories/%2e%2e/x"] {
        let r = engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "block", "label": bad_label, "content": "bad"})).await;
        assert!(r.is_err(), "traversal label {bad_label} must be rejected");
    }

    // context_block delete via memtrace_correct requires Erase scope and removes block.
    let mut no_erase = auth.clone();
    no_erase.scopes = vec![memtrace_core::types::ScopeName::Write];
    let denied = engine.execute_tool(&no_erase, "memtrace_correct", &json!({
        "target_kind": "context_block", "mode": "erase", "item_id": bid1, "reason": "no scope", "space_id": sid.to_string()
    })).await.unwrap_err();
    assert_eq!(denied.code, "MTX-SCOPE-DENIED");

    let del = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "context_block", "mode": "erase", "item_id": bid1, "reason": "delete note", "space_id": sid.to_string()
    })).await.unwrap();
    assert_eq!(del["status"], "applied");

    let gone = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "prefs/food.md"})).await.unwrap();
    assert!(gone["sections"].as_array().map(|a| a.is_empty()).unwrap_or(true), "deleted block absent from sections: {gone}");

    let w1 = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "idem/note.md", "content": "first-write", "idempotency_key": "blk-idem-1"
    })).await.unwrap();
    let w2 = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "block", "label": "idem/note.md", "content": "second-write-should-not-overwrite", "idempotency_key": "blk-idem-1"
    })).await.unwrap();
    assert_eq!(w2["deduplicated"], json!(true));
    assert_eq!(w1["proposed_diff"][0]["version"], json!(1));
    assert_eq!(w2["proposed_diff"][0]["version"], json!(1));
    let idem_view = engine.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "idem/note.md"})).await.unwrap();
    assert!(idem_view["text"].as_str().unwrap().contains("first-write"));

    let idem_bid = w1["proposed_diff"][0]["block_id"].as_str().unwrap().to_string();
    let d1 = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "context_block", "mode": "erase", "item_id": idem_bid, "reason": "idem del", "idempotency_key": "blk-del-1"
    })).await.unwrap();
    let d2 = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "context_block", "mode": "erase", "item_id": idem_bid, "reason": "idem del", "idempotency_key": "blk-del-1"
    })).await.unwrap();
    assert_eq!(d1["commit_id"], d2["commit_id"]);
    assert_eq!(d2["status"], json!("applied"));
}

#[tokio::test]
async fn personal_v1_to_current_migration_preserves_data_and_creates_backup() {
    let tmp = TempDir::new().unwrap();
    let sid;
    {
        let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
        let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
        sid = engine.default_space_id();
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "block", "label": "keep.md", "content": "survives v1->v2 migration"
        })).await.unwrap();
    }

    let paths = memtrace_personal::db::DbPaths::from_root(tmp.path());
    {
        let conn = rusqlite::Connection::open(&paths.db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX IF EXISTS context_blocks_label_scope_idx; PRAGMA user_version = 1; DELETE FROM meta_kv WHERE key='schema_version';",
        ).unwrap();
        let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(uv, 1);
    }

    let engine2 = PersonalEngine::open(tmp.path(), false).await.unwrap();
    assert_eq!(engine2.default_space_id(), sid);
    let auth = PersonalAuth::local_owner(engine2.tenant_id(), false).unwrap();
    let v = engine2.execute_tool(&auth, "memtrace_context", &json!({"view": "topic", "topic_path": "keep.md"})).await.unwrap();
    assert!(v["text"].as_str().unwrap().contains("survives v1->v2 migration"));

    let conn = rusqlite::Connection::open(&paths.db_path).unwrap();
    let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(uv, i64::from(memtrace_personal::ddl::SCHEMA_VERSION));
    let idx_cnt: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='context_blocks_label_scope_idx'",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(idx_cnt, 1);
    let new_tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('entity_merges', 'memory_access_stats', 'adjudications')",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(new_tables, 3);
    drop(conn);

    let snaps: Vec<_> = std::fs::read_dir(&paths.backups_dir).unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&format!("pre-migrate-v1-to-v{}-", memtrace_personal::ddl::SCHEMA_VERSION)))
        .collect();
    assert_eq!(snaps.len(), 1, "expected one pre-migration snapshot, got {snaps:?}");
}

mod common;

use common::*;
use serde_json::json;
use uuid::Uuid;

use memtrace_core::types::ScopeName;

#[tokio::test]
async fn server_progressive_blocks_end_to_end_with_rls_and_security_definer_delete() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();
    let (sid, _mb) = env.create_space("project_context").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;

    let b1 = env.call(&owner, "memtrace_remember", json!({
        "kind": "block", "space_id": sid.to_string(), "label": "system/identity.md",
        "content": "项目代号星桥，核心约束是写路径零外部 LLM 调用", "description": "项目核心约束", "pinned": true,
    })).await;
    let bid1 = b1["proposed_diff"][0]["block_id"].as_str().unwrap().to_string();

    env.call(&owner, "memtrace_remember", json!({
        "kind": "block", "space_id": sid.to_string(), "label": "runbooks/payments.md",
        "content": "支付网关重试必须带幂等键", "description": "支付排障手册",
    })).await;

    let _sess = env.call(&owner, "memtrace_remember", json!({
        "kind": "block", "space_id": sid.to_string(), "label": "session/a-only.md",
        "content": "SESS_A_ONLY_CONTENT_882", "session_id": "sess-A",
    })).await;

    let idx = env.call(&owner, "memtrace_context", json!({"view": "index", "space_ids": [sid.to_string()]})).await;
    let itxt = idx["text"].as_str().unwrap();
    assert!(itxt.contains("/memories/system/identity.md") && itxt.contains("支付排障手册"), "server index text: {itxt}");
    assert!(!itxt.contains("SESS_A_ONLY_CONTENT_882"), "session block hidden without session_id");

    let t = env.call(&owner, "memtrace_context", json!({"view": "topic", "topic_path": "runbooks", "space_ids": [sid.to_string()]})).await;
    assert!(t["text"].as_str().unwrap().contains("支付网关重试必须带幂等键"));

    let pack = env.call(&owner, "memtrace_context", json!({"query": "项目代号星桥", "space_ids": [sid.to_string()], "token_budget": 2000})).await;
    assert!(pack["text"].as_str().unwrap().contains("<memory_index>"), "pack contains memory_index");
    assert!(pack["text"].as_str().unwrap().contains("<core_blocks>"), "pinned block still in core_blocks");

    // CAS conflict check via MCP tool.
    let e_cas = env.call_err(&owner, "memtrace_remember", json!({
        "kind": "block", "space_id": sid.to_string(), "label": "runbooks/payments.md", "content": "冲突写", "expected_version": 9
    })).await;
    assert_eq!(e_cas.code, "MTX-VERSION-CONFLICT", "expected version conflict code: {}", e_cas.code);

    // context_block erase requires memory:erase and uses SECURITY DEFINER function under RLS.
    let rw_only = env.auth_for(&owner.principal_id, &[ScopeName::Read, ScopeName::Write]);
    // Must also grant space access to rw_only for same principal: space_grants already has all scopes for principal; token scope narrows via AuthContext.
    let e_denied = env.call_err(&rw_only, "memtrace_correct", json!({
        "target_kind": "context_block", "mode": "erase", "item_id": bid1, "reason": "test", "space_id": sid.to_string()
    })).await;
    assert_eq!(e_denied.code, "MTX-SCOPE-DENIED");

    let del = env.call(&owner, "memtrace_correct", json!({
        "target_kind": "context_block", "mode": "erase", "item_id": bid1, "reason": "delete block", "space_id": sid.to_string()
    })).await;
    assert_eq!(del["status"], "applied");

    let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_blocks WHERE space_id=$1 AND block_id=$2")
        .bind(sid).bind(Uuid::parse_str(&bid1).unwrap()).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(cnt, 0, "context block physically deleted via SECURITY DEFINER function");
}

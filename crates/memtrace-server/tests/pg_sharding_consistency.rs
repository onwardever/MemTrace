mod common;

use common::*;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use memtrace_store::{ShardPoolRouter, Store, StoreConfig};

#[tokio::test]
async fn cross_pg_shard_routing_and_epoch_fencing_and_offline_breaker() {
    let env = spawn_env(PG17_HOST).await; // local metadata + local shard pool on PG17
    let owner = env.owner_auth();

    // Create SAME-named database on PG18 remote shard host and migrate schema there.
    let remote_admin_url = format!("postgres://postgres:postgres@{}:5432/postgres", PG18_HOST);
    let remote_admin = PgPoolOptions::new().max_connections(2).connect(&remote_admin_url).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE \"{}\"", env.db_name)).execute(&remote_admin).await.expect("create same-named db on pg18");

    let remote_url = format!("postgres://postgres:postgres@{}:5432/{}", PG18_HOST, env.db_name);
    let remote_store = Store::connect(StoreConfig::from_url(&remote_url)).await.unwrap();
    remote_store.migrate().await.unwrap();

    // Marker tables on each backend to prove where router's pool executes queries.
    sqlx::query("CREATE TABLE public._shard_marker (tag text PRIMARY KEY)").execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO public._shard_marker (tag) VALUES ('pg17-local-backend')").execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("CREATE TABLE public._shard_marker (tag text PRIMARY KEY)").execute(&remote_store.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO public._shard_marker (tag) VALUES ('pg18-remote-shard')").execute(&remote_store.admin_pool).await.unwrap();

    // Shard groups: group 1 = local PG17, group 7 = remote PG18.
    for (gid, host) in [(1i32, PG17_HOST), (7i32, PG18_HOST)] {
        sqlx::query("INSERT INTO shard_groups (group_id, rw_host, rw_port, ro_host, ro_port, az, state) VALUES ($1, $2, 5432, $2, 5432, 'az-test', 'active')")
            .bind(gid).bind(host).execute(&env.store.admin_pool).await.unwrap();
    }
    for (psg, gid) in [(0i32, 1i32), (7i32, 7i32)] {
        sqlx::query("INSERT INTO shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state) VALUES ($1, $2, $3, 1, 'active')")
            .bind(env.tenant_id).bind(psg).bind(gid).execute(&env.store.admin_pool).await.unwrap();
    }

    // Space on group 7 (remote PG18 shard).
    let (sp_remote, _br) = env.create_space("agent_experience").await;
    sqlx::query("UPDATE spaces SET placement_shard_group=7 WHERE space_id=$1").bind(sp_remote).execute(&env.store.admin_pool).await.unwrap();
    let _ = owner;

    // Space on default group 0 -> local PG17 pool.
    let (sp_local, _) = env.create_space("agent_experience").await;

    let router = ShardPoolRouter::new(env.store.clone());
    let (info_r, pool_r) = router.route_pool(sp_remote, "strict").await.expect("route remote space");
    assert_eq!(info_r.shard_group_id, Some(7));
    assert_eq!(info_r.selected_endpoint, "rw");
    sqlx::query("GRANT SELECT ON public._shard_marker TO memtrace_app").execute(&remote_store.admin_pool).await.unwrap();
    sqlx::query("GRANT SELECT ON public._shard_marker TO memtrace_app").execute(&env.store.admin_pool).await.unwrap();
    let tag_r: String = sqlx::query_scalar("SELECT tag FROM _shard_marker LIMIT 1").fetch_one(&pool_r).await.unwrap();
    assert_eq!(tag_r, "pg18-remote-shard", "shard router pool executes on remote PG18 backend!");

    let (info_l, pool_l) = router.route_pool(sp_local, "strict").await.expect("route local space");
    assert_eq!(info_l.placement_shard_group, 0);
    let tag_l: String = sqlx::query_scalar("SELECT tag FROM _shard_marker LIMIT 1").fetch_one(&pool_l).await.unwrap();
    assert_eq!(tag_l, "pg17-local-backend", "local space routes to local PG17 backend");

    // Leader epoch lease fence: epoch 1 valid -> bump to 2 -> old epoch 1 fenced.
    router.assert_leader_epoch(sp_local, 1).await.expect("epoch 1 lease valid");
    let new_epoch = router.bump_write_epoch(sp_local).await.unwrap();
    assert_eq!(new_epoch, 2);
    let e_fenced = router.assert_leader_epoch(sp_local, 1).await.expect_err("stale epoch 1 fenced");
    assert_eq!(e_fenced.code, "MTX-EPOCH-FENCED");
    router.assert_leader_epoch(sp_local, 2).await.expect("new epoch 2 lease valid");

    // Offline shard breaker for strict/causal read.
    sqlx::query("UPDATE shard_groups SET state='offline' WHERE group_id=7").execute(&env.store.admin_pool).await.unwrap();
    let e_off = router.route_info(sp_remote, "strict").await.expect_err("offline shard fails strict");
    assert_eq!(e_off.code, "MTX-CONSISTENCY-UNAVAILABLE");
    sqlx::query("UPDATE shard_groups SET state='active' WHERE group_id=7").execute(&env.store.admin_pool).await.unwrap();

    // REST routing endpoint exposes routing metadata to authorized caller.
    let http = env.start_http().await;
    let r_api = reqwest::Client::new().get(format!("{}/v1/routing/{sp_local}?consistency=strict", http.base_url))
        .bearer_auth(OWNER_TOKEN).send().await.unwrap();
    assert_eq!(r_api.status(), 200);
    let rj: Value = r_api.json().await.unwrap();
    assert_eq!(rj["write_epoch"], 2);
}

#[tokio::test]
async fn routing_state_write_fencing_and_consistency_levels() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _b) = env.create_space("agent_experience").await;

    env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "迁移前排空期写入基线记忆 MIG_FENCE_A"})).await;

    // Simulate shard draining/migrating state on space_routing.
    sqlx::query("UPDATE space_routing SET state='migrating' WHERE space_id=$1").bind(space_id).execute(&env.store.admin_pool).await.unwrap();

    // Writes fenced immediately with MTX-WRITE-FENCED (non-protocol business error, non-retryable).
    let e_w = env.call_err(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "迁移期间写入应被围栏拦截"})).await;
    assert_eq!(e_w.code, "MTX-WRITE-FENCED", "write fenced during migrating state: {e_w:?}");
    assert!(!e_w.retryable);

    // strict consistency read rejected on non-active routing state; eventual allowed.
    let e_strict = env.call_err(&owner, "memtrace_recall", json!({"query": "MIG_FENCE_A", "space_ids": [space_id], "consistency": "strict"})).await;
    assert_eq!(e_strict.code, "MTX-CONSISTENCY-UNAVAILABLE", "strict consistency fails closed on migrating space");
    let r_eventual = env.call(&owner, "memtrace_recall", json!({"query": "MIG_FENCE_A", "space_ids": [space_id], "consistency": "eventual"})).await;
    assert!(!r_eventual["results"].as_array().unwrap().is_empty(), "eventual read still serves during draining/migration");

    // Restore active state -> writes resume.
    sqlx::query("UPDATE space_routing SET state='active' WHERE space_id=$1").bind(space_id).execute(&env.store.admin_pool).await.unwrap();
    let ok_w = env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "切回active后恢复写入成功 MIG_FENCE_B"})).await;
    assert_eq!(ok_w["status"], "committed");

    // Causal token watermark enforcement: valid token from context passes; future watermark triggers MTX-CAUSAL-LAG.
    let ctx = env.call(&owner, "memtrace_context", json!({"query": "MIG_FENCE_B", "space_ids": [space_id], "token_budget": 2000, "consistency": "per_space_snapshot"})).await;
    let tok = ctx["causal_token"].as_str().unwrap().to_string();
    let r_causal_ok = env.call(&owner, "memtrace_recall", json!({"query": "MIG_FENCE_B", "space_ids": [space_id], "consistency": "session_causal", "causal_token": tok})).await;
    assert_eq!(r_causal_ok["partial"], false);

    // Forge a token watermark far ahead of local_seq (simulates lagging replica) -> causal floor rejects with MTX-CAUSAL-LAG (after retries exhausted).
    let forged = json!({"v": 1, "snapshots": [{"space_id": space_id, "branch_id": Uuid::now_v7(), "local_seq": 999999, "commit_id": Uuid::now_v7()}]});
    let forged_tok = base64_url_no_pad(&serde_json::to_vec(&forged).unwrap());
    let e_lag = env.call_err(&owner, "memtrace_recall", json!({"query": "MIG_FENCE_B", "space_ids": [space_id], "consistency": "session_causal", "causal_token": forged_tok})).await;
    assert_eq!(e_lag.code, "MTX-CAUSAL-LAG", "causal watermark floor enforced: {e_lag:?}");
    assert!(e_lag.retryable, "causal lag marked retryable for replica catch-up");

    let http2 = env.start_http().await;
    let r_no = reqwest::Client::new().get(format!("{}/v1/routing/{}", http2.base_url, space_id)).bearer_auth("bad").send().await.unwrap();
    assert_eq!(r_no.status(), 401);
}

fn base64_url_no_pad(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}


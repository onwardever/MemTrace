use std::sync::Arc;

use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::signing::{mint_hmac_ticket, verify_hmac_ticket};
use memtrace_store::Store;

pub async fn run_doctor(store: Arc<Store>) -> anyhow::Result<(bool, Value)> {
    let mut checks = Vec::new();
    let mut all_ok = true;

    let mut push_check = |name: &str, ok: bool, detail: Value| {
        if !ok {
            all_ok = false;
        }
        checks.push(json!({"name": name, "ok": ok, "detail": detail}));
    };

    let server_version: String = sqlx::query_scalar("SELECT current_setting('server_version')")
        .fetch_one(&store.admin_pool)
        .await?;
    let preloads_opt: Option<String> = sqlx::query_scalar::<_, String>("SELECT current_setting('shared_preload_libraries', true)")
        .fetch_one(&store.admin_pool).await.ok();
    let (preloads_label, preloaded_ok) = match &preloads_opt {
        Some(p) => (p.clone(), p.split(',').any(|s| s.trim() == "pg_textsearch")),
        None => {
            let probe = sqlx::query_scalar::<_, String>("SELECT to_bm25query('doctor_preload_probe', 'idx_search_documents_bm25')::text")
                .fetch_one(&store.admin_pool).await;
            match probe {
                Ok(s) if s.starts_with("pg_textsearch") => ("<GUC restricted; functional bm25 probe ok>".to_string(), true),
                _ => ("<GUC restricted; functional bm25 probe failed>".to_string(), false),
            }
        }
    };
    push_check("postgres_version_supported", server_version.starts_with("17.") || server_version.starts_with("18."), json!({"server_version": server_version, "shared_preload_libraries": preloads_label}));
    push_check("pg_textsearch_preloaded", preloaded_ok, json!({"preloads": preloads_label, "guc_visible": preloads_opt.is_some()}));

    let exts: Vec<(String, String)> = sqlx::query_as("SELECT extname, extversion FROM pg_extension ORDER BY extname")
        .fetch_all(&store.admin_pool)
        .await?;
    let ext_map: serde_json::Map<String, Value> = exts.iter().map(|(n, v)| (n.clone(), json!(v))).collect();
    push_check("pgvector_extension_present", ext_map.contains_key("vector"), json!(ext_map));
    push_check("pg_textsearch_extension_present", ext_map.contains_key("pg_textsearch"), json!(ext_map));
    push_check("pgcrypto_extension_present", ext_map.contains_key("pgcrypto"), json!(ext_map));

    let rls_rows = sqlx::query(
        "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity,
                (SELECT COUNT(*) FROM pg_policies p WHERE p.schemaname='public' AND p.tablename=c.relname) AS policy_count
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname='public' AND c.relkind IN ('r','p')",
    )
    .fetch_all(&store.admin_pool)
    .await?;
    let mut tenant_tables = 0usize;
    let mut rls_enabled = 0usize;
    let mut rls_forced = 0usize;
    let mut missing_policies = Vec::new();
    for r in &rls_rows {
        let name: String = r.try_get("relname")?;
        let en: bool = r.try_get("relrowsecurity")?;
        let fc: bool = r.try_get("relforcerowsecurity")?;
        let pc: i64 = r.try_get("policy_count")?;
        tenant_tables += 1;
        if en { rls_enabled += 1; }
        if fc { rls_forced += 1; }
        if pc == 0 {
            missing_policies.push(name);
        }
    }
    push_check(
        "rls_enabled_forced_policies_on_public_tables",
        tenant_tables > 30 && rls_enabled == tenant_tables && rls_forced == tenant_tables && missing_policies.is_empty(),
        json!({"tables": tenant_tables, "rls_enabled": rls_enabled, "rls_forced": rls_forced, "missing_policies": missing_policies}),
    );

    let app_role: (bool, bool, bool) = sqlx::query_as(
        "SELECT rolsuper, rolbypassrls, rolinherit FROM pg_roles WHERE rolname='memtrace_app'",
    )
    .fetch_one(&store.admin_pool)
    .await?;
    push_check("app_role_non_superuser_no_bypassrls", !app_role.0 && !app_role.1, json!({"rolsuper": app_role.0, "rolbypassrls": app_role.1}));

    let infra_denied: bool = sqlx::query_scalar("SELECT NOT (has_table_privilege('memtrace_app', 'public.api_keys', 'SELECT') OR has_table_privilege('memtrace_app', 'public.shard_groups', 'SELECT') OR has_table_privilege('memtrace_app', 'public._memtrace_migrations', 'SELECT'))")
        .fetch_one(&store.admin_pool)
        .await?;
    push_check("infra_tables_not_accessible_by_app_role", infra_denied, json!({}));

    let ks_priv: bool = sqlx::query_scalar("SELECT has_table_privilege('memtrace_app', 'memtrace_private.key_store', 'SELECT')")
        .fetch_one(&store.admin_pool)
        .await?;
    push_check("key_store_not_readable_by_app_role", !ks_priv, json!({"app_can_select_key_store": ks_priv}));

    let hnsw_invalid: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname FROM pg_class c JOIN pg_index i ON i.indexrelid=c.oid
         JOIN pg_am am ON am.oid=c.relam WHERE am.amname='hnsw' AND (NOT i.indisvalid OR NOT i.indisready)",
    )
    .fetch_all(&store.admin_pool)
    .await?;
    push_check("hnsw_indexes_valid_and_ready", hnsw_invalid.is_empty(), json!({"invalid_indexes": hnsw_invalid}));

    let bm25_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_class c JOIN pg_am am ON am.oid=c.relam WHERE am.amname='bm25' AND c.relname='idx_search_documents_bm25'",
    )
    .fetch_one(&store.admin_pool)
    .await?;
    push_check("bm25_index_exists", bm25_count == 1, json!({"count": bm25_count}));

    let now = chrono::Utc::now().timestamp();
    let good_ticket = mint_hmac_ticket(&store.ticket_key, &store.config.default_tenant_id.to_string(), "local:owner", now + 300)?;
    let bad_ticket = format!("{}00", &good_ticket[..good_ticket.len() - 2]);
    let expired_ticket = mint_hmac_ticket(&store.ticket_key, &store.config.default_tenant_id.to_string(), "local:owner", now - 10)?;
    push_check("hmac_ticket_sign_and_verify", verify_hmac_ticket(&store.ticket_key, &good_ticket).is_some(), json!({}));
    push_check("hmac_ticket_rejects_tamper", verify_hmac_ticket(&store.ticket_key, &bad_ticket).is_none(), json!({}));
    push_check("hmac_ticket_rejects_expired", verify_hmac_ticket(&store.ticket_key, &expired_ticket).is_none(), json!({}));

    let (sql_ticket_ok, forged_null, expired_null) = {
        let mut tx = store.admin_pool.begin().await?;
        sqlx::query("SET LOCAL ROLE memtrace_app").execute(&mut *tx).await?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&good_ticket).execute(&mut *tx).await?;
        let got: Option<Uuid> = sqlx::query_scalar("SELECT memtrace_ticket_tenant()").fetch_one(&mut *tx).await?;
        let sql_bad = format!("{}ff", &good_ticket[..good_ticket.len() - 2]);
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&sql_bad).execute(&mut *tx).await?;
        let bad_t: Option<Uuid> = sqlx::query_scalar("SELECT memtrace_ticket_tenant()").fetch_one(&mut *tx).await?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&expired_ticket).execute(&mut *tx).await?;
        let exp_t: Option<Uuid> = sqlx::query_scalar("SELECT memtrace_ticket_tenant()").fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        (got == Some(store.config.default_tenant_id), bad_t.is_none(), exp_t.is_none())
    };
    push_check("sql_ticket_claims_valid", sql_ticket_ok, json!({}));
    push_check("sql_ticket_rejects_forged_and_expired", forged_null && expired_null, json!({"forged_null": forged_null, "expired_null": expired_null}));

    let rls_probe_ok = check_rls_row_isolation(store.clone()).await.unwrap_or(false);
    push_check("rls_row_isolation_live_probe", rls_probe_ok, json!({}));

    Ok((all_ok, json!({
        "ok": all_ok,
        "server_version": server_version,
        "extensions": ext_map,
        "checks": checks,
    })))
}

async fn check_rls_row_isolation(store: Arc<Store>) -> anyhow::Result<bool> {
    let sid_a = Uuid::now_v7();
    let tenant_a = store.config.default_tenant_id;
    let space = sqlx::query(
        "INSERT INTO spaces (tenant_id, space_id, owner_principal_id, space_kind) VALUES ($1, $2, 'doctor:owner', 'agent_experience') ON CONFLICT DO NOTHING",
    )
    .bind(tenant_a).bind(sid_a).execute(&store.admin_pool).await?;
    let inserted = space.rows_affected() > 0;

    let mut tx2 = store.app_pool.begin().await?;
    let other_tenant_ticket = {
        let exp = chrono::Utc::now().timestamp() + 300;
        let other_tenant = Uuid::now_v7();
        mint_hmac_ticket(&store.ticket_key, &other_tenant.to_string(), "doctor:outsider", exp)?
    };
    sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&other_tenant_ticket).execute(&mut *tx2).await?;
    let cnt_with_other_ticket: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spaces WHERE space_id=$1").bind(sid_a).fetch_one(&mut *tx2).await?;
    let cross_tenant_insert = sqlx::query("INSERT INTO spaces (tenant_id, space_id, owner_principal_id, space_kind) VALUES ($1, $2, 'evil', 'agent_experience')")
        .bind(tenant_a).bind(Uuid::now_v7()).execute(&mut *tx2).await;
    tx2.rollback().await?;

    sqlx::query("DELETE FROM spaces WHERE tenant_id=$1 AND space_id=$2").bind(tenant_a).bind(sid_a).execute(&store.admin_pool).await?;

    Ok(inserted && cnt_with_other_ticket == 0 && cross_tenant_insert.is_err())
}

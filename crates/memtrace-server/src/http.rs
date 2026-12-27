use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{json, Value};
use sqlx::Row;
use tokio_util::sync::CancellationToken;
use tower::Service;
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_store::StoreError;

use crate::app::AppState;
use crate::authn::www_authenticate_header;
use crate::mcp_handler::MemTraceMcp;

pub fn build_router(state: Arc<AppState>) -> Router {
    let mut scfg = StreamableHttpServerConfig::default();
    scfg.legacy_session_mode = false;
    scfg.json_response = true;
    scfg.stateless_protocol_metadata_required = false;
    if let Ok(u) = url_host(&state.cfg.public_base_url) {
        if !scfg.allowed_hosts.contains(&u) {
            scfg.allowed_hosts.push(u);
        }
    }
    for h in &state.cfg.allowed_hosts_extra {
        if h == "*" {
            scfg.allowed_hosts.clear();
            break;
        }
        if !scfg.allowed_hosts.contains(h) {
            scfg.allowed_hosts.push(h.clone());
        }
    }
    let bind_host = state.cfg.listen.split(':').next().unwrap_or("127.0.0.1").to_string();
    if !bind_host.is_empty() && !scfg.allowed_hosts.contains(&bind_host) {
        scfg.allowed_hosts.push(bind_host);
    }

    let mcp_handler = MemTraceMcp::new(state.clone(), None, None);
    let svc = StreamableHttpService::new(move || Ok(mcp_handler.clone()), Arc::new(NeverSessionManager::default()), scfg);

    let mcp_routes = Router::new()
        .route("/mcp", any(mcp_bridge))
        .route("/mcp/mounts/{mprof_id}", any(mcp_bridge))
        .with_state(svc);

    let protected = Router::new()
        .route("/v1/tools/{tool_name}", post(rest_tool))
        .route("/v1/spaces", get(rest_list_spaces).post(rest_create_space))
        .route("/v1/spaces/{space_id}/grants", post(rest_grant_space))
        .route("/v1/spaces/{space_id}/rebalance", post(rest_rebalance_space))
        .route("/v1/context-blocks", get(rest_list_blocks).put(rest_upsert_block))
        .route("/v1/worker/run", post(rest_run_worker))
        .route("/v1/routing/{space_id}", get(rest_routing_info))
        .route("/v1/exports/{name}", get(rest_download_export))
        .merge(crate::console_api::protected_routes(state.clone()))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    let mcp_protected = mcp_routes.layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    let mut root = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_handler))
        .route("/.well-known/oauth-protected-resource", get(prm_handler))
        .route("/.well-known/oauth-protected-resource/{*rest}", get(prm_handler))
        .route("/v1/console/public-config", get(crate::console_api::public_config))
        .merge(mcp_protected)
        .merge(protected);

    if state.cfg.console.enabled {
        root = root.merge(crate::console_ui::routes());
    }

    let mut app = root.with_state(state.clone());
    if let Some(cors) = crate::console_api::build_cors_layer(&state) {
        app = app.layer(cors);
    }
    app
}

fn url_host(url: &str) -> Result<String, ()> {
    let after_scheme = url.split("://").nth(1).ok_or(())?;
    let authority = after_scheme.split('/').next().ok_or(())?;
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest).to_string()
    } else {
        authority.split(':').next().unwrap_or(authority).to_string()
    };
    Ok(host)
}

async fn mcp_bridge(
    State(svc): State<StreamableHttpService<MemTraceMcp, NeverSessionManager>>,
    req: axum::extract::Request,
) -> Response {
    let mut s = svc.clone();
    match s.call(req).await {
        Ok(resp) => {
            let (parts, body) = resp.into_parts();
            Response::from_parts(parts, axum::body::Body::new(body))
        }
        Err(never) => match never {},
    }
}

async fn auth_middleware(State(state): State<Arc<AppState>>, mut req: axum::extract::Request, next: Next) -> Response {
    state.metrics.http_requests.fetch_add(1, Ordering::Relaxed);
    match state.auth.authenticate_headers(req.headers()).await {
        Ok(auth) => {
            req.extensions_mut().insert(auth);
            next.run(req).await
        }
        Err(rej) => {
            let wa = www_authenticate_header(&state.cfg.public_base_url, rej.required_scope.as_deref());
            let mut headers = axum::http::HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(&wa) {
                headers.insert(header::WWW_AUTHENTICATE, v);
            }
            (rej.status, headers, Json(json!({"error": "unauthorized", "message": rej.message}))).into_response()
        }
    }
}

async fn healthz() -> Response {
    (StatusCode::OK, Json(json!({"status": "ok", "service": "memtrace"}))).into_response()
}

async fn readyz(State(state): State<Arc<AppState>>) -> Response {
    let r = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.store.admin_pool).await;
    match r {
        Ok(1) => (StatusCode::OK, Json(json!({"status": "ready"}))).into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"status": "not_ready"}))).into_response(),
    }
}

async fn metrics_handler(State(state): State<Arc<AppState>>) -> Response {
    let body = state.metrics.render_prometheus().await;
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], body).into_response()
}

async fn prm_handler(State(state): State<Arc<AppState>>) -> Response {
    let base = state.cfg.public_base_url.trim_end_matches('/');
    let auth_servers: Vec<String> = match &state.cfg.jwt {
        Some(j) => j.issuer.clone().into_iter().collect(),
        None => vec![base.to_string()],
    };
    let scopes: Vec<&str> = ScopeName::all().iter().map(|s| s.as_str()).collect();
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": auth_servers,
            "bearer_methods_supported": ["header"],
            "scopes_supported": scopes,
            "resource_name": "MemTrace Memory & Context Database",
        })),
    )
        .into_response()
}

pub(crate) fn map_store_error(state: &AppState, e: &StoreError) -> Response {
    let status = if e.is_protocol {
        StatusCode::BAD_REQUEST
    } else {
        match e.code.as_str() {
            "MTX-SCOPE-DENIED" | "MTX-SPACE-FORBIDDEN" | "MTX-POLICY-DENIED" => StatusCode::FORBIDDEN,
            "MTX-NOT-FOUND" => StatusCode::NOT_FOUND,
            "MTX-VERSION-CONFLICT" | "MTX-IDEMPOTENCY-KEY-REUSED" => StatusCode::CONFLICT,
            "MTX-INTERNAL" => StatusCode::INTERNAL_SERVER_ERROR,
            "MTX-DATABASE" if e.retryable => StatusCode::SERVICE_UNAVAILABLE,
            _ => {
                if e.code.contains("CONFLICT") || e.code.contains("POLICY") {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_REQUEST
                }
            }
        }
    };
    let mut headers = axum::http::HeaderMap::new();
    if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
        let wa = www_authenticate_header(&state.cfg.public_base_url, None);
        if let Ok(v) = HeaderValue::from_str(&wa) {
            headers.insert(header::WWW_AUTHENTICATE, v);
        }
    }
    if status == StatusCode::SERVICE_UNAVAILABLE && e.retryable {
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    (
        status,
        headers,
        Json(json!({
            "error": e.code,
            "code": e.code,
            "message": e.message,
            "public_message": e.public_message(),
            "retryable": e.retryable,
            "latest": e.latest,
        })),
    )
        .into_response()
}

pub(crate) fn get_auth_from_extensions(ext: &axum::http::Extensions) -> Option<memtrace_store::AuthContext> {
    ext.get::<memtrace_store::AuthContext>().cloned()
}

async fn read_json_body(req: axum::extract::Request) -> Result<(Option<memtrace_store::AuthContext>, Value), Response> {
    let auth = get_auth_from_extensions(req.extensions());
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid body", "message": e.to_string()}))).into_response())?;
    let v: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|e| {
            (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid json", "message": e.to_string()}))).into_response()
        })?
    };
    Ok((auth, v))
}

async fn rest_tool(State(state): State<Arc<AppState>>, Path(tool_name): Path<String>, req: axum::extract::Request) -> Response {
    let (auth_opt, body) = match read_json_body(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(auth) = auth_opt else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.engine.execute_tool(&auth, &tool_name, &body).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_list_spaces(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.engine.get_allowed_space_ids(&auth).await {
        Ok(ids) => {
            if ids.is_empty() {
                return (StatusCode::OK, Json(json!({"spaces": []}))).into_response();
            }
            let rows = sqlx::query(
                "SELECT space_id, tenant_id, owner_principal_id, space_kind, placement_shard_group, write_epoch, region_epoch, acl_epoch,
                        change_seq, default_branch_id, ontology_version, policy_version, policy_config, last_commit_at, created_at
                 FROM spaces WHERE tenant_id=$1 AND space_id = ANY($2::uuid[]) ORDER BY created_at ASC",
            )
            .bind(auth.tenant_id)
            .bind(&ids)
            .fetch_all(&state.store.admin_pool)
            .await;
            match rows {
                Ok(rows) => {
                    let spaces: Vec<Value> = rows
                        .iter()
                        .map(|r| {
                            let last_commit_at: Option<chrono::DateTime<chrono::Utc>> = r.get("last_commit_at");
                            let created_at: chrono::DateTime<chrono::Utc> = r.get("created_at");
                            json!({
                                "space_id": r.get::<uuid::Uuid, _>("space_id"),
                                "tenant_id": r.get::<uuid::Uuid, _>("tenant_id"),
                                "owner_principal_id": r.get::<String, _>("owner_principal_id"),
                                "space_kind": r.get::<String, _>("space_kind"),
                                "placement_shard_group": r.get::<i32, _>("placement_shard_group"),
                                "write_epoch": r.get::<i64, _>("write_epoch"),
                                "region_epoch": r.get::<i64, _>("region_epoch"),
                                "acl_epoch": r.get::<i64, _>("acl_epoch"),
                                "change_seq": r.get::<i64, _>("change_seq"),
                                "default_branch_id": r.get::<Option<uuid::Uuid>, _>("default_branch_id"),
                                "ontology_version": r.get::<String, _>("ontology_version"),
                                "policy_version": r.get::<String, _>("policy_version"),
                                "policy_config": r.get::<Value, _>("policy_config"),
                                "last_commit_at": last_commit_at.map(|t| t.to_rfc3339()),
                                "created_at": created_at.to_rfc3339(),
                            })
                        })
                        .collect();
                    (StatusCode::OK, Json(json!({"spaces": spaces}))).into_response()
                }
                Err(e) => map_store_error(&state, &memtrace_store::StoreError::from(e)),
            }
        }
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_create_space(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let (auth_opt, body) = match read_json_body(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(auth) = auth_opt else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let kind = body.get("space_kind").and_then(Value::as_str).unwrap_or("agent_experience");
    let policy = body.get("policy_config").cloned().unwrap_or_else(|| json!({}));
    match state.engine.create_space(&auth, kind, &policy).await {
        Ok(v) => {
            if let Some(grants) = body.get("grant_principals").and_then(Value::as_array) {
                for g in grants {
                    let Some(p) = g.get("principal").and_then(Value::as_str) else { continue };
                    let scopes: Vec<ScopeName> = g.get("scopes").and_then(Value::as_array)
                        .into_iter().flatten().filter_map(Value::as_str)
                        .filter_map(|s| s.parse::<ScopeName>().ok()).collect();
                    let sid = Uuid::parse_str(v["space_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                    if let Err(e) = state.engine.grant_space_scope(&auth, sid, p, &scopes).await {
                        return map_store_error(&state, &e);
                    }
                }
            }
            (StatusCode::CREATED, Json(v)).into_response()
        }
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_rebalance_space(State(state): State<Arc<AppState>>, Path(space_id): Path<Uuid>, req: axum::extract::Request) -> Response {
    let (auth_opt, body) = match read_json_body(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(auth) = auth_opt else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target_gid = match body.get("target_shard_group_id").and_then(Value::as_i64) {
        Some(n) if n >= i32::MIN as i64 && n <= i32::MAX as i64 => n as i32,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"error": "target_shard_group_id integer required"}))).into_response(),
    };
    match state.engine.rebalance_space(&auth, space_id, target_gid).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_grant_space(State(state): State<Arc<AppState>>, Path(space_id): Path<Uuid>, req: axum::extract::Request) -> Response {
    let (auth_opt, body) = match read_json_body(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(auth) = auth_opt else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let principal = body.get("principal").and_then(Value::as_str).unwrap_or("");
    let scopes: Vec<ScopeName> = body.get("scopes").and_then(Value::as_array)
        .into_iter().flatten().filter_map(Value::as_str)
        .filter_map(|s| s.parse::<ScopeName>().ok()).collect();
    if principal.is_empty() || scopes.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "principal and scopes required"}))).into_response();
    }
    match state.engine.grant_space_scope(&auth, space_id, principal, &scopes).await {
        Ok(()) => (StatusCode::OK, Json(json!({"granted": true}))).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_list_blocks(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let sid: Option<Uuid> = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("space_id=")))
        .and_then(|s| Uuid::parse_str(s).ok());
    let Some(sid) = sid else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "space_id query param required"}))).into_response();
    };
    match state.engine.list_context_blocks(&auth, sid).await {
        Ok(blocks) => (StatusCode::OK, Json(json!({"blocks": blocks}))).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_upsert_block(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let (auth_opt, body) = match read_json_body(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(auth) = auth_opt else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(sid) = body.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "space_id required"}))).into_response();
    };
    let block_id = body.get("block_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
    let scope = body.get("scope").and_then(Value::as_str).unwrap_or("space");
    let session_id = body.get("session_id").and_then(Value::as_str).map(str::to_string);
    let label = body.get("label").and_then(Value::as_str).unwrap_or("notes");
    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    let token_limit = body.get("token_limit").and_then(Value::as_i64).unwrap_or(2000);
    let pinned = body.get("pinned").and_then(Value::as_bool).unwrap_or(false);
    let write_policy = body.get("write_policy").and_then(Value::as_str).unwrap_or("agents_with_grant");
    let expected_version = body.get("expected_version").and_then(Value::as_i64);
    match state
        .engine
        .upsert_context_block(&auth, sid, block_id, scope, session_id, label, content, token_limit, pinned, write_policy, expected_version)
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_run_worker(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !auth.has_scope(ScopeName::Admin) && !auth.has_scope(ScopeName::Policy) {
        return map_store_error(&state, &StoreError::scope_denied("worker run requires memory:admin or memory:policy"));
    }
    match state.engine.process_jobs_once("rest-worker", 128).await {
        Ok(n) => {
            state.metrics.worker_jobs_done.fetch_add(n as u64, Ordering::Relaxed);
            (StatusCode::OK, Json(json!({"processed": n}))).into_response()
        }
        Err(e) => map_store_error(&state, &e),
    }
}

async fn rest_download_export(State(state): State<Arc<AppState>>, Path(name): Path<String>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(e) = auth.require_scope(ScopeName::Export) {
        return map_store_error(&state, &e);
    }
    let valid_chars = name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid_chars || name.contains("..") || name.len() > 128 || !(name.ends_with(".mtrace") || name.ends_with(".tar") || name.ends_with(".zst")) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid export file name"}))).into_response();
    }
    if let Ok(Some(bytes)) = state.transfer.read_export_bytes_for_tenant(auth.tenant_id, &name).await {
        let ct = if name.ends_with(".zst") { "application/zstd" } else { "application/x-tar" };
        return ([(header::CONTENT_TYPE, ct)], bytes).into_response();
    }
    let path = state.cfg.data_dir.join("blobs").join("exports").join(&name);
    let path = if path.exists() { path } else { state.cfg.data_dir.join("exports").join(&name) };
    match std::fs::read(&path) {
        Ok(bytes) => {
            let ct = if name.ends_with(".zst") { "application/zstd" } else { "application/x-tar" };
            ([(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, Json(json!({"error": "export not found"}))).into_response(),
    }
}

async fn rest_routing_info(State(state): State<Arc<AppState>>, Path(space_id): Path<Uuid>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(e) = state.engine.ensure_space_access(&auth, space_id, ScopeName::Read).await {
        return map_store_error(&state, &e);
    }
    let cons = req.uri().query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("consistency="))).unwrap_or("session_causal");
    match state.store.resolve_space_routing(space_id, cons).await {
        Ok(info) => (StatusCode::OK, Json(json!(info))).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

pub fn spawn_background_worker(state: Arc<AppState>, ct: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(state.cfg.worker_poll_ms.max(50)));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let cleanup_every_ticks = (60_000 / state.cfg.worker_poll_ms.max(50)).max(1);
        let mut tick_no: u64 = 0;
        loop {
            tokio::select! {
                _ = ct.cancelled() => break,
                _ = interval.tick() => {
                    let wid_base = format!("worker-{}", Uuid::now_v7().simple());
                    match state.store.list_all_shard_admin_pools().await {
                        Ok(pools) => {
                            for (label, pool) in pools {
                                let wid = format!("{wid_base}@{label}");
                                match state.engine.process_jobs_once_on_pool(&pool, &wid, 32).await {
                                    Ok(n) => {
                                        if n > 0 {
                                            state.metrics.worker_jobs_done.fetch_add(n as u64, Ordering::Relaxed);
                                        }
                                    }
                                    Err(e) => {
                                        state.metrics.worker_errors.fetch_add(1, Ordering::Relaxed);
                                        tracing::warn!(pool = %label, code = %e.code, msg = %e.message, "background job processing error on shard pool");
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            state.metrics.worker_errors.fetch_add(1, Ordering::Relaxed);
                            tracing::warn!(code = %e.code, msg = %e.message, "failed to enumerate shard pools for background jobs");
                        }
                    }
                    if tick_no.is_multiple_of(cleanup_every_ticks) {
                        let removed = memtrace_mtrace::s3_store::delete_expired_transfer_objects(state.store.clone()).await;
                        if removed > 0 {
                            tracing::debug!(count = removed, "deleted expired transfer objects from shared storage");
                        }
                        match state.engine.enqueue_periodic_consolidation().await {
                            Ok(n) if n > 0 => tracing::info!(enqueued = n, "enqueued periodic consolidation jobs"),
                            Ok(_) => {}
                            Err(e) => tracing::warn!(code = %e.code, msg = %e.message, "periodic consolidation enqueue failed"),
                        }
                        match state.engine.enqueue_profile_reembed_jobs().await {
                            Ok(n) if n > 0 => tracing::info!(enqueued = n, "enqueued profile reembed jobs"),
                            Ok(_) => {}
                            Err(e) => tracing::warn!(code = %e.code, msg = %e.message, "profile reembed enqueue failed"),
                        }
                        if let Err(e) = state.store.ensure_shard_databases_migrated().await {
                            tracing::warn!(code = %e.code, msg = %e.message, "periodic shard migration check failed");
                        }
                        match state.engine.cleanup_orphan_partial_hnsw_indexes().await {
                            Ok(removed) if !removed.is_empty() => {
                                tracing::info!(count = removed.len(), "reclaimed orphan partial HNSW indexes");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(code = %e.code, msg = %e.message, "orphan partial HNSW cleanup failed");
                            }
                        }
                    }
                    tick_no = tick_no.wrapping_add(1);
                }
            }
        }
    })
}

pub async fn serve_listener(state: Arc<AppState>, listener: tokio::net::TcpListener, ct: CancellationToken) -> anyhow::Result<()> {
    let app = build_router(state.clone());
    let mut worker_handle = None;
    if state.cfg.enable_worker {
        worker_handle = Some(spawn_background_worker(state.clone(), ct.clone()));
    }
    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async move { ct.cancelled().await })
        .await;
    if let Some(h) = worker_handle {
        h.abort();
    }
    res.map_err(|e| anyhow::anyhow!(e))
}

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::{AllowOrigin, CorsLayer};
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_store::console::{
    AssertionListParams, ConflictSetListParams, EpisodeListParams, JobListParams, ProcedureListParams, ProposalListParams, SummaryParams,
};

use crate::app::AppState;
use crate::http::{get_auth_from_extensions, map_store_error};

#[derive(Debug, Default, Deserialize)]
pub struct AssertionDetailQuery {
    pub branch_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct EmptyQuery {}

pub fn protected_routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route("/v1/console/meta", get(console_meta))
        .route("/v1/spaces/{space_id}/episodes", get(list_episodes))
        .route("/v1/spaces/{space_id}/episodes/{episode_id}", get(get_episode))
        .route("/v1/spaces/{space_id}/assertions", get(list_assertions))
        .route("/v1/spaces/{space_id}/assertions/{assertion_id}", get(get_assertion))
        .route("/v1/spaces/{space_id}/procedures", get(list_procedures))
        .route("/v1/spaces/{space_id}/procedures/{procedure_id}", get(get_procedure))
        .route("/v1/spaces/{space_id}/branches", get(list_branches))
        .route("/v1/spaces/{space_id}/summary", get(space_summary))
        .route("/v1/spaces/{space_id}/proposals", get(list_proposals))
        .route("/v1/spaces/{space_id}/proposals/{proposal_id}", get(get_proposal))
        .route("/v1/spaces/{space_id}/conflict-sets", get(list_conflict_sets))
        .route("/v1/spaces/{space_id}/conflict-sets/{conflict_id}", get(get_conflict_set))
        .route("/v1/spaces/{space_id}/jobs", get(list_jobs))
}

pub fn build_cors_layer(state: &AppState) -> Option<CorsLayer> {
    if state.cfg.console.cors_allowed_origins.is_empty() {
        return None;
    }
    let origins: Vec<HeaderValue> = state
        .cfg
        .console
        .cors_allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o).ok())
        .collect();
    if origins.is_empty() {
        return None;
    }
    Some(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::HeaderName::from_static("x-memtrace-client")])
            .allow_credentials(false)
            .max_age(std::time::Duration::from_secs(600)),
    )
}

pub async fn public_config(State(state): State<Arc<AppState>>) -> Response {
    let oidc = match (&state.cfg.console.oidc_public_client_id, state.cfg.jwt.as_ref().and_then(|j| j.issuer.as_deref())) {
        (Some(cid), Some(issuer)) => json!({
            "enabled": true,
            "issuer": issuer,
            "client_id": cid,
            "scopes": state.cfg.console.oidc_scopes,
        }),
        _ => serde_json::Value::Null,
    };
    let body = json!({
        "console_enabled": state.cfg.console.enabled,
        "token_login_enabled": true,
        "oidc": oidc,
    });
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (StatusCode::OK, headers, Json(body)).into_response()
}

async fn console_meta(State(state): State<Arc<AppState>>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut token_scopes: Vec<&str> = ScopeName::all().iter().filter(|s| auth.has_scope(**s)).map(|s| s.as_str()).collect();
    token_scopes.sort();
    let all_scopes: Vec<&str> = ScopeName::all().iter().map(|s| s.as_str()).collect();
    let base = state.cfg.public_base_url.trim_end_matches('/');
    let transfer_enabled = state.engine.transfer_handler.read().ok().map(|g| g.is_some()).unwrap_or(false);
    let oidc_public_client_id = state.cfg.console.oidc_public_client_id.clone();
    let oidc_scopes = state.cfg.console.oidc_scopes.clone();
    let issuer = state.cfg.jwt.as_ref().and_then(|j| j.issuer.clone());

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "server_version": env!("CARGO_PKG_VERSION"),
            "api_contract_version": 1,
            "ui": {
                "enabled": state.cfg.console.enabled,
                "build_version": env!("CARGO_PKG_VERSION"),
                "min_api_contract_version": 1,
                "bundle_present": crate::console_ui::CONSOLE_BUNDLE_PRESENT,
            },
            "auth": {
                "principal_id": auth.principal_id,
                "agent_id": auth.agent_id,
                "tenant_id": auth.tenant_id,
                "token_scopes": token_scopes,
                "all_scopes": all_scopes,
                "persona_transfer_authorized": auth.persona_transfer_authorized,
                "is_local_owner_token": auth.principal_id == "local:owner",
                "oidc": match (oidc_public_client_id, issuer) {
                    (Some(cid), Some(iss)) => json!({"enabled": true, "issuer": iss, "client_id": cid, "scopes": oidc_scopes}),
                    _ => serde_json::Value::Null,
                }
            },
            "features": {
                "transfer_enabled": transfer_enabled,
                "jwt_enabled": state.cfg.jwt.is_some(),
                "background_worker_enabled": state.cfg.enable_worker,
                "mcp_apps_enabled": false,
            },
            "limits": {
                "default_page_size": 50,
                "max_page_size": 200,
                "tool_input_max_bytes": 64 * 1024 * 1024,
            },
            "endpoints": {
                "mcp_url": format!("{base}/mcp"),
                "public_base_url": base,
            }
        })),
    )
        .into_response()
}

macro_rules! rest_handler_list {
    ($name:ident, $params_ty:ty, $method:ident) => {
        async fn $name(
            State(state): State<Arc<AppState>>,
            Path(space_id): Path<Uuid>,
            Query(params): Query<$params_ty>,
            req: axum::extract::Request,
        ) -> Response {
            let Some(auth) = get_auth_from_extensions(req.extensions()) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            match state.engine.$method(&auth, space_id, &params).await {
                Ok(v) => (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
                Err(e) => map_store_error(&state, &e),
            }
        }
    };
}

rest_handler_list!(list_episodes, EpisodeListParams, console_list_episodes);
rest_handler_list!(list_assertions, AssertionListParams, console_list_assertions);
rest_handler_list!(list_procedures, ProcedureListParams, console_list_procedures);
rest_handler_list!(space_summary, SummaryParams, console_space_summary);
rest_handler_list!(list_proposals, ProposalListParams, console_list_proposals);
rest_handler_list!(list_conflict_sets, ConflictSetListParams, console_list_conflict_sets);
rest_handler_list!(list_jobs, JobListParams, console_list_jobs);

macro_rules! rest_handler_item {
    ($name:ident, $method:ident) => {
        async fn $name(
            State(state): State<Arc<AppState>>,
            Path((space_id, item_id)): Path<(Uuid, Uuid)>,
            req: axum::extract::Request,
        ) -> Response {
            let Some(auth) = get_auth_from_extensions(req.extensions()) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            match state.engine.$method(&auth, space_id, item_id).await {
                Ok(v) => (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
                Err(e) => map_store_error(&state, &e),
            }
        }
    };
}

rest_handler_item!(get_episode, console_get_episode);
rest_handler_item!(get_procedure, console_get_procedure);
rest_handler_item!(get_proposal, console_get_proposal);
rest_handler_item!(get_conflict_set, console_get_conflict_set);

async fn get_assertion(
    State(state): State<Arc<AppState>>,
    Path((space_id, assertion_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<AssertionDetailQuery>,
    req: axum::extract::Request,
) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.engine.console_get_assertion(&auth, space_id, assertion_id, q.branch_id.as_deref()).await {
        Ok(v) => (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

async fn list_branches(State(state): State<Arc<AppState>>, Path(space_id): Path<Uuid>, req: axum::extract::Request) -> Response {
    let Some(auth) = get_auth_from_extensions(req.extensions()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.engine.console_list_branches(&auth, space_id).await {
        Ok(v) => (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
        Err(e) => map_store_error(&state, &e),
    }
}

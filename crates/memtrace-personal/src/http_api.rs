use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::json;
use tower::Service;

use crate::auth::PersonalAuth;
use crate::auth_session::{is_host_allowed, is_origin_allowed, SessionStore, LOCAL_HEADER};
use crate::engine::PersonalEngine;
use crate::mcp::PersonalMcp;
use crate::papi;
use crate::papi_mp3;

type McpSvc = StreamableHttpService<PersonalMcp, NeverSessionManager>;

const CSP_HEADER: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

pub struct PersonalAsset {
    pub path: &'static str,
    pub mime: &'static str,
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/personal_assets.rs"));

pub fn personal_bundle_present() -> bool {
    PERSONAL_BUNDLE_PRESENT
}

#[derive(Clone)]
pub struct HttpState {
    pub engine: Arc<PersonalEngine>,
    pub auth: PersonalAuth,
    pub bearer_token: String,
    pub sessions: Arc<SessionStore>,
    pub port: u16,
}

pub fn build_personal_router(
    engine: Arc<PersonalEngine>,
    auth: PersonalAuth,
    bearer_token: String,
    sessions: Arc<SessionStore>,
    port: u16,
) -> Router {
    let mut scfg = StreamableHttpServerConfig::default();
    scfg.legacy_session_mode = false;
    scfg.json_response = true;
    scfg.stateless_protocol_metadata_required = false;
    for h in ["127.0.0.1", "localhost"] {
        if !scfg.allowed_hosts.iter().any(|x| x == h) {
            scfg.allowed_hosts.push(h.to_string());
        }
    }

    let mcp_handler = PersonalMcp::new(engine.clone(), auth.clone());
    let svc = StreamableHttpService::new(move || Ok(mcp_handler.clone()), Arc::new(NeverSessionManager::default()), scfg);
    let mcp_routes = Router::new().route("/mcp", any(mcp_bridge)).with_state(svc);

    let st = HttpState { engine, auth, bearer_token, sessions, port };

    let papi_routes = Router::new()
        .route("/papi/auth/pair", post(papi::auth_pair))
        .route("/papi/auth/session", get(papi::auth_session))
        .route("/papi/auth/invite", post(papi::auth_invite))
        .route("/papi/status", get(papi::status_handler))
        .route("/papi/timeline", get(papi::timeline_handler))
        .route("/papi/remember", post(papi::remember_handler))
        .route("/papi/search", post(papi::search_handler))
        .route("/papi/lab/probe", post(papi::probe_handler))
        .route("/papi/items/correct", post(papi::correct_handler))
        .route("/papi/items/erase", post(papi::erase_handler))
        .route("/papi/items/{kind}/{id}", get(papi::item_detail_handler))
        .route("/papi/suggestions", get(papi::suggestions_handler))
        .route("/papi/suggestions/decide", post(papi::suggestion_decide_handler))
        .route("/papi/settings", get(papi::settings_get_handler).post(papi::settings_post_handler))
        .route("/papi/embeddings", get(papi::embeddings_info_handler))
        .route("/papi/embeddings/probe", post(papi::embeddings_probe_handler))
        .route("/papi/embeddings/rebuild", post(papi::embeddings_rebuild_handler))
        .route("/papi/doctor", post(papi::doctor_handler))
        .route("/papi/mcp-config", get(papi_mp3::mcp_config_get_handler))
        .route("/papi/mcp-config/apply", post(papi_mp3::mcp_config_apply_handler))
        .route("/papi/mcp-config/self-check", post(papi_mp3::mcp_config_self_check_handler))
        .route("/papi/spaces", get(papi_mp3::spaces_list_handler))
        .route("/papi/backups", get(papi_mp3::backups_list_handler).post(papi_mp3::backups_create_handler))
        .route("/papi/backups/restore-check", post(papi_mp3::backups_restore_check_handler))
        .route("/papi/backups/download", get(papi_mp3::backups_download_handler))
        .route("/papi/export/markdown", post(papi_mp3::markdown_export_handler))
        .route("/papi/exports/download", get(papi_mp3::exports_download_handler))
        .route("/papi/transfer/signing-key", get(papi_mp3::signing_key_handler))
        .route("/papi/transfer/trusted-signers", get(papi_mp3::trusted_signers_get_handler).post(papi_mp3::trusted_signers_post_handler))
        .route("/papi/transfer/export", post(papi_mp3::transfer_export_handler))
        .route("/papi/transfer/reembed-progress", get(papi_mp3::reembed_progress_handler))
        .route("/papi/transfer/import/execute", post(papi_mp3::transfer_import_execute_handler))
        .route(
            "/papi/transfer/import/plan",
            post(papi_mp3::transfer_import_plan_handler).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .with_state(st.clone());

    Router::new()
        .route("/healthz", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/readyz", get(|| async { Json(json!({"status": "ready"})) }))
        .merge(mcp_routes)
        .merge(papi_routes)
        .route("/", get(serve_index))
        .route("/{*path}", get(serve_static))
        .layer(middleware::from_fn_with_state(st, security_mw))
}

fn reject(status: StatusCode, code: &str, msg: &str) -> Response {
    (status, Json(json!({"error": msg, "code": code}))).into_response()
}

async fn security_mw(State(st): State<HttpState>, req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let is_api_like = path.starts_with("/papi/") || path == "/mcp";

    let host_hdr = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let sec_fetch_site = req.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok()).unwrap_or("");

    let early: Option<Response> = if !is_host_allowed(host_hdr, st.port) {
        Some(reject(StatusCode::FORBIDDEN, "MTX-HOST-FORBIDDEN", "Host header is not an allowed local loopback authority"))
    } else if path == "/healthz" || path == "/readyz" {
        None
    } else if path == "/papi/auth/pair" {
        if req.method() != Method::POST {
            Some(reject(StatusCode::METHOD_NOT_ALLOWED, "MTX-METHOD", "pair endpoint requires POST"))
        } else if !is_origin_allowed(origin, st.port) || sec_fetch_site == "cross-site" {
            Some(reject(StatusCode::FORBIDDEN, "MTX-ORIGIN-FORBIDDEN", "cross-origin pairing rejected"))
        } else {
            None
        }
    } else if path == "/papi/auth/session" {
        if !is_origin_allowed(origin, st.port) || sec_fetch_site == "cross-site" {
            Some(reject(StatusCode::FORBIDDEN, "MTX-ORIGIN-FORBIDDEN", "cross-origin session probe rejected"))
        } else {
            None
        }
    } else if path == "/papi/auth/invite" {
        if req.method() != Method::POST {
            Some(reject(StatusCode::METHOD_NOT_ALLOWED, "MTX-METHOD", "invite endpoint requires POST"))
        } else if !is_origin_allowed(origin, st.port) || sec_fetch_site == "cross-site" {
            Some(reject(StatusCode::FORBIDDEN, "MTX-ORIGIN-FORBIDDEN", "cross-site invite request rejected"))
        } else if req.headers().get(LOCAL_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
            Some(reject(StatusCode::FORBIDDEN, "MTX-CSRF-HEADER", format!("missing required {LOCAL_HEADER}: 1 header").as_str()))
        } else {
            let cookie = req.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("");
            let sess_ok = SessionStore::extract_session_from_cookie_header(cookie)
                .map(|tok| st.sessions.validate_session(&tok))
                .unwrap_or(false);
            let hdr = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
            let bearer_ok = !st.bearer_token.is_empty() && hdr == format!("Bearer {}", st.bearer_token);
            if sess_ok || bearer_ok {
                None
            } else {
                Some(reject(StatusCode::UNAUTHORIZED, "MTX-UNAUTHENTICATED", "valid local session cookie or local bearer token required"))
            }
        }
    } else if path.starts_with("/papi/") {
        if !is_origin_allowed(origin, st.port) || sec_fetch_site == "cross-site" {
            Some(reject(StatusCode::FORBIDDEN, "MTX-ORIGIN-FORBIDDEN", "cross-site API request rejected"))
        } else if req.headers().get(LOCAL_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
            Some(reject(StatusCode::FORBIDDEN, "MTX-CSRF-HEADER", format!("missing required {LOCAL_HEADER}: 1 header").as_str()))
        } else {
            let cookie = req.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("");
            let valid = SessionStore::extract_session_from_cookie_header(cookie)
                .map(|tok| st.sessions.validate_session(&tok))
                .unwrap_or(false);
            if !valid {
                Some(reject(StatusCode::UNAUTHORIZED, "MTX-UNAUTHENTICATED", "valid local session cookie required"))
            } else if st.engine.db().read_only && !req.method().is_safe() && !matches!(path.as_str(), "/papi/lab/probe" | "/papi/doctor" | "/papi/search" | "/papi/mcp-config/self-check") {
                Some(reject(StatusCode::FORBIDDEN, "MTX-SCOPE-DENIED", "server is running in read-only mode"))
            } else {
                None
            }
        }
    } else if path == "/mcp" || path.starts_with("/mcp/") {
        let bearer_ok = if st.bearer_token.is_empty() {
            false
        } else {
            let hdr = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
            hdr == format!("Bearer {}", st.bearer_token)
        };
        if bearer_ok {
            None
        } else {
            let cookie = req.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("");
            let sess_ok = SessionStore::extract_session_from_cookie_header(cookie)
                .map(|tok| st.sessions.validate_session(&tok))
                .unwrap_or(false)
                && req.headers().get(LOCAL_HEADER).and_then(|v| v.to_str().ok()) == Some("1")
                && is_origin_allowed(origin, st.port)
                && sec_fetch_site != "cross-site";
            if sess_ok {
                None
            } else {
                let mut r = reject(StatusCode::UNAUTHORIZED, "MTX-UNAUTHORIZED", "bearer token or paired local session required");
                r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"memtrace-personal\""));
                Some(r)
            }
        }
    } else {
        None
    };

    let mut resp = match early {
        Some(r) => r,
        None => next.run(req).await,
    };

    let headers = resp.headers_mut();
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if is_api_like {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|ct| ct.starts_with("text/html")).unwrap_or(false) {
        headers.insert("content-security-policy", HeaderValue::from_static(CSP_HEADER));
    }
    resp
}

async fn mcp_bridge(State(svc): State<McpSvc>, req: axum::extract::Request) -> Response {
    let mut s = svc.clone();
    match s.call(req).await {
        Ok(resp) => {
            let (parts, body) = resp.into_parts();
            Response::from_parts(parts, axum::body::Body::new(body))
        }
        Err(never) => match never {},
    }
}

fn asset_response(asset: &PersonalAsset, immutable: bool) -> Response {
    let mut resp = (StatusCode::OK, [(header::CACHE_CONTROL, if immutable { "public, max-age=3600" } else { "no-cache" })], asset.bytes).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(asset.mime));
    resp
}

async fn serve_index() -> Response {
    if let Some(asset) = PERSONAL_ASSETS.iter().find(|a| a.path == "index.html") {
        return asset_response(asset, false);
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "MemTrace Personal server is running, but the web UI bundle (web/personal/dist) is not embedded in this build. Run `npm run build` inside web/personal and rebuild memtrace-personal to enable the browser UI.\n",
    )
        .into_response()
}

async fn serve_static(axum::extract::Path(rel_path): axum::extract::Path<String>) -> Response {
    let clean = rel_path.trim_start_matches('/');
    if clean.starts_with("papi") || clean.starts_with("mcp") {
        return reject(StatusCode::NOT_FOUND, "MTX-NOT-FOUND", "endpoint not found");
    }
    if let Some(asset) = PERSONAL_ASSETS.iter().find(|a| a.path == clean) {
        let immutable = clean.starts_with("assets/");
        return asset_response(asset, immutable);
    }
    if clean.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_index().await
}

pub async fn serve_on_listener<F>(
    engine: Arc<PersonalEngine>,
    auth: PersonalAuth,
    listener: tokio::net::TcpListener,
    bearer_token: String,
    sessions: Arc<SessionStore>,
    shutdown: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let local_addr: SocketAddr = listener.local_addr()?;
    if !local_addr.ip().is_loopback() {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "MemTrace Personal only binds loopback addresses"));
    }
    let port = local_addr.port();
    let app = build_personal_router(engine, auth, bearer_token, sessions, port);
    axum::serve(listener, app).with_graceful_shutdown(shutdown).await
}

pub fn generate_local_token() -> String {
    format!("mtpt_{}", uuid::Uuid::now_v7().simple())
}

pub fn read_or_create_token_file(paths: &crate::db::DbPaths) -> std::io::Result<String> {
    std::fs::create_dir_all(&paths.root)?;
    let p = paths.root.join("server_token");
    if let Ok(s) = std::fs::read_to_string(&p) {
        let t = s.trim().to_string();
        if t.len() >= 24 {
            return Ok(t);
        }
    }
    let t = generate_local_token();
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, &t)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &p)?;
    Ok(t)
}

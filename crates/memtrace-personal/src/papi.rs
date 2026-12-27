use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth_session::SessionStore;
use crate::error::PersonalError;
use crate::http_api::HttpState;

fn err_response(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": msg.into(), "code": code}))).into_response()
}

pub fn personal_err_response(e: PersonalError) -> Response {
    if e.is_protocol {
        err_response(StatusCode::BAD_REQUEST, &e.code, e.message)
    } else if e.code == "MTX-SCOPE-DENIED" {
        err_response(StatusCode::FORBIDDEN, &e.code, e.public_message())
    } else if e.code == "MTX-NOT-FOUND" {
        err_response(StatusCode::NOT_FOUND, &e.code, e.message)
    } else {
        err_response(StatusCode::BAD_REQUEST, &e.code, e.public_message())
    }
}

#[derive(Debug, Deserialize)]
pub struct PairRequest {
    pub ticket: String,
}

pub async fn auth_pair(State(st): State<HttpState>, Json(body): Json<PairRequest>) -> Response {
    if st.sessions.is_locked() {
        return err_response(StatusCode::TOO_MANY_REQUESTS, "MTX-PAIR-LOCKED", "too many failed attempts; please retry in a minute");
    }
    match st.sessions.exchange_ticket(&body.ticket) {
        Ok(token) => {
            let cookie_val = SessionStore::cookie_for_token(&token);
            let mut resp = Json(json!({"ok": true})).into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(msg) => err_response(StatusCode::UNAUTHORIZED, "MTX-PAIR-INVALID", msg),
    }
}

pub async fn auth_session(State(st): State<HttpState>, req: axum::extract::Request) -> Response {
    let cookie = req.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let authed = SessionStore::extract_session_from_cookie_header(cookie)
        .map(|tok| st.sessions.validate_session(&tok))
        .unwrap_or(false);
    Json(json!({
        "authenticated": authed,
        "read_only": st.engine.db().read_only,
        "default_space_id": st.engine.default_space_id().to_string(),
        "bundle_present": crate::http_api::personal_bundle_present(),
    })).into_response()
}

pub async fn auth_invite(State(st): State<HttpState>) -> Response {
    let ticket = st.sessions.mint_ticket();
    let url = format!("http://127.0.0.1:{}/#t={}", st.port, ticket);
    Json(json!({"url": url, "expires_in_secs": 600})).into_response()
}

pub async fn status_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_status().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    pub kind: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
    pub space_id: Option<String>,
}

pub async fn timeline_handler(State(st): State<HttpState>, Query(q): Query<TimelineQuery>) -> Response {
    let sid_opt = match q.space_id.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => match uuid::Uuid::parse_str(s) {
            Ok(u) => Some(u.to_string()),
            Err(_) => return personal_err_response(PersonalError::invalid_params("space_id must be a UUID")),
        },
        None => None,
    };
    match st.engine.papi_timeline(q.kind, q.cursor, q.limit.unwrap_or(30), sid_opt).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn remember_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.execute_tool(&st.auth, "memtrace_remember", &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn search_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.papi_search(&st.auth, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn probe_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.papi_probe(&st.auth, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn item_detail_handler(State(st): State<HttpState>, Path((kind, id)): Path<(String, String)>) -> Response {
    match st.engine.papi_item_detail(&kind, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct CorrectRequest {
    pub target_kind: String,
    pub item_id: Option<String>,
    pub mode: String,
    pub reason: String,
    pub content: Option<String>,
    pub object_value: Option<Value>,
}

pub async fn correct_handler(State(st): State<HttpState>, Json(req): Json<CorrectRequest>) -> Response {
    let mut input = json!({
        "target_kind": req.target_kind,
        "mode": req.mode,
        "reason": req.reason,
    });
    if let Some(iid) = req.item_id {
        input["item_id"] = json!(iid);
    }
    if let Some(c) = req.content {
        input["replacement"] = json!({"content": c});
    } else if let Some(ov) = req.object_value {
        input["replacement"] = json!({"object_value": ov});
    }
    match st.engine.execute_tool(&st.auth, "memtrace_correct", &input).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct EraseRequest {
    pub item_kind: String,
    pub item_id: String,
    pub reason: String,
    pub confirm: bool,
}

pub async fn erase_handler(State(st): State<HttpState>, Json(req): Json<EraseRequest>) -> Response {
    if !req.confirm || req.reason.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "MTX-CONFIRM-REQUIRED", "erase requires confirm=true and a non-empty reason");
    }
    let Ok(id_u) = uuid::Uuid::parse_str(&req.item_id) else {
        return err_response(StatusCode::BAD_REQUEST, "MTX-INVALID-PARAMS", "item_id must be uuid");
    };
    let sid = st.engine.default_space_id();
    if req.item_kind == "episode" || req.item_kind == "episodic" {
        match st.engine.erase_episode(&st.auth, sid, id_u, &req.reason).await {
            Ok(v) => {
                let mut o = json!({"status": "applied"});
                if let Some(c) = v.get("commit_id") {
                    o["commit_id"] = c.clone();
                }
                Json(o).into_response()
            }
            Err(e) => personal_err_response(e),
        }
    } else {
        let input = json!({
            "target_kind": "assertion", "mode": "invalidate", "item_id": req.item_id, "reason": req.reason,
        });
        match st.engine.execute_tool(&st.auth, "memtrace_correct", &input).await {
            Ok(v) => Json(v).into_response(),
            Err(e) => personal_err_response(e),
        }
    }
}

pub async fn suggestions_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_suggestions().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn suggestion_decide_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.papi_decide_suggestion(&st.auth, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn settings_get_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_get_settings().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn settings_post_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.papi_update_settings(&body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn embeddings_info_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_embeddings_info().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn embeddings_probe_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_probe_local_models().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn embeddings_rebuild_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    match st.engine.papi_rebuild_embeddings(&st.auth, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

pub async fn doctor_handler(State(st): State<HttpState>) -> Response {
    match st.engine.papi_doctor_checks().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => personal_err_response(e),
    }
}

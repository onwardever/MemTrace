use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;

use crate::app::AppState;

pub struct ConsoleAsset {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub gz: Option<&'static [u8]>,
}

include!(concat!(env!("OUT_DIR"), "/console_assets.rs"));

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/console", get(console_redirect))
        .route("/console/", get(console_root))
        .route("/console/{*path}", get(console_path))
}

async fn console_redirect(State(state): State<Arc<AppState>>) -> Response {
    let mut resp = Response::new(axum::body::Body::empty());
    *resp.status_mut() = StatusCode::FOUND;
    resp.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/console/"));
    apply_console_headers(&mut resp, "index.html", true, &state);
    if let Some(h) = resp.headers_mut().get_mut(header::CACHE_CONTROL) {
        *h = HeaderValue::from_static("no-cache");
    }
    resp
}

async fn console_root(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_console(&state, "", &headers).await
}

async fn console_path(State(state): State<Arc<AppState>>, Path(path): Path<String>, headers: HeaderMap) -> Response {
    serve_console(&state, &path, &headers).await
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn is_valid_rel_path(rel: &str) -> bool {
    if rel.contains('\\') || rel.contains('\0') || rel.chars().any(char::is_control) {
        return false;
    }
    !rel.split('/').any(|seg| seg == "..")
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').any(|part| part.trim().eq_ignore_ascii_case("gzip") || part.trim().starts_with("gzip;")))
        .unwrap_or(false)
}

fn issuer_origin(state: &AppState) -> Option<String> {
    let issuer = state.cfg.jwt.as_ref().and_then(|j| j.issuer.as_deref())?;
    let u = reqwest::Url::parse(issuer).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

fn apply_console_headers(resp: &mut Response, path: &str, is_html: bool, state: &AppState) {
    let connect_src = if is_html {
        match issuer_origin(state) {
            Some(origin) => format!("'self' {origin}"),
            None => "'self'".to_string(),
        }
    } else {
        "'self'".to_string()
    };
    let csp = format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src {connect_src}; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; frame-src 'none'"
    );
    let cache = if path == "index.html" {
        "no-cache"
    } else if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };
    let h = resp.headers_mut();
    for (k, v) in [
        ("content-security-policy", csp.as_str()),
        ("cache-control", cache),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("permissions-policy", "camera=(), microphone=(), geolocation=()"),
    ] {
        if let Ok(val) = HeaderValue::from_str(v) {
            h.insert(k, val);
        }
    }
}

fn asset_response(state: &AppState, logical_path: &str, mime: &str, raw: &[u8], gz: Option<&[u8]>, want_gz: bool) -> Response {
    let is_html = logical_path == "index.html";
    let use_gz = !is_html && want_gz && gz.is_some();
    let body_bytes: Vec<u8> = if is_html {
        // Absolute asset URLs rooted at /console/ work whether browser URL is /console/, /console or /console/auth/callback.
        String::from_utf8_lossy(raw)
            .replace("src=\"./", "src=\"/console/")
            .replace("href=\"./", "href=\"/console/")
            .into_bytes()
    } else if use_gz {
        gz.unwrap_or(raw).to_vec()
    } else {
        raw.to_vec()
    };
    let mut resp = Response::new(axum::body::Body::from(body_bytes));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(ct) = HeaderValue::from_str(mime) {
        resp.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    if use_gz {
        resp.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        resp.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    apply_console_headers(&mut resp, logical_path, logical_path == "index.html", state);
    resp
}

async fn read_external_asset(root: &std::path::Path, rel: &str) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    let full = canon_root.join(rel);
    let canon_file = std::fs::canonicalize(&full).ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    let raw = tokio::fs::read(&canon_file).await.ok()?;
    let gz_path = std::path::PathBuf::from(format!("{}.gz", canon_file.to_string_lossy()));
    let gz = tokio::fs::read(gz_path).await.ok();
    Some((raw, gz))
}

fn should_fallback_to_index(rel: &str) -> bool {
    if rel.is_empty() || rel == "index.html" {
        return true;
    }
    let last = rel.rsplit('/').next().unwrap_or(rel);
    !last.contains('.') && !rel.starts_with("assets/")
}

async fn serve_console(state: &AppState, rel_raw: &str, headers: &HeaderMap) -> Response {
    let rel = rel_raw.trim_start_matches('/');
    if !is_valid_rel_path(rel) {
        let mut resp = (StatusCode::BAD_REQUEST, "invalid path").into_response();
        apply_console_headers(&mut resp, "index.html", true, state);
        return resp;
    }
    let want_gz = accepts_gzip(headers);
    let external_root = state.cfg.console.static_dir.clone();

    if rel.is_empty() || rel == "index.html" || should_fallback_to_index(rel) {
        if let Some(root) = &external_root {
            if let Some((raw, gz)) = read_external_asset(root, "index.html").await {
                return asset_response(state, "index.html", mime_for("index.html"), &raw, gz.as_deref(), want_gz);
            }
        }
        if let Some(a) = CONSOLE_ASSETS.binary_search_by(|item| item.path.cmp("index.html")).ok().and_then(|i| CONSOLE_ASSETS.get(i)) {
            return asset_response(state, "index.html", mime_for("index.html"), a.bytes, a.gz, want_gz);
        }
    }

    if !rel.is_empty() {
        if let Some(root) = &external_root {
            if let Some((raw, gz)) = read_external_asset(root, rel).await {
                let mime = mime_for(rel);
                return asset_response(state, rel, mime, &raw, gz.as_deref(), want_gz);
            }
        }
        if let Ok(idx) = CONSOLE_ASSETS.binary_search_by(|item| item.path.cmp(rel)) {
            if let Some(a) = CONSOLE_ASSETS.get(idx) {
                let mime = mime_for(a.path);
                return asset_response(state, a.path, mime, a.bytes, a.gz, want_gz);
            }
        }
    }

    let mut resp = (StatusCode::NOT_FOUND, "not found").into_response();
    apply_console_headers(&mut resp, "not-found", false, state);
    if let Some(h) = resp.headers_mut().get_mut(header::CACHE_CONTROL) {
        *h = HeaderValue::from_static("no-store");
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_and_path_rules() {
        assert!(should_fallback_to_index(""));
        assert!(should_fallback_to_index("index.html"));
        assert!(should_fallback_to_index("auth/callback"));
        assert!(should_fallback_to_index("spaces/019b/lab"));
        assert!(!should_fallback_to_index("assets/missing.js"));
        assert!(!should_fallback_to_index("favicon.svg"));
        assert!(is_valid_rel_path("assets/app.js"));
        assert!(!is_valid_rel_path("../etc/passwd"));
        assert!(!is_valid_rel_path("assets/..\\secret"));
    }
}

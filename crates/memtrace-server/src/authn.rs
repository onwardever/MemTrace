use std::sync::Arc;

use axum::http::{header, HeaderMap, StatusCode};
use base64::Engine;
use chrono::Utc;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde_json::Value;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use memtrace_core::signing::verify_hmac_ticket;
use memtrace_core::types::ScopeName;
use memtrace_store::authz::sha256_hex_tag;
use memtrace_store::{AuthContext, Store};

use crate::config::{JwtAuthConfig, MemTraceConfig};

#[derive(Debug, Clone)]
pub struct AuthReject {
    pub status: StatusCode,
    pub message: String,
    pub required_scope: Option<String>,
}

impl AuthReject {
    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self { status: StatusCode::UNAUTHORIZED, message: msg.into(), required_scope: None }
    }
}

pub struct AuthManager {
    pub cfg: MemTraceConfig,
    pub store: Arc<Store>,
    pub http: reqwest::Client,
    jwks_cache: tokio::sync::RwLock<Option<(std::time::Instant, Value)>>,
}

impl AuthManager {
    pub fn new(cfg: MemTraceConfig, store: Arc<Store>) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        Arc::new(Self {
            cfg,
            store,
            http,
            jwks_cache: tokio::sync::RwLock::new(None),
        })
    }

    pub fn local_owner_auth(&self) -> AuthContext {
        let mut a = AuthContext::new(
            self.cfg.default_tenant_id,
            "local:owner",
            ScopeName::all().iter().copied(),
        )
        .unwrap_or_else(|_| AuthContext::system_worker(self.cfg.default_tenant_id));
        a.persona_transfer_authorized = true;
        a
    }

    pub async fn authenticate_headers(&self, headers: &HeaderMap) -> Result<AuthContext, AuthReject> {
        let token_opt = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| {
                let t = s.trim();
                if t.len() > 7 && t[..7].eq_ignore_ascii_case("bearer ") {
                    Some(t[7..].trim().to_string())
                } else {
                    None
                }
            });

        let Some(token) = token_opt else {
            if self.cfg.allow_loopback_anonymous {
                return Ok(self.local_owner_auth());
            }
            return Err(AuthReject::unauthorized("missing bearer token"));
        };

        if let Some(expected) = &self.cfg.local_bearer_token {
            if expected.as_bytes().ct_eq(token.as_bytes()).into() {
                return Ok(self.local_owner_auth());
            }
        }

        for entry in &self.cfg.api_tokens {
            if entry.token.as_bytes().ct_eq(token.as_bytes()).into() {
                let scopes: Vec<ScopeName> = if entry.scopes.is_empty() {
                    ScopeName::all().to_vec()
                } else {
                    entry.scopes.iter().filter_map(|s| s.parse::<ScopeName>().ok()).collect()
                };
                let mut ctx = AuthContext::new(
                    entry.tenant_id.unwrap_or(self.cfg.default_tenant_id),
                    &entry.principal,
                    scopes,
                )
                .map_err(|e| AuthReject::unauthorized(e.message))?;
                ctx.persona_transfer_authorized = entry.persona_transfer;
                ctx.space_allowlist = entry.space_ids.clone();
                return Ok(ctx);
            }
        }

        if token.starts_with("v1.") {
            return self.authenticate_hmac_ticket(&token).await;
        }

        if let Ok(ctx) = self.authenticate_db_api_key(&token).await {
            return Ok(ctx);
        }

        if token.split('.').count() == 3 {
            if let Some(jwt_cfg) = &self.cfg.jwt {
                return self.authenticate_jwt(jwt_cfg, &token).await;
            }
        }

        Err(AuthReject::unauthorized("invalid or expired bearer token"))
    }

    async fn authenticate_hmac_ticket(&self, token: &str) -> Result<AuthContext, AuthReject> {
        let (tenant_str, principal, _exp) = verify_hmac_ticket(&self.store.ticket_key, token)
            .ok_or_else(|| AuthReject::unauthorized("invalid HMAC ticket signature or expiry"))?;
        let tenant_id = Uuid::parse_str(&tenant_str).map_err(|_| AuthReject::unauthorized("bad ticket tenant"))?;
        let mut scopes = std::collections::HashSet::new();
        let owned: Option<Uuid> = sqlx::query_scalar("SELECT space_id FROM spaces WHERE tenant_id=$1 AND owner_principal_id=$2 LIMIT 1")
            .bind(tenant_id)
            .bind(&principal)
            .fetch_optional(&self.store.admin_pool)
            .await
            .map_err(|e| AuthReject::unauthorized(format!("ticket lookup failed: {e}")))?;
        if owned.is_some() {
            scopes.extend(ScopeName::all().iter().copied());
        } else {
            let rows: Vec<(String,)> = sqlx::query_as("SELECT DISTINCT scope_name FROM space_grants WHERE tenant_id=$1 AND principal_id=$2")
                .bind(tenant_id)
                .bind(&principal)
                .fetch_all(&self.store.admin_pool)
                .await
                .map_err(|e| AuthReject::unauthorized(e.to_string()))?;
            for (s,) in rows {
                if let Ok(sn) = s.parse::<ScopeName>() {
                    scopes.insert(sn);
                }
            }
        }
        let mut ctx = AuthContext::new(tenant_id, &principal, scopes).map_err(|e| AuthReject::unauthorized(e.message))?;
        ctx.persona_transfer_authorized = false;
        Ok(ctx)
    }

    #[allow(clippy::type_complexity)]
    async fn authenticate_db_api_key(&self, token: &str) -> Result<AuthContext, AuthReject> {
        let hash = sha256_hex_tag(token);
        let row: Option<(Uuid, String, Vec<String>, Option<Vec<Uuid>>, chrono::DateTime<Utc>, Option<chrono::DateTime<Utc>>)> = sqlx::query_as(
            "SELECT tenant_id, principal_id, scopes, space_ids, expires_at, revoked_at FROM api_keys WHERE key_hash=$1",
        )
        .bind(&hash)
        .fetch_optional(&self.store.admin_pool)
        .await
        .map_err(|_| AuthReject::unauthorized("api key lookup failed"))?;

        let Some((tenant_id, principal, scope_strs, space_ids, exp, revoked)) = row else {
            return Err(AuthReject::unauthorized("unknown api key"));
        };
        if revoked.is_some() || exp <= Utc::now() {
            return Err(AuthReject::unauthorized("api key expired or revoked"));
        }
        let scopes: Vec<ScopeName> = scope_strs.iter().filter_map(|s| s.parse::<ScopeName>().ok()).collect();
        let mut ctx = AuthContext::new(tenant_id, &principal, scopes).map_err(|e| AuthReject::unauthorized(e.message))?;
        ctx.space_allowlist = space_ids;
        Ok(ctx)
    }

    async fn load_jwks(&self, cfg: &JwtAuthConfig, force_refresh: bool) -> Result<Value, AuthReject> {
        if let Some(j) = &cfg.jwks_json {
            return Ok(j.clone());
        }
        if let Some(url) = &cfg.jwks_url {
            if !force_refresh {
                let g = self.jwks_cache.read().await;
                if let Some((ts, v)) = g.as_ref() {
                    if ts.elapsed() < std::time::Duration::from_secs(300) {
                        return Ok(v.clone());
                    }
                }
            }
            let resp = self.http.get(url).send().await.map_err(|e| AuthReject::unauthorized(format!("jwks fetch failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(AuthReject::unauthorized(format!("jwks endpoint HTTP {}", resp.status())));
            }
            let val: Value = resp.json().await.map_err(|e| AuthReject::unauthorized(format!("jwks decode failed: {e}")))?;
            *self.jwks_cache.write().await = Some((std::time::Instant::now(), val.clone()));
            return Ok(val);
        }
        Err(AuthReject::unauthorized("jwt verification keys not configured"))
    }

    async fn authenticate_jwt(&self, cfg: &JwtAuthConfig, token: &str) -> Result<AuthContext, AuthReject> {
        let header = decode_header(token).map_err(|e| AuthReject::unauthorized(format!("jwt header invalid: {e}")))?;
        let alg = match header.alg {
            Algorithm::RS256 => Algorithm::RS256,
            Algorithm::RS384 => Algorithm::RS384,
            Algorithm::RS512 => Algorithm::RS512,
            Algorithm::ES256 => Algorithm::ES256,
            Algorithm::ES384 => Algorithm::ES384,
            _ => return Err(AuthReject::unauthorized("jwt algorithm not allowed")),
        };
        let jwks = self.load_jwks(cfg, false).await?;
        let mut dec_key = find_jwk_decoding_key(&jwks, &header, alg);
        if dec_key.is_none() && cfg.jwks_url.is_some() {
            let refreshed = self.load_jwks(cfg, true).await?;
            dec_key = find_jwk_decoding_key(&refreshed, &header, alg);
        }
        let key = dec_key.ok_or_else(|| AuthReject::unauthorized("no matching jwk for token"))?;
        let mut validation = Validation::new(alg);
        if let Some(iss) = &cfg.issuer {
            validation.set_issuer(&[iss.as_str()]);
        }
        if let Some(aud) = &cfg.audience {
            validation.set_audience(&[aud.as_str()]);
        } else {
            validation.validate_aud = false;
        }
        validation.algorithms = vec![alg];

        let token_data = decode::<Value>(token, &key, &validation)
            .map_err(|e| AuthReject::unauthorized(format!("jwt verification failed: {e}")))?;
        let claims = token_data.claims;
        let sub = claims.get("sub").and_then(Value::as_str).ok_or_else(|| AuthReject::unauthorized("jwt missing sub"))?;
        let principal = sanitize_sub_to_principal(sub);

        let mut raw_scopes: Vec<String> = Vec::new();
        if let Some(s) = claims.get("scope").and_then(Value::as_str) {
            raw_scopes.extend(s.split_whitespace().map(str::to_string));
        }
        if let Some(arr) = claims.get("scp").and_then(Value::as_array) {
            raw_scopes.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
        }
        let persona_transfer = raw_scopes.iter().any(|s| s == "memory:persona_transfer" || s == "persona_transfer");
        let mut scope_set: std::collections::HashSet<ScopeName> = raw_scopes.iter().filter_map(|s| s.parse::<ScopeName>().ok()).collect();
        if scope_set.is_empty() {
            for s in &cfg.default_scopes {
                if let Ok(sn) = s.parse::<ScopeName>() {
                    scope_set.insert(sn);
                }
            }
        }
        if scope_set.is_empty() {
            return Err(AuthReject { status: StatusCode::FORBIDDEN, message: "token carries no memory scopes".into(), required_scope: Some("memory:read".into()) });
        }
        let mut ctx = AuthContext::new(self.cfg.default_tenant_id, principal, scope_set).map_err(|e| AuthReject::unauthorized(e.message))?;
        ctx.persona_transfer_authorized = persona_transfer;
        Ok(ctx)
    }
}

fn find_jwk_decoding_key(jwks: &Value, header: &jsonwebtoken::Header, alg: Algorithm) -> Option<DecodingKey> {
    let keys = jwks.get("keys").and_then(Value::as_array)?;
    for k in keys {
        if let (Some(want_kid), Some(kid)) = (&header.kid, k.get("kid").and_then(Value::as_str)) {
            if want_kid != kid {
                continue;
            }
        }
        let n = k.get("n").and_then(Value::as_str);
        let e = k.get("e").and_then(Value::as_str);
        let x = k.get("x").and_then(Value::as_str);
        let y = k.get("y").and_then(Value::as_str);
        let candidate = match (n, e, x, y, alg) {
            (Some(n), Some(e), _, _, Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512) => {
                DecodingKey::from_rsa_components(n, e).ok()
            }
            (_, _, Some(x), Some(y), Algorithm::ES256) => DecodingKey::from_ec_components(x, y).ok(),
            _ => None,
        };
        if candidate.is_some() {
            return candidate;
        }
    }
    None
}

pub fn sanitize_sub_to_principal(sub: &str) -> String {
    let mut cleaned: String = sub
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-') { c } else { '-' })
        .collect();
    if cleaned.is_empty() {
        cleaned = "user".into();
    }
    format!("usr:{cleaned}").chars().take(128).collect()
}

pub fn www_authenticate_header(base_url: &str, required_scope: Option<&str>) -> String {
    let base = base_url.trim_end_matches('/');
    let prm = format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
    match required_scope {
        Some(sc) => format!("{prm}, scope=\"{sc}\""),
        None => prm,
    }
}

pub fn _b64url_no_pad(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

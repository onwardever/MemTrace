use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use memtrace_core::signing::{hex_lower, mint_hmac_ticket};
use memtrace_core::types::{is_valid_principal_ref, ScopeName};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{StoreError, SResult};

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub tenant_id: Uuid,
    pub principal_id: String,
    pub agent_id: String,
    pub scopes: HashSet<ScopeName>,
    pub space_allowlist: Option<Vec<Uuid>>,
    pub mount_profile_scopes: Option<HashSet<ScopeName>>,
    pub persona_transfer_authorized: bool,
}

impl AuthContext {
    pub fn new(tenant_id: Uuid, principal_id: impl Into<String>, scopes: impl IntoIterator<Item = ScopeName>) -> SResult<Self> {
        let p = principal_id.into();
        if !is_valid_principal_ref(&p) {
            return Err(StoreError::invalid_params("principal_id violates principalRef syntax"));
        }
        let all_scopes: HashSet<ScopeName> = scopes.into_iter().collect();
        Ok(Self {
            tenant_id,
            agent_id: p.clone(),
            principal_id: p,
            scopes: all_scopes,
            space_allowlist: None,
            mount_profile_scopes: None,
            persona_transfer_authorized: false,
        })
    }

    pub fn system_worker(tenant_id: Uuid) -> Self {
        Self {
            tenant_id,
            principal_id: "system:worker".into(),
            agent_id: "system:worker".into(),
            scopes: ScopeName::all().iter().copied().collect(),
            space_allowlist: None,
            mount_profile_scopes: None,
            persona_transfer_authorized: false,
        }
    }

    pub fn has_scope(&self, scope: ScopeName) -> bool {
        let token_and_mount = self.mount_profile_scopes.as_ref().map(|ms| self.scopes.contains(&scope) && ms.contains(&scope)).unwrap_or(self.scopes.contains(&scope));
        token_and_mount
    }

    pub fn require_scope(&self, scope: ScopeName) -> SResult<()> {
        if self.has_scope(scope) {
            Ok(())
        } else {
            Err(StoreError::scope_denied(format!("missing required scope {}", scope.as_str())))
        }
    }

    pub fn narrow_with_mount_scopes(&self, mount_scopes: &HashSet<ScopeName>) -> Self {
        let mut c = self.clone();
        c.mount_profile_scopes = Some(match &self.mount_profile_scopes {
            Some(existing) => existing.intersection(mount_scopes).copied().collect(),
            None => mount_scopes.clone(),
        });
        c
    }

    pub fn mint_ticket(&self, hmac_key: &[u8], ttl_seconds: i64) -> SResult<String> {
        let exp = (Utc::now() + Duration::seconds(ttl_seconds.max(30))).timestamp();
        mint_hmac_ticket(hmac_key, &self.tenant_id.to_string(), &self.principal_id, exp)
            .map_err(StoreError::from)
    }

    pub fn from_ticket_claims(tenant_str: &str, principal: &str, scopes: &[ScopeName]) -> SResult<Self> {
        let tid = Uuid::parse_str(tenant_str).map_err(|_| StoreError::business("MTX-AUTH-INVALID", "invalid tenant uuid in ticket"))?;
        Self::new(tid, principal, scopes.iter().copied())
    }
}

pub fn generate_opaque_handle(prefix: &str) -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}", hex_lower(&bytes))
}

pub fn generate_random_token_hex(bytes: usize) -> String {
    let mut v = vec![0u8; bytes];
    OsRng.fill_bytes(&mut v);
    hex_lower(&v)
}

pub fn sha256_hex_tag(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    format!("sha256:{}", hex_lower(&h.finalize()))
}

pub fn iso_now_plus(seconds: i64) -> DateTime<Utc> {
    Utc::now() + Duration::seconds(seconds)
}

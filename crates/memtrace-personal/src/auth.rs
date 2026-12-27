use memtrace_core::types::ScopeName;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{LocalResult, PersonalError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalAuth {
    pub tenant_id: Uuid,
    pub principal_id: String,
    pub agent_id: String,
    pub scopes: Vec<ScopeName>,
    pub persona_transfer_authorized: bool,
}

impl PersonalAuth {
    pub fn local_owner(tenant_id: Uuid, read_only: bool) -> LocalResult<Self> {
        let scopes: Vec<ScopeName> = if read_only {
            vec![ScopeName::Read]
        } else {
            ScopeName::all().to_vec()
        };
        Ok(Self {
            tenant_id,
            principal_id: "local:owner".to_string(),
            agent_id: "local:owner".to_string(),
            scopes,
            persona_transfer_authorized: true,
        })
    }

    pub fn for_agent(tenant_id: Uuid, principal_id: &str, agent_id: &str, read_only: bool) -> LocalResult<Self> {
        if !memtrace_core::types::is_valid_principal_ref(principal_id) {
            return Err(PersonalError::invalid_params(format!("invalid principal_id '{principal_id}'")));
        }
        let scopes: Vec<ScopeName> = if read_only {
            vec![ScopeName::Read]
        } else {
            ScopeName::all().to_vec()
        };
        Ok(Self {
            tenant_id,
            principal_id: principal_id.to_string(),
            agent_id: if agent_id.is_empty() { "agent:personal-local".into() } else { agent_id.to_string() },
            scopes,
            persona_transfer_authorized: true,
        })
    }

    pub fn has_scope(&self, scope: ScopeName) -> bool {
        self.scopes.contains(&scope)
    }

    pub fn require_scope(&self, scope: ScopeName) -> LocalResult<()> {
        if self.has_scope(scope) {
            Ok(())
        } else {
            Err(PersonalError::scope_denied(format!("missing required scope {}", scope.as_str())))
        }
    }
}

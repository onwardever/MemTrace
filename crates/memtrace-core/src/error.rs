use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("JCS violation: {0}")]
    Jcs(String),
    #[error("schema validation failed: {0}")]
    Schema(String),
    #[error("domain rule violation: {0}")]
    DomainRule(String),
    #[error("cryptographic verification failed: {0}")]
    Crypto(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DomainIssue {
    pub code: String,
    pub path: String,
    pub message: String,
}

impl DomainIssue {
    pub fn new(code: impl Into<String>, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), path: path.into(), message: message.into() }
    }
}

use memtrace_bundle::PackError;
use memtrace_core::CoreError;

#[derive(Debug, Clone)]
pub struct PersonalError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub is_protocol: bool,
}

pub type LocalResult<T> = Result<T, PersonalError>;

impl std::error::Error for PersonalError {}

impl std::fmt::Display for PersonalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl PersonalError {
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self { code: "MTX-INVALID-PARAMS".into(), message: msg.into(), retryable: false, is_protocol: true }
    }

    pub fn business(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self { code: code.into(), message: msg.into(), retryable: false, is_protocol: false }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::business("MTX-INTERNAL", msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::business("MTX-NOT-FOUND", msg)
    }

    pub fn scope_denied(msg: impl Into<String>) -> Self {
        Self::business("MTX-SCOPE-DENIED", msg)
    }

    pub fn public_message(&self) -> String {
        if self.is_protocol {
            self.message.clone()
        } else {
            format!("{}: {}", self.code, self.message)
        }
    }
}

impl From<CoreError> for PersonalError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::InvalidInput(m) => PersonalError::invalid_params(m),
            CoreError::Jcs(m) => PersonalError::invalid_params(m),
            CoreError::Schema(m) => PersonalError::business("MTX-SCHEMA-INVALID", m),
            CoreError::DomainRule(m) => PersonalError::business("MTX-DOMAIN-CHECK", m),
            CoreError::Crypto(m) => PersonalError::business("MTX-CRYPTO", m),
            CoreError::Json(m) => PersonalError::invalid_params(m.to_string()),
        }
    }
}

impl From<std::io::Error> for PersonalError {
    fn from(e: std::io::Error) -> Self {
        PersonalError::internal(e.to_string())
    }
}

impl From<PackError> for PersonalError {
    fn from(e: PackError) -> Self {
        Self { code: e.code, message: e.message, retryable: e.retryable, is_protocol: e.is_protocol }
    }
}

impl From<rusqlite::Error> for PersonalError {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode;
        match &e {
            rusqlite::Error::SqliteFailure(code_err, msg_opt) => {
                let msg = msg_opt.clone().unwrap_or_else(|| e.to_string());
                match code_err.code {
                    ErrorCode::ConstraintViolation => {
                        if msg.contains("FOREIGN KEY") {
                            PersonalError::business("MTX-FOREIGN-KEY", msg)
                        } else if msg.contains("UNIQUE") {
                            PersonalError::business("MTX-ALREADY-EXISTS", msg)
                        } else {
                            PersonalError::business("MTX-DOMAIN-CHECK", msg)
                        }
                    }
                    ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
                        PersonalError { code: "MTX-TIMEOUT".into(), message: msg, retryable: true, is_protocol: false }
                    }
                    _ => PersonalError::internal(msg),
                }
            }
            rusqlite::Error::QueryReturnedNoRows => PersonalError::not_found("row not found"),
            _ => PersonalError::internal(e.to_string()),
        }
    }
}

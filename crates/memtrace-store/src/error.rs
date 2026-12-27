use memtrace_core::error::CoreError;
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct StoreError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub is_protocol: bool,
    pub latest: Option<Value>,
}

pub type SResult<T> = Result<T, StoreError>;

impl std::error::Error for StoreError {}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl StoreError {
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self { code: "MTX-INVALID-PARAMS".into(), message: msg.into(), retryable: false, is_protocol: true, latest: None }
    }

    pub fn business(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self { code: code.into(), message: msg.into(), retryable: false, is_protocol: false, latest: None }
    }

    pub fn scope_denied(msg: impl Into<String>) -> Self {
        Self::business("MTX-SCOPE-DENIED", msg)
    }

    pub fn space_forbidden(msg: impl Into<String>) -> Self {
        Self::business("MTX-SPACE-FORBIDDEN", msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::business("MTX-NOT-FOUND", msg)
    }

    pub fn version_conflict(msg: impl Into<String>) -> Self {
        Self::business("MTX-VERSION-CONFLICT", msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::business("MTX-INTERNAL", msg)
    }

    pub fn with_latest(mut self, v: Value) -> Self {
        self.latest = Some(v);
        self
    }

    pub fn public_message(&self) -> String {
        if self.is_protocol {
            self.message.clone()
        } else {
            format!("{}: {}", self.code, self.message)
        }
    }
}

impl From<CoreError> for StoreError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::InvalidInput(m) => StoreError::invalid_params(m),
            CoreError::Jcs(m) => StoreError::invalid_params(m),
            CoreError::Schema(m) => StoreError::business("MTX-SCHEMA-INVALID", m),
            CoreError::DomainRule(m) => StoreError::business("MTX-DOMAIN-CHECK", m),
            CoreError::Crypto(m) => StoreError::business("MTX-CRYPTO", m),
            CoreError::Json(m) => StoreError::invalid_params(m.to_string()),
        }
    }
}

fn is_transient_db_sqlstate(code: &str) -> bool {
    matches!(
        code,
        "08000" | "08001" | "08003" | "08006" | "08007" | "08P01" | "57P01" | "57P02" | "57P03" | "53300"
    )
}

impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::RowNotFound => StoreError::not_found("row not found"),
            sqlx::Error::PoolTimedOut => StoreError { code: "MTX-TIMEOUT".into(), message: "database pool acquisition timed out".into(), retryable: true, is_protocol: false, latest: None },
            sqlx::Error::Database(db) => {
                let code_str = db.code().unwrap_or_default();
                let msg = format!("{} ({})", db.message(), code_str);
                match code_str.as_ref() {
                    "23505" => StoreError::business("MTX-ALREADY-EXISTS", msg),
                    "23514" => StoreError::business("MTX-DOMAIN-CHECK", msg),
                    "23503" => StoreError::business("MTX-FOREIGN-KEY", msg),
                    "42501" => StoreError::space_forbidden(msg),
                    "55000" => StoreError::business("MTX-LEGAL-HOLD", msg),
                    "40001" | "40P01" => StoreError { code: "MTX-SERIALIZATION".into(), message: msg, retryable: true, is_protocol: false, latest: None },
                    "57014" => StoreError { code: "MTX-QUERY-TIMEOUT".into(), message: msg, retryable: true, is_protocol: false, latest: None },
                    c if is_transient_db_sqlstate(c) => {
                        StoreError { code: "MTX-DATABASE".into(), message: msg, retryable: true, is_protocol: false, latest: None }
                    }
                    _ => StoreError::business("MTX-DATABASE", msg),
                }
            }
            other => StoreError { code: "MTX-DATABASE".into(), message: other.to_string(), retryable: true, is_protocol: false, latest: None },
        }
    }
}

#[cfg(test)]
mod transient_sqlstate_tests {
    #[test]
    fn transient_failover_sqlstates_marked_retryable_and_permanent_not() {
        for c in ["08000", "08001", "08003", "08006", "08007", "08P01", "57P01", "57P02", "57P03", "53300"] {
            assert!(super::is_transient_db_sqlstate(c), "expected transient sqlstate {c}");
        }
        for c in ["08004", "23505", "23503", "23514", "42501", "22001", "22007"] {
            assert!(!super::is_transient_db_sqlstate(c), "must not mark {c} retryable");
        }
    }
}

impl From<memtrace_bundle::PackError> for StoreError {
    fn from(e: memtrace_bundle::PackError) -> Self {
        Self { code: e.code, message: e.message, retryable: e.retryable, is_protocol: e.is_protocol, latest: None }
    }
}

#[cfg(test)]
mod pack_error_conv_tests {
    use super::*;

    #[test]
    fn pack_error_to_store_error_preserves_observable_fields() {
        let pe = memtrace_bundle::PackError::business("MTX-PKG-SIZE", "too big");
        let se: StoreError = pe.into();
        assert_eq!(se.code, "MTX-PKG-SIZE");
        assert_eq!(se.message, "too big");
        assert!(!se.is_protocol);
        assert!(!se.retryable);
        assert_eq!(se.public_message(), "MTX-PKG-SIZE: too big");
        assert_eq!(se.to_string(), "MTX-PKG-SIZE: too big");

        let pe2 = memtrace_bundle::PackError::invalid_params("bad field");
        let se2: StoreError = pe2.into();
        assert_eq!(se2.code, "MTX-INVALID-PARAMS");
        assert!(se2.is_protocol);
        assert_eq!(se2.public_message(), "bad field");
    }
}

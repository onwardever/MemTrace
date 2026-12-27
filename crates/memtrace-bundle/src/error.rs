use memtrace_core::CoreError;

#[derive(Debug, Clone)]
pub struct PackError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub is_protocol: bool,
}

pub type PResult<T> = Result<T, PackError>;

impl std::error::Error for PackError {}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl PackError {
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self { code: "MTX-INVALID-PARAMS".into(), message: msg.into(), retryable: false, is_protocol: true }
    }

    pub fn business(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self { code: code.into(), message: msg.into(), retryable: false, is_protocol: false }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::business("MTX-INTERNAL", msg)
    }

    pub fn public_message(&self) -> String {
        if self.is_protocol {
            self.message.clone()
        } else {
            format!("{}: {}", self.code, self.message)
        }
    }
}

impl From<CoreError> for PackError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::InvalidInput(m) => PackError::invalid_params(m),
            CoreError::Jcs(m) => PackError::invalid_params(m),
            CoreError::Schema(m) => PackError::business("MTX-SCHEMA-INVALID", m),
            CoreError::DomainRule(m) => PackError::business("MTX-DOMAIN-CHECK", m),
            CoreError::Crypto(m) => PackError::business("MTX-CRYPTO", m),
            CoreError::Json(m) => PackError::invalid_params(m.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_preserve_codes_and_protocol_flag() {
        let a = PackError::invalid_params("bad input");
        assert_eq!(a.code, "MTX-INVALID-PARAMS");
        assert!(a.is_protocol);
        assert_eq!(a.public_message(), "bad input");

        let b = PackError::business("MTX-PKG-SIZE", "too large");
        assert_eq!(b.code, "MTX-PKG-SIZE");
        assert!(!b.is_protocol);
        assert_eq!(b.public_message(), "MTX-PKG-SIZE: too large");
        assert_eq!(b.to_string(), "MTX-PKG-SIZE: too large");

        let c = PackError::internal("boom");
        assert_eq!(c.code, "MTX-INTERNAL");
        assert!(!c.is_protocol);
    }

    #[test]
    fn from_core_error_matches_store_mapping() {
        assert_eq!(PackError::from(CoreError::InvalidInput("x".into())).code, "MTX-INVALID-PARAMS");
        assert_eq!(PackError::from(CoreError::Jcs("x".into())).code, "MTX-INVALID-PARAMS");
        assert_eq!(PackError::from(CoreError::Schema("x".into())).code, "MTX-SCHEMA-INVALID");
        assert_eq!(PackError::from(CoreError::DomainRule("x".into())).code, "MTX-DOMAIN-CHECK");
        assert_eq!(PackError::from(CoreError::Crypto("x".into())).code, "MTX-CRYPTO");
        assert!(PackError::from(CoreError::Json(serde_json::from_str::<serde_json::Value>("{").unwrap_err())).is_protocol);
    }
}

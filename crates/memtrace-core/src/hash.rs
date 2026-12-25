use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::CoreError;

pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn sha_tag(data: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(data))
}

pub fn sha_hex_only(value: &str) -> Result<String, CoreError> {
    let hex = value
        .strip_prefix("sha256:")
        .ok_or_else(|| CoreError::InvalidInput("expected sha256: prefix".into()))?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(CoreError::InvalidInput("expected 64 lowercase hex digits".into()));
    }
    Ok(hex.to_string())
}

pub fn parse_strict_json(text: &str) -> Result<Value, CoreError> {
    let v: Value = serde_json::from_str(text)?;
    check_safe_numbers(&v, false)?;
    Ok(v)
}

pub fn check_safe_numbers(v: &Value, forbid_floats: bool) -> Result<(), CoreError> {
    match v {
        Value::Bool(_) | Value::Null | Value::String(_) => Ok(()),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if u > MAX_SAFE_INTEGER as u64 {
                    return Err(CoreError::Jcs(format!("unsafe integer {u}")));
                }
                Ok(())
            } else if let Some(i) = n.as_i64() {
                if i.abs() > MAX_SAFE_INTEGER {
                    return Err(CoreError::Jcs(format!("unsafe integer {i}")));
                }
                Ok(())
            } else if let Some(f) = n.as_f64() {
                if forbid_floats {
                    return Err(CoreError::Jcs("floating point forbidden in JCS input".into()));
                }
                if !f.is_finite() {
                    return Err(CoreError::Jcs("non-finite float forbidden".into()));
                }
                Ok(())
            } else {
                Err(CoreError::Jcs("unsupported JSON number".into()))
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_safe_numbers(item, forbid_floats)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for item in map.values() {
                check_safe_numbers(item, forbid_floats)?;
            }
            Ok(())
        }
    }
}

/// RFC 8785 JCS serialization restricted to safe integers (no floats), matching
/// the MemTrace v1 manifest and scope_hash signing contract.
pub fn jcs_bytes(v: &Value) -> Result<Vec<u8>, CoreError> {
    let mut out = String::new();
    write_jcs(v, &mut out)?;
    Ok(out.into_bytes())
}

fn write_jcs(v: &Value, out: &mut String) -> Result<(), CoreError> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if u > MAX_SAFE_INTEGER as u64 {
                    return Err(CoreError::Jcs(format!("unsafe integer {u}")));
                }
                out.push_str(&u.to_string());
            } else if let Some(i) = n.as_i64() {
                if i.abs() > MAX_SAFE_INTEGER {
                    return Err(CoreError::Jcs(format!("unsafe integer {i}")));
                }
                out.push_str(&i.to_string());
            } else {
                return Err(CoreError::Jcs("floating point not permitted in JCS".into()));
            }
        }
        Value::String(s) => out.push_str(&serde_json::to_string(s)?),
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_jcs(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k.as_str())?);
                out.push(':');
                write_jcs(&map[k.as_str()], out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

pub fn jcs_canonical_string(v: &Value) -> Result<String, CoreError> {
    String::from_utf8(jcs_bytes(v)?).map_err(|e| CoreError::Jcs(e.to_string()))
}

pub fn scope_hash(scope: &Value) -> Result<String, CoreError> {
    Ok(sha_tag(&jcs_bytes(scope)?))
}

pub fn sha_tag_hex_upper_or_lower(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .map(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        .unwrap_or(false)
}

pub fn embedding_fingerprint(fields: &[serde_json::Value]) -> Result<String, CoreError> {
    let arr = serde_json::Value::Array({
        let mut v = vec![Value::String("memtrace-embed-fp-v1".into())];
        v.extend(fields.iter().cloned());
        v
    });
    Ok(sha_tag(&jcs_bytes(&arr)?))
}

pub fn hash_serializable<T: Serialize>(value: &T) -> Result<String, CoreError> {
    let v = serde_json::to_value(value)?;
    Ok(sha_tag(&jcs_bytes(&v)?))
}

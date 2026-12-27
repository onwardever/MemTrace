use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingProfile {
    pub model_profile_id: String,
    pub provider: String,
    pub model_name: String,
    pub model_revision_digest: String,
    pub dim: u32,
    pub distance_metric: String,
    pub normalization: String,
    pub text_preprocessing_id: String,
    #[serde(default)]
    pub fingerprint_sha256: String,
}

impl EmbeddingProfile {
    pub fn computed_fingerprint(&self) -> Result<String, crate::CoreError> {
        let arr = serde_json::json!([
            self.provider, self.model_name, self.model_revision_digest,
            self.dim, self.distance_metric, self.normalization, self.text_preprocessing_id
        ]);
        crate::hash::embedding_fingerprint(arr.as_array().expect("array"))
    }

    pub fn with_computed_fingerprint(mut self) -> Result<Self, crate::CoreError> {
        self.fingerprint_sha256 = self.computed_fingerprint()?;
        Ok(self)
    }

    pub fn to_manifest_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Object(Default::default()))
    }

    pub fn local_default() -> Self {
        Self {
            model_profile_id: "mp_default".into(),
            provider: "local-deterministic".into(),
            model_name: "memtrace-subword-hash-v1".into(),
            model_revision_digest: "rev-2026-12-24".into(),
            dim: 1024,
            distance_metric: "cosine".into(),
            normalization: "l2".into(),
            text_preprocessing_id: "memtrace-norm-v1".into(),
            fingerprint_sha256: String::new(),
        }
        .with_computed_fingerprint()
        .expect("fingerprint computed")
    }
}

pub fn normalize_model_profile_id(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' { c } else { '_' })
        .collect();
    if s.is_empty() {
        s = "mp".into();
    }
    if !s.starts_with(|c: char| c.is_ascii_lowercase()) {
        s = format!("mp_{s}");
    }
    while s.chars().count() < 2 {
        s.push('_');
    }
    if s.chars().count() > 64 {
        let digest = crate::hash::sha256_hex(raw.as_bytes());
        s = format!("{}_{}", s.chars().take(55).collect::<String>(), &digest[..8]);
    }
    s
}

pub fn vec_to_literal(v: &[f32]) -> String {
    let mut s = String::with_capacity(v.len() * 8 + 2);
    s.push('[');
    for (i, x) in v.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{x:.7}"));
    }
    s.push(']');
    s
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_default_profile_fingerprint_matches_manifest() {
        let p = EmbeddingProfile::local_default();
        assert_eq!(p.dim, 1024);
        assert_eq!(p.model_profile_id, "mp_default");
        assert_eq!(p.fingerprint_sha256, p.computed_fingerprint().unwrap());
        let m = p.to_manifest_json();
        assert_eq!(m["fingerprint_sha256"], serde_json::Value::String(p.fingerprint_sha256.clone()));
    }

    #[test]
    fn normalize_model_profile_id_rules() {
        assert_eq!(normalize_model_profile_id("Emb-BGE/M3"), "emb_bge_m3");
        assert_eq!(normalize_model_profile_id("123abc"), "mp_123abc");
        assert_eq!(normalize_model_profile_id(""), "mp");
        assert_eq!(normalize_model_profile_id("x"), "x_");
        let long = normalize_model_profile_id(&"a".repeat(100));
        assert!(long.chars().count() <= 64);
    }

    #[test]
    fn vec_literal_and_cosine() {
        assert_eq!(vec_to_literal(&[0.5, -0.25]), "[0.5000000,-0.2500000]");
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
    }
}

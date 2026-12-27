use std::pin::Pin;

use crate::error::{StoreError, SResult};

pub use memtrace_core::embed::{cosine_similarity, normalize_model_profile_id, vec_to_literal, EmbeddingProfile};

#[allow(clippy::type_complexity)]
pub trait EmbeddingProvider: Send + Sync {
    fn profile(&self) -> EmbeddingProfile;
    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>>;
}

/// Deterministic offline subword/hash feature-hashing embedder (L2-normalized).
/// Serves as the zero-dependency offline model profile and fallback baseline;
/// production semantic models plug in through OpenAiEmbeddingProvider.
pub struct LocalFeatureHashEmbedder {
    profile: EmbeddingProfile,
}

impl Default for LocalFeatureHashEmbedder {
    fn default() -> Self {
        Self { profile: EmbeddingProfile::local_default() }
    }
}

impl LocalFeatureHashEmbedder {
    pub fn embed_batch_sync(&self, texts: &[String]) -> Vec<Vec<f32>> {
        memtrace_core::embed_hash::embed_feature_hash(texts, self.profile.dim as usize)
    }
}

#[allow(clippy::type_complexity)]
impl EmbeddingProvider for LocalFeatureHashEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.profile.clone()
    }

    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.embed_batch_sync(texts)) })
    }
}

pub struct OpenAiEmbeddingProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    model: String,
    profile: EmbeddingProfile,
}

impl OpenAiEmbeddingProvider {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>, model: impl Into<String>, model_revision: impl Into<String>, dim: u32, profile_id: &str) -> Self {
        let model_s: String = model.into();
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        let raw_rev: String = model_revision.into();
        let rev_trim = raw_rev.trim();
        let rev_chars = rev_trim.chars().count();
        let rev_digest = if !(8..=128).contains(&rev_chars) {
            format!("sha256:{}", memtrace_core::hash::sha256_hex(format!("{}|{}", model_s, rev_trim).as_bytes()))
        } else {
            rev_trim.to_string()
        };
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            model: model_s.clone(),
            profile: EmbeddingProfile {
                model_profile_id: normalize_model_profile_id(profile_id),
                provider: "openai-compatible".into(),
                model_name: model_s,
                model_revision_digest: rev_digest,
                dim,
                distance_metric: "cosine".into(),
                normalization: "l2".into(),
                text_preprocessing_id: "memtrace-norm-v1".into(),
                fingerprint_sha256: String::new(),
            }
            .with_computed_fingerprint()
            .expect("fingerprint computed"),
        }
    }
}

#[allow(clippy::type_complexity)]
impl EmbeddingProvider for OpenAiEmbeddingProvider {
    fn profile(&self) -> EmbeddingProfile {
        self.profile.clone()
    }

    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/embeddings", self.base_url);
            let mut req = self.client.post(&url).json(&serde_json::json!({"model": self.model, "input": texts}));
            if let Some(k) = &self.api_key {
                req = req.bearer_auth(k);
            }
            let resp = req.send().await.map_err(|e| StoreError::business("MTX-EMBEDDING-UPSTREAM", e.to_string()))?;
            if !resp.status().is_success() {
                return Err(StoreError::business("MTX-EMBEDDING-UPSTREAM", format!("embedding HTTP {}", resp.status())));
            }
            let body: serde_json::Value = resp.json().await.map_err(|e| StoreError::business("MTX-EMBEDDING-UPSTREAM", e.to_string()))?;
            let data = body.get("data").and_then(|d| d.as_array()).ok_or_else(|| StoreError::business("MTX-EMBEDDING-UPSTREAM", "missing data array"))?;
            if data.len() != texts.len() {
                return Err(StoreError::business("MTX-EMBEDDING-UPSTREAM", format!("expected {} embeddings, got {}", texts.len(), data.len())));
            }
            let mut indexed: Vec<(usize, &serde_json::Value)> = Vec::with_capacity(data.len());
            for (pos, item) in data.iter().enumerate() {
                let idx = item.get("index").and_then(|v| v.as_u64()).map(|u| u as usize).unwrap_or(pos);
                indexed.push((idx, item));
            }
            indexed.sort_by_key(|(idx, _)| *idx);
            let mut out = Vec::with_capacity(indexed.len());
            for (_, item) in indexed {
                let arr = item.get("embedding").and_then(|e| e.as_array()).ok_or_else(|| StoreError::business("MTX-EMBEDDING-UPSTREAM", "missing embedding array"))?;
                let v: Vec<f32> = arr.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                if v.len() != self.profile.dim as usize {
                    return Err(StoreError::business("MTX-EMBEDDING-DIM-MISMATCH", format!("expected dim {}, got {}", self.profile.dim, v.len())));
                }
                let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if !norm.is_finite() || norm < 1e-12 {
                    return Err(StoreError::business("MTX-EMBEDDING-UPSTREAM", "non-finite or zero-norm embedding vector"));
                }
                let v_norm: Vec<f32> = if (norm - 1.0).abs() > 1e-3 { v.iter().map(|x| x / norm).collect() } else { v };
                out.push(v_norm);
            }
            Ok(out)
        })
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn matches_manifest_profile_id(s: &str) -> bool {
        let ch: Vec<char> = s.chars().collect();
        (2..=64).contains(&ch.len())
            && ch[0].is_ascii_lowercase()
            && ch[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
    }

    #[test]
    fn openai_profile_normalization_satisfies_mtrace_manifest_contract() {
        let p1 = OpenAiEmbeddingProvider::new("http://127.0.0.1:1/v1", None, "bge-m3", "bge-m3", 1024, "emb-bge-m3").profile();
        assert_eq!(p1.model_profile_id, "emb_bge_m3");
        assert!(matches_manifest_profile_id(&p1.model_profile_id));
        assert!((8..=128).contains(&p1.model_revision_digest.chars().count()));
        assert_eq!(p1.fingerprint_sha256, p1.computed_fingerprint().unwrap());
        let m = p1.to_manifest_json();
        assert_eq!(m["model_profile_id"], "emb_bge_m3");
        assert!(m["model_revision_digest"].as_str().unwrap().len() >= 8);

        let p2 = OpenAiEmbeddingProvider::new("http://other-host:8765/v1", None, "bge-m3", "bge-m3", 1024, "emb_bge_m3").profile();
        assert_eq!(p1.computed_fingerprint().unwrap(), p2.computed_fingerprint().unwrap(), "equivalent profiles must yield same fingerprint for vector reuse on import");

        let long_id = format!("Emb-{}-Custom/Profile", "X".repeat(120));
        let p_long = OpenAiEmbeddingProvider::new("http://127.0.0.1:1/v1", None, "text-embedding-3-large", "r".repeat(300), 1024, &long_id).profile();
        assert!(matches_manifest_profile_id(&p_long.model_profile_id), "normalized long id: {}", p_long.model_profile_id);
        assert!((8..=128).contains(&p_long.model_revision_digest.chars().count()));
        assert!(p_long.model_revision_digest.len() <= 128);
    }
}

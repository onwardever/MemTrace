use std::collections::HashMap;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{StoreError, SResult};
use crate::search_text::to_index_terms;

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
    pub fn computed_fingerprint(&self) -> SResult<String> {
        let arr = serde_json::json!([
            self.provider, self.model_name, self.model_revision_digest,
            self.dim, self.distance_metric, self.normalization, self.text_preprocessing_id
        ]);
        memtrace_core::hash::embedding_fingerprint(arr.as_array().expect("array"))
            .map_err(StoreError::from)
    }

    pub fn with_computed_fingerprint(mut self) -> SResult<Self> {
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
        let dim = self.profile.dim as usize;
        texts.iter().map(|t| {
            let mut vec = vec![0.0f32; dim];
            let mut counts: HashMap<String, usize> = HashMap::new();
            for term in to_index_terms(t).split_whitespace() {
                if !term.is_empty() {
                    *counts.entry(term.to_string()).or_insert(0) += 1;
                }
            }
            for (term, cnt) in counts {
                let mut hasher = Sha256::new();
                hasher.update(term.as_bytes());
                let digest = hasher.finalize();
                let idx = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) as usize % dim;
                let sign = if digest[4] & 1 == 0 { 1.0f32 } else { -1.0f32 };
                let w = (1.0 + (cnt as f32).ln()) * sign;
                vec[idx] += w;
            }
            let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-9 {
                for x in &mut vec {
                    *x /= norm;
                }
            }
            vec
        }).collect()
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
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            model: model_s.clone(),
            profile: EmbeddingProfile {
                model_profile_id: profile_id.to_string(),
                provider: "openai-compatible".into(),
                model_name: model_s,
                model_revision_digest: model_revision.into(),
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

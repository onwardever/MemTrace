use std::pin::Pin;

use serde_json::Value;

use memtrace_core::embed::EmbeddingProfile;
use memtrace_core::embed_hash::embed_feature_hash;

use crate::error::{LocalResult, PersonalError};

pub type EmbedFuture<'a> = Pin<Box<dyn std::future::Future<Output = LocalResult<Vec<Vec<f32>>>> + Send + 'a>>;

pub trait LocalEmbedder: Send + Sync {
    fn profile(&self) -> EmbeddingProfile;
    fn embed<'a>(&'a self, texts: &'a [String]) -> EmbedFuture<'a>;
}

pub struct OfflineHashEmbedder {
    profile: EmbeddingProfile,
}

impl Default for OfflineHashEmbedder {
    fn default() -> Self {
        Self { profile: EmbeddingProfile::local_default() }
    }
}

impl OfflineHashEmbedder {
    pub fn with_dim(dim: u32) -> Self {
        let mut p = EmbeddingProfile::local_default();
        p.dim = dim;
        p = p.with_computed_fingerprint().expect("fingerprint computed");
        Self { profile: p }
    }
}

pub fn l2_normalize(v: &mut [f32]) -> LocalResult<()> {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm < 1e-12 {
        return Err(PersonalError::business("MTX-EMBEDDING-UPSTREAM", "non-finite or zero-norm embedding vector"));
    }
    for x in v.iter_mut() {
        *x /= norm;
    }
    Ok(())
}

impl LocalEmbedder for OfflineHashEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.profile.clone()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> EmbedFuture<'a> {
        let dim = self.profile.dim as usize;
        Box::pin(async move { Ok(embed_feature_hash(texts, dim)) })
    }
}

pub struct OpenAiHttpEmbedder {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    model: String,
    profile: EmbeddingProfile,
}

impl OpenAiHttpEmbedder {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: &str,
        model_revision: &str,
        dim: u32,
        profile_id: &str,
    ) -> LocalResult<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| PersonalError::internal(format!("http client init failed: {e}")))?;
        let rev_trim = model_revision.trim();
        let rev_digest = if !(8..=128).contains(&rev_trim.chars().count()) {
            format!("sha256:{}", memtrace_core::hash::sha256_hex(format!("{model}|{rev_trim}").as_bytes()))
        } else {
            rev_trim.to_string()
        };
        let base = normalize_embed_base_url(base_url);
        let profile = EmbeddingProfile {
            model_profile_id: normalize_profile_id(profile_id),
            provider: "openai-compatible".into(),
            model_name: model.to_string(),
            model_revision_digest: rev_digest,
            dim,
            distance_metric: "cosine".into(),
            normalization: "l2".into(),
            text_preprocessing_id: "memtrace-norm-v1".into(),
            fingerprint_sha256: String::new(),
        }
        .with_computed_fingerprint()
        .map_err(PersonalError::from)?;
        Ok(Self { client, base_url: base, api_key, model: model.to_string(), profile })
    }
}

pub fn normalize_profile_id(raw: &str) -> String {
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
        let digest = memtrace_core::hash::sha256_hex(raw.as_bytes());
        s = format!("{}_{}", s.chars().take(55).collect::<String>(), &digest[..8]);
    }
    s
}

pub fn normalize_embed_base_url(base_url: &str) -> String {
    let t = base_url.trim().trim_end_matches('/');
    if t.ends_with("/v1") || t.contains("/v1/") {
        t.to_string()
    } else if t.is_empty() {
        "http://127.0.0.1:11434/v1".to_string()
    } else {
        format!("{t}/v1")
    }
}

impl LocalEmbedder for OpenAiHttpEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.profile.clone()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> EmbedFuture<'a> {
        Box::pin(async move {
            let url = format!("{}/embeddings", self.base_url);
            let mut last_err: Option<PersonalError> = None;
            for attempt in 0..3u32 {
                let mut req = self.client.post(&url).json(&serde_json::json!({"model": self.model, "input": texts}));
                if let Some(k) = &self.api_key {
                    if !k.is_empty() {
                        req = req.bearer_auth(k);
                    }
                }
                let send_res = req.send().await;
                match send_res {
                    Ok(resp) if resp.status().is_success() => {
                        let body: Value = resp.json().await.map_err(|e| PersonalError::business("MTX-EMBEDDING-UPSTREAM", e.to_string()))?;
                        let data = body.get("data").and_then(Value::as_array)
                            .ok_or_else(|| PersonalError::business("MTX-EMBEDDING-UPSTREAM", "missing data array"))?;
                        if data.len() != texts.len() {
                            return Err(PersonalError::business("MTX-EMBEDDING-UPSTREAM", format!("expected {} embeddings, got {}", texts.len(), data.len())));
                        }
                        let mut indexed: Vec<(usize, &Value)> = Vec::with_capacity(data.len());
                        for (pos, item) in data.iter().enumerate() {
                            let idx = item.get("index").and_then(Value::as_u64).map(|u| u as usize).unwrap_or(pos);
                            indexed.push((idx, item));
                        }
                        indexed.sort_by_key(|(i, _)| *i);
                        let mut out = Vec::with_capacity(indexed.len());
                        for (_, item) in indexed {
                            let arr = item.get("embedding").and_then(Value::as_array)
                                .ok_or_else(|| PersonalError::business("MTX-EMBEDDING-UPSTREAM", "missing embedding array"))?;
                            let mut v: Vec<f32> = arr.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                            if v.len() != self.profile.dim as usize {
                                return Err(PersonalError::business("MTX-EMBEDDING-DIM-MISMATCH", format!("expected dim {}, got {}", self.profile.dim, v.len())));
                            }
                            l2_normalize(&mut v)?;
                            out.push(v);
                        }
                        return Ok(out);
                    }
                    Ok(resp) => {
                        let st = resp.status();
                        last_err = Some(PersonalError::business("MTX-EMBEDDING-UPSTREAM", format!("embedding HTTP {st}")));
                    }
                    Err(e) => {
                        last_err = Some(PersonalError { code: "MTX-EMBEDDING-UPSTREAM".into(), message: e.to_string(), retryable: true, is_protocol: false });
                    }
                }
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(200 * (1u64 << attempt))).await;
                }
            }
            Err(last_err.unwrap_or_else(|| PersonalError::business("MTX-EMBEDDING-UPSTREAM", "embedding failed")))
        })
    }
}

pub fn floats_to_le_blob(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Computes dot product of an L2-normalized little-endian f32 BLOB and `query` without heap allocation.
/// Uses 8 independent accumulators so SIMD lanes and ILP avoid serial FP-add latency.
pub fn dot_le_blob(blob: &[u8], query: &[f32]) -> Option<f32> {
    if query.is_empty() || blob.len() != query.len().saturating_mul(4) {
        return None;
    }
    let (b4, _) = blob.as_chunks::<4>();
    let (groups, tail_b) = b4.as_chunks::<4>();
    let (qgroups, tail_q) = query.as_chunks::<4>();
    let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for (cb, cq) in groups.iter().zip(qgroups.iter()) {
        s0 += f32::from_le_bytes(cb[0]) * cq[0];
        s1 += f32::from_le_bytes(cb[1]) * cq[1];
        s2 += f32::from_le_bytes(cb[2]) * cq[2];
        s3 += f32::from_le_bytes(cb[3]) * cq[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (b, q) in tail_b.iter().zip(tail_q.iter()) {
        sum += f32::from_le_bytes(*b) * q;
    }
    Some(sum)
}

pub fn le_blob_to_floats(bytes: &[u8]) -> Option<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    Some(bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
}

#[cfg(test)]
mod dot_tests {
    use super::*;

    #[test]
    fn dot_le_blob_matches_reference_cosine() {
        let a: Vec<f32> = (0..1024).map(|i| ((i % 13) as f32 - 6.0) * 0.07).collect();
        let mut an = a.clone();
        l2_normalize(&mut an).unwrap();
        let b: Vec<f32> = (0..1024).map(|i| ((i % 7) as f32 - 3.0) * 0.05).collect();
        let mut bn = b.clone();
        l2_normalize(&mut bn).unwrap();
        let blob = floats_to_le_blob(&bn);
        let d = dot_le_blob(&blob, &an).unwrap();
        let ref_c = memtrace_core::embed::cosine_similarity(&an, &bn);
        assert!((d - ref_c).abs() < 1e-5, "d={d} ref={ref_c}");
        assert!(dot_le_blob(&blob[..100], &an).is_none());
    }
}

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use crate::search_text::to_index_terms;

/// Deterministic offline subword/hash feature hashing (L2-normalized), shared with `LocalFeatureHashEmbedder`.
pub fn embed_feature_hash(texts: &[String], dim: usize) -> Vec<Vec<f32>> {
    if dim == 0 {
        return vec![Vec::new(); texts.len()];
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_hash_is_deterministic_and_l2_normalized() {
        let texts = vec!["星桥网关熔断阈值是 0.8".to_string(), "gateway circuit breaker threshold".to_string(), "星桥网关熔断阈值是 0.8".to_string()];
        let a = embed_feature_hash(&texts, 1024);
        let b = embed_feature_hash(&texts, 1024);
        assert_eq!(a.len(), 3);
        assert_eq!(a[0], a[2], "identical text within same batch must match closely");
        for (x, y) in a[0].iter().zip(b[0].iter()) {
            assert!((x - y).abs() < 1e-6);
        }
        let norm: f32 = a[0].iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "expected unit norm, got {norm}");
        let diff: f32 = a[0].iter().zip(a[1].iter()).map(|(x, y)| (x - y).abs()).sum();
        assert!(diff > 0.01);
        assert!(embed_feature_hash(&texts, 0)[0].is_empty());
    }
}

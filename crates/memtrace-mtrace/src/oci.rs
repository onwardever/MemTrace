use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::archive::valid_package_member_path;
use crate::{MResult, StoreError};

pub const OCI_CONFIG_MEDIA_TYPE: &str = "application/vnd.memtrace.config.v1+json";
pub const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
pub const OCI_IMAGE_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";

fn sha_hex(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    hex::encode(h.finalize())
}

fn layer_media_type(path: &str) -> &'static str {
    if path.starts_with("records/") && path.ends_with(".jsonl") {
        "application/vnd.memtrace.records.v1+jsonl"
    } else if path.starts_with("vectors/") && path.ends_with(".parquet") {
        "application/vnd.memtrace.vectors.v1+parquet"
    } else if path.starts_with("blobs/") {
        "application/vnd.memtrace.blob.v1"
    } else if path.starts_with("signatures/") {
        "application/vnd.memtrace.signature.v1"
    } else {
        "application/vnd.memtrace.metadata.v1"
    }
}

pub fn write_oci_layout(files: &BTreeMap<String, Vec<u8>>, oci_dir: &Path, tag_name: &str) -> MResult<Value> {
    std::fs::create_dir_all(oci_dir.join("blobs/sha256")).map_err(|e| StoreError::internal(e.to_string()))?;
    let blob_dir = oci_dir.join("blobs/sha256");

    let write_blob = |bytes: &[u8]| -> MResult<(String, i64)> {
        let hex = sha_hex(bytes);
        let p = blob_dir.join(&hex);
        if !p.exists() {
            std::fs::write(&p, bytes).map_err(|e| StoreError::internal(e.to_string()))?;
        }
        Ok((format!("sha256:{hex}"), bytes.len() as i64))
    };

    let manifest_bytes = files.get("mtrace-manifest.json").ok_or_else(|| StoreError::internal("missing mtrace-manifest.json for OCI config"))?;
    let (cfg_digest, cfg_size) = write_blob(manifest_bytes)?;
    let config_desc = json!({
        "mediaType": OCI_CONFIG_MEDIA_TYPE,
        "digest": cfg_digest,
        "size": cfg_size,
        "annotations": {"org.opencontainers.image.title": "mtrace-manifest.json"},
    });

    let mut layers = Vec::new();
    for (rel, bytes) in files {
        if rel == "mtrace-manifest.json" {
            continue;
        }
        if !valid_package_member_path(rel) {
            return Err(StoreError::business("MT-PKG-PATH-001", format!("unsafe path '{rel}' for OCI layer")));
        }
        let (dg, sz) = write_blob(bytes)?;
        layers.push(json!({
            "mediaType": layer_media_type(rel),
            "digest": dg,
            "size": sz,
            "annotations": {"org.opencontainers.image.title": rel},
        }));
    }

    let oci_manifest = json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST_MEDIA_TYPE,
        "config": config_desc,
        "layers": layers,
        "annotations": {"org.opencontainers.image.created": chrono::Utc::now().to_rfc3339()},
    });
    let m_bytes = serde_json::to_vec(&oci_manifest).map_err(|e| StoreError::internal(e.to_string()))?;
    let (m_digest, m_size) = write_blob(&m_bytes)?;

    let idx = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [{
            "mediaType": OCI_MANIFEST_MEDIA_TYPE,
            "digest": m_digest,
            "size": m_size,
            "annotations": {"org.opencontainers.image.ref.name": tag_name},
        }]
    });
    std::fs::write(oci_dir.join("index.json"), serde_json::to_vec_pretty(&idx).unwrap_or_default())
        .map_err(|e| StoreError::internal(e.to_string()))?;
    std::fs::write(oci_dir.join("oci-layout"), b"{\"imageLayoutVersion\":\"1.0.0\"}\n")
        .map_err(|e| StoreError::internal(e.to_string()))?;
    Ok(oci_manifest)
}

fn read_blob_verified(oci_dir: &Path, desc: &Value) -> MResult<Vec<u8>> {
    let dg = desc.get("digest").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("descriptor missing digest"))?;
    let hex_part = dg.strip_prefix("sha256:").ok_or_else(|| StoreError::invalid_params("only sha256 OCI digests supported"))?;
    if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(StoreError::invalid_params("invalid OCI digest hex"));
    }
    let p = oci_dir.join("blobs/sha256").join(hex_part);
    let bytes = std::fs::read(&p).map_err(|e| StoreError::business("MTX-OCI-BLOB-MISSING", format!("OCI blob missing {hex_part}: {e}")))?;
    if sha_hex(&bytes) != hex_part {
        return Err(StoreError::business("MTX-OCI-DIGEST-MISMATCH", "OCI blob SHA-256 mismatch"));
    }
    if let Some(sz) = desc.get("size").and_then(Value::as_i64) {
        if sz != bytes.len() as i64 {
            return Err(StoreError::business("MTX-OCI-SIZE-MISMATCH", "OCI blob size mismatch"));
        }
    }
    Ok(bytes)
}

pub fn read_oci_layout(oci_dir: &Path) -> MResult<BTreeMap<String, Vec<u8>>> {
    let idx_raw = std::fs::read(oci_dir.join("index.json")).map_err(|e| StoreError::invalid_params(format!("index.json missing: {e}")))?;
    let idx: Value = serde_json::from_slice(&idx_raw).map_err(|e| StoreError::invalid_params(e.to_string()))?;
    let desc = idx.get("manifests").and_then(Value::as_array).and_then(|a| a.first())
        .ok_or_else(|| StoreError::invalid_params("OCI index has no manifests"))?;
    let m_bytes = read_blob_verified(oci_dir, desc)?;
    let m: Value = serde_json::from_slice(&m_bytes).map_err(|e| StoreError::invalid_params(e.to_string()))?;
    let cfg = m.get("config").ok_or_else(|| StoreError::invalid_params("OCI manifest missing config"))?;
    if cfg.get("mediaType").and_then(Value::as_str) != Some(OCI_CONFIG_MEDIA_TYPE) {
        return Err(StoreError::invalid_params("OCI artifact config mediaType is not memtrace v1"));
    }
    let cfg_bytes = read_blob_verified(oci_dir, cfg)?;
    let mut files = BTreeMap::new();
    files.insert("mtrace-manifest.json".to_string(), cfg_bytes);
    for layer in m.get("layers").and_then(Value::as_array).into_iter().flatten() {
        let title = layer.get("annotations").and_then(|a| a.get("org.opencontainers.image.title")).and_then(Value::as_str)
            .ok_or_else(|| StoreError::invalid_params("OCI layer missing title annotation"))?;
        if !valid_package_member_path(title) {
            return Err(StoreError::business("MT-PKG-PATH-001", format!("unsafe OCI layer title '{title}'")));
        }
        let bytes = read_blob_verified(oci_dir, layer)?;
        files.insert(title.to_string(), bytes);
    }
    Ok(files)
}

/// Push an OCI artifact to an HTTP OCI Distribution registry (POST/PUT blob uploads + PUT manifest).
pub async fn push_oci_to_registry(
    client: &reqwest::Client,
    registry_base: &str,
    repo: &str,
    reference: &str,
    oci_dir: &Path,
    bearer_token: Option<&str>,
) -> MResult<Value> {
    let idx_raw = std::fs::read(oci_dir.join("index.json")).map_err(|e| StoreError::invalid_params(e.to_string()))?;
    let idx: Value = serde_json::from_slice(&idx_raw).map_err(|e| StoreError::internal(e.to_string()))?;
    let desc = &idx["manifests"][0];
    let m_digest = desc["digest"].as_str().unwrap_or("");
    let m_hex = m_digest.trim_start_matches("sha256:");
    let m_bytes = std::fs::read(oci_dir.join("blobs/sha256").join(m_hex)).map_err(|e| StoreError::internal(e.to_string()))?;
    let m_json: Value = serde_json::from_slice(&m_bytes).map_err(|e| StoreError::internal(e.to_string()))?;

    let base = registry_base.trim_end_matches('/');
    let auth_wrap = |req: reqwest::RequestBuilder| -> reqwest::RequestBuilder {
        match bearer_token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    };

    let mut all_blobs: Vec<(String, String, i64)> = Vec::new();
    if let Some(cdg) = m_json["config"]["digest"].as_str() {
        all_blobs.push((cdg.to_string(), cdg.trim_start_matches("sha256:").to_string(), m_json["config"]["size"].as_i64().unwrap_or(0)));
    }
    for l in m_json["layers"].as_array().into_iter().flatten() {
        let dg = l["digest"].as_str().unwrap_or("").to_string();
        let sz = l["size"].as_i64().unwrap_or(0);
        all_blobs.push((dg.clone(), dg.trim_start_matches("sha256:").to_string(), sz));
    }

    for (dg, hex, _sz) in all_blobs {
        let head = auth_wrap(client.head(format!("{base}/v2/{repo}/blobs/{dg}"))).send().await;
        if let Ok(r) = head {
            if r.status().is_success() {
                continue;
            }
        }
        let start = auth_wrap(client.post(format!("{base}/v2/{repo}/blobs/uploads/")))
            .send().await.map_err(|e| StoreError::business("MTX-OCI-PUSH", format!("blob upload start failed: {e}")))?;
        if !start.status().is_success() {
            return Err(StoreError::business("MTX-OCI-PUSH", format!("blob upload start HTTP {}", start.status())));
        }
        let loc = start.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if loc.is_empty() {
            return Err(StoreError::business("MTX-OCI-PUSH", "registry did not return Location for blob upload"));
        }
        let put_url = if loc.starts_with("http://") || loc.starts_with("https://") {
            loc
        } else {
            format!("{base}{}", if loc.starts_with('/') { loc } else { format!("/{loc}") })
        };
        let blob_bytes = std::fs::read(oci_dir.join("blobs/sha256").join(&hex)).map_err(|e| StoreError::internal(e.to_string()))?;
        let sep = if put_url.contains('?') { "&" } else { "?" };
        let final_url = format!("{put_url}{sep}digest={dg}");
        let put = auth_wrap(client.put(&final_url).header("Content-Type", "application/octet-stream").body(blob_bytes))
            .send().await.map_err(|e| StoreError::business("MTX-OCI-PUSH", format!("blob PUT failed: {e}")))?;
        if !put.status().is_success() {
            return Err(StoreError::business("MTX-OCI-PUSH", format!("blob PUT returned HTTP {}", put.status())));
        }
    }

    let put_m = auth_wrap(client.put(format!("{base}/v2/{repo}/manifests/{reference}"))
        .header("Content-Type", OCI_MANIFEST_MEDIA_TYPE)
        .body(m_bytes))
        .send().await.map_err(|e| StoreError::business("MTX-OCI-PUSH", format!("manifest PUT failed: {e}")))?;
    if !put_m.status().is_success() {
        return Err(StoreError::business("MTX-OCI-PUSH", format!("manifest PUT returned HTTP {}", put_m.status())));
    }

    Ok(json!({"registry": base, "repository": repo, "reference": reference, "manifest_digest": m_digest, "pushed": true}))
}

/// Pull an OCI artifact from a registry into files map via OCI manifest + layer blobs.
pub async fn pull_oci_from_registry(
    client: &reqwest::Client,
    registry_base: &str,
    repo: &str,
    reference: &str,
    bearer_token: Option<&str>,
) -> MResult<BTreeMap<String, Vec<u8>>> {
    let base = registry_base.trim_end_matches('/');
    let wrap = |req: reqwest::RequestBuilder| match bearer_token {
        Some(t) => req.bearer_auth(t),
        None => req,
    };
    let get_m = wrap(client.get(format!("{base}/v2/{repo}/manifests/{reference}")).header("Accept", OCI_MANIFEST_MEDIA_TYPE))
        .send().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?;
    if !get_m.status().is_success() {
        return Err(StoreError::business("MTX-OCI-PULL", format!("GET manifest HTTP {}", get_m.status())));
    }
    let m: Value = get_m.json().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?;
    let fetch_blob = |dg: &str| -> reqwest::RequestBuilder {
        wrap(client.get(format!("{base}/v2/{repo}/blobs/{dg}")))
    };
    let cfg_dg = m["config"]["digest"].as_str().ok_or_else(|| StoreError::business("MTX-OCI-PULL", "manifest missing config digest"))?;
    let cfg_resp = fetch_blob(cfg_dg).send().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?;
    if !cfg_resp.status().is_success() {
        return Err(StoreError::business("MTX-OCI-PULL", format!("config blob HTTP {}", cfg_resp.status())));
    }
    let cfg_bytes = cfg_resp.bytes().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?.to_vec();
    if !sha_hex(&cfg_bytes).eq(cfg_dg.trim_start_matches("sha256:")) {
        return Err(StoreError::business("MTX-OCI-DIGEST-MISMATCH", "pulled config blob digest mismatch"));
    }
    let mut files = BTreeMap::new();
    files.insert("mtrace-manifest.json".to_string(), cfg_bytes);
    for l in m["layers"].as_array().into_iter().flatten() {
        let dg = l["digest"].as_str().unwrap_or("");
        let title = l["annotations"]["org.opencontainers.image.title"].as_str().unwrap_or("").to_string();
        if !valid_package_member_path(&title) {
            return Err(StoreError::business("MT-PKG-PATH-001", "unsafe layer title from registry"));
        }
        let r = fetch_blob(dg).send().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?;
        if !r.status().is_success() {
            return Err(StoreError::business("MTX-OCI-PULL", format!("blob {dg} HTTP {}", r.status())));
        }
        let b = r.bytes().await.map_err(|e| StoreError::business("MTX-OCI-PULL", e.to_string()))?.to_vec();
        if !sha_hex(&b).eq(dg.trim_start_matches("sha256:")) {
            return Err(StoreError::business("MTX-OCI-DIGEST-MISMATCH", "pulled layer digest mismatch"));
        }
        files.insert(title, b);
    }
    Ok(files)
}

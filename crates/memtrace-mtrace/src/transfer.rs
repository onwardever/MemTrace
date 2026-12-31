use bytes::Bytes;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::hash::{jcs_bytes, sha_tag};
use memtrace_core::types::ScopeName;
use memtrace_store::authz::AuthContext;
use memtrace_store::commits::{append_audit, commit_batch, fork_branch_internal, load_branch_meta, BranchEventSpec};
use memtrace_store::engine::{Engine, TransferHandler};
use memtrace_store::facts::upsert_embedding_row;
use memtrace_store::proc::{insert_procedure_version_tx, ProcVersionSpec};
use memtrace_store::{SResult, StoreError};

use crate::archive::{
    decompress_zstd_bounded, is_age_encrypted, is_zstd, read_dir_package, read_tar_bytes,
    write_blob_atomic, write_tar_bytes, DEFAULT_MAX_TOTAL_BYTES,
};
use crate::bundle::ExportRequest;
use crate::crypto::{age_decrypt_identities, age_decrypt_passphrase};
use crate::s3_store::{get_transfer_object, put_transfer_object};
use crate::oci::{read_oci_layout, write_oci_layout};
use crate::parquet_io::{read_vectors_parquet, VectorRow};
use crate::verify::{verify_package_files, verify_package_files_arc, TrustPolicy, VerifiedPackage};
use crate::MResult;

#[derive(Debug, Clone)]
pub struct TransferConfig {
    pub blob_dir: PathBuf,
    pub origin_namespace: String,
    pub signing_private_key_pem: Option<String>,
    pub pinned_signer_key_ids: Vec<String>,
    pub allow_unsigned_import: bool,
    pub age_passphrase: Option<String>,
    pub age_identities: Vec<String>,
    pub redaction_profile_default: String,
    pub s3: Option<memtrace_core::s3::S3Config>,
    pub plan_cache_max_bytes: u64,
    pub plan_cache_max_entries: usize,
    pub plan_cache_ttl_seconds: u64,
    pub plan_ttl_seconds: i64,
    pub transfer_allow_private_http: bool,
    pub transfer_allowed_http_hosts: Vec<String>,
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            blob_dir: PathBuf::from("./data/blobs"),
            origin_namespace: "memtrace-local-default".into(),
            signing_private_key_pem: None,
            pinned_signer_key_ids: Vec::new(),
            allow_unsigned_import: false,
            age_passphrase: None,
            age_identities: Vec::new(),
            redaction_profile_default: "none".into(),
            s3: None,
            plan_cache_max_bytes: 256 * 1024 * 1024,
            plan_cache_max_entries: 64,
            plan_cache_ttl_seconds: 1800,
            plan_ttl_seconds: 1800,
            transfer_allow_private_http: false,
            transfer_allowed_http_hosts: Vec::new(),
        }
    }
}

struct PlanCacheSlot {
    files: Arc<BTreeMap<String, Vec<u8>>>,
    bytes: usize,
    inserted_at: std::time::Instant,
    last_used: std::time::Instant,
}

pub struct TransferService {
    pub engine: Arc<Engine>,
    pub cfg: TransferConfig,
    pub http_client: reqwest::Client,
    #[allow(clippy::type_complexity)]
    plan_files_cache: Mutex<HashMap<Uuid, PlanCacheSlot>>,
    extra_pinned_keys: Mutex<Vec<String>>,
    allow_unsigned_override: Mutex<Option<bool>>,
}

impl TransferService {
    pub fn new(engine: Arc<Engine>, cfg: TransferConfig) -> Arc<Self> {
        Arc::new(Self {
            engine,
            cfg,
            http_client: reqwest::Client::new(),
            plan_files_cache: Mutex::new(HashMap::new()),
            extra_pinned_keys: Mutex::new(Vec::new()),
            allow_unsigned_override: Mutex::new(None),
        })
    }

    pub fn pin_trusted_signer(&self, key_id: &str) {
        if let Ok(mut w) = self.extra_pinned_keys.lock() {
            if !w.iter().any(|k| k == key_id) {
                w.push(key_id.to_string());
            }
        }
    }

    pub fn set_allow_unsigned_local(&self, allow: bool) {
        if let Ok(mut w) = self.allow_unsigned_override.lock() {
            *w = Some(allow);
        }
    }

    fn cache_get_plan(&self, plan_id: Uuid) -> Option<Arc<BTreeMap<String, Vec<u8>>>> {
        let now = std::time::Instant::now();
        if let Ok(mut m) = self.plan_files_cache.lock() {
            let expired = m.get(&plan_id).map(|e| now.duration_since(e.inserted_at).as_secs() >= self.cfg.plan_cache_ttl_seconds).unwrap_or(false);
            if expired {
                m.remove(&plan_id);
                return None;
            }
            if let Some(e) = m.get_mut(&plan_id) {
                e.last_used = now;
                return Some(e.files.clone());
            }
        }
        None
    }

    fn cache_put_plan(&self, plan_id: Uuid, files: Arc<BTreeMap<String, Vec<u8>>>) {
        let max_entries = self.cfg.plan_cache_max_entries;
        if max_entries == 0 {
            return;
        }
        let bytes: usize = files.values().map(|v| v.len()).sum();
        if (bytes as u64) > self.cfg.plan_cache_max_bytes {
            return;
        }
        let now = std::time::Instant::now();
        if let Ok(mut m) = self.plan_files_cache.lock() {
            m.retain(|_, e| now.duration_since(e.inserted_at).as_secs() < self.cfg.plan_cache_ttl_seconds);
            if m.remove(&plan_id).is_some() {
                // replaced below with fresh timestamps
            }
            let mut total: usize = m.values().map(|e| e.bytes).sum();
            while !m.is_empty() && (m.len() >= max_entries || (total.saturating_add(bytes) as u64) > self.cfg.plan_cache_max_bytes) {
                let victim = m.iter().min_by_key(|(_, e)| e.last_used).map(|(k, _)| *k);
                match victim.and_then(|vk| m.remove(&vk)) {
                    Some(rem) => total = total.saturating_sub(rem.bytes),
                    None => break,
                }
            }
            m.insert(plan_id, PlanCacheSlot { files, bytes, inserted_at: now, last_used: now });
        }
    }

    fn cache_remove_plan(&self, plan_id: Uuid) {
        if let Ok(mut m) = self.plan_files_cache.lock() {
            m.remove(&plan_id);
        }
    }

    pub fn plan_cache_stats_for_test(&self) -> (usize, usize) {
        if let Ok(m) = self.plan_files_cache.lock() {
            (m.len(), m.values().map(|e| e.bytes).sum())
        } else {
            (0, 0)
        }
    }

    pub async fn read_export_bytes_for_tenant(&self, tenant_id: Uuid, file_name: &str) -> MResult<Option<Vec<u8>>> {
        let key = file_name.strip_suffix(".mtrace").unwrap_or(file_name);
        if let Some(bytes) = get_transfer_object(self.engine.store.clone(), self.cfg.s3.clone(), "export".into(), tenant_id, key.to_string()).await? {
            return Ok(Some(bytes));
        }
        let local = self.cfg.blob_dir.join("exports").join(file_name);
        if let Ok(bytes) = std::fs::read(&local) {
            return Ok(Some(bytes));
        }
        Ok(None)
    }

    pub fn trust_policy(&self) -> TrustPolicy {
        let mut pinned = self.cfg.pinned_signer_key_ids.clone();
        if let Ok(extra) = self.extra_pinned_keys.lock() {
            for k in extra.iter() {
                if !pinned.contains(k) {
                    pinned.push(k.clone());
                }
            }
        }
        let allow_unsigned = self.allow_unsigned_override.lock().ok().and_then(|g| *g).unwrap_or(self.cfg.allow_unsigned_import);
        TrustPolicy { pinned_keys: pinned, allow_unsigned }
    }

    pub fn export_to_local_path(&self, bundle_files: &BTreeMap<String, Vec<u8>>, dest: &Path) -> MResult<()> {
        if dest.extension().map(|e| e == "oci").unwrap_or(false) || (dest.exists() && dest.is_dir()) {
            let manifest: Value = serde_json::from_slice(&bundle_files["mtrace-manifest.json"]).unwrap_or(json!({}));
            let tag = manifest.get("package_id").and_then(Value::as_str).unwrap_or("v1");
            write_oci_layout(bundle_files, dest, tag)?;
            return Ok(());
        }
        let tar_bytes = write_tar_bytes(bundle_files)?;
        std::fs::write(dest, tar_bytes).map_err(|e| StoreError::internal(format!("write .mtrace file {}: {e}", dest.display())))
    }

    pub fn load_files_from_local_path(&self, path: &Path) -> MResult<BTreeMap<String, Vec<u8>>> {
        if path.is_dir() {
            if path.join("oci-layout").exists() {
                return read_oci_layout(path);
            }
            let mpath = path.join("mtrace-manifest.json");
            let mbytes = std::fs::read(&mpath).map_err(|e| StoreError::invalid_params(format!("cannot read manifest in directory {}: {e}", path.display())))?;
            return read_dir_package(path, &mbytes);
        }
        let raw = std::fs::read(path).map_err(|e| StoreError::invalid_params(format!("cannot read package file {}: {e}", path.display())))?;
        self.unpack_package_bytes(&raw)
    }

    pub fn unpack_package_bytes(&self, raw: &[u8]) -> MResult<BTreeMap<String, Vec<u8>>> {
        if is_age_encrypted(raw) {
            let plain = if let Some(pass) = &self.cfg.age_passphrase {
                age_decrypt_passphrase(raw, pass)?
            } else if !self.cfg.age_identities.is_empty() {
                age_decrypt_identities(raw, &self.cfg.age_identities)?
            } else {
                return Err(StoreError::business("MTX-DECRYPT-KEY-REQUIRED", "package is age-encrypted but no age passphrase or identity configured"));
            };
            return self.unpack_package_bytes(&plain);
        }
        let tar_bytes = if is_zstd(raw) {
            decompress_zstd_bounded(raw, DEFAULT_MAX_TOTAL_BYTES)?
        } else {
            raw.to_vec()
        };
        read_tar_bytes(&tar_bytes)
    }

    async fn validate_transfer_download_url(&self, url: &str) -> MResult<()> {
        let u = reqwest::Url::parse(url).map_err(|e| StoreError::invalid_params(format!("invalid upload_url URL: {e}")))?;
        if u.scheme() != "http" && u.scheme() != "https" {
            return Err(StoreError::invalid_params("upload_url scheme must be http, https or file"));
        }
        let host_raw = u.host_str().unwrap_or("").to_string();
        let host_lc = host_raw.trim_start_matches('[').trim_end_matches(']').to_lowercase();
        if host_lc.starts_with("169.254.") || host_lc == "metadata.google.internal" || host_lc.starts_with("fe80:") {
            return Err(StoreError::business("MTX-SSRF-BLOCKED", "cloud metadata / link-local endpoint is blocked for transfer download"));
        }
        if u.scheme() == "https" {
            return crate::adapters::validate_external_endpoint(url, true, false);
        }
        // http scheme below:
        if host_lc == "localhost" || host_lc == "127.0.0.1" || host_lc == "::1" {
            return Ok(());
        }
        let port = u.port_or_known_default().unwrap_or(80);
        if let Ok(ip) = host_lc.parse::<std::net::IpAddr>() {
            if is_safe_internal_http_ip(&ip) && (self.cfg.transfer_allow_private_http || self.is_allowed_http_host(&host_lc)) {
                return Ok(());
            }
            return crate::adapters::validate_external_endpoint(url, true, false);
        }
        // Domain host: only allow plain HTTP if explicitly allowed AND DNS resolves exclusively to internal IPs.
        if self.cfg.transfer_allow_private_http || self.is_allowed_http_host(&host_lc) {
            if let Ok(addrs) = tokio::net::lookup_host((host_lc.as_str(), port)).await {
                let ips: Vec<std::net::IpAddr> = addrs.map(|sa| sa.ip()).collect();
                if !ips.is_empty() && ips.iter().all(is_safe_internal_http_ip) {
                    return Ok(());
                }
            }
        }
        crate::adapters::validate_external_endpoint(url, true, false)
    }

    fn is_allowed_http_host(&self, host_lc: &str) -> bool {
        self.cfg.transfer_allowed_http_hosts.iter().any(|h| {
            let hh = h.trim().trim_start_matches('[').trim_end_matches(']').to_lowercase();
            !hh.is_empty() && hh == host_lc
        })
    }

    async fn load_bytes_from_url_or_path(&self, url_or_path: &str, bearer_token: Option<&str>) -> MResult<Vec<u8>> {
        if let Some(p) = url_or_path.strip_prefix("file://") {
            return tokio::fs::read(p).await.map_err(|e| StoreError::invalid_params(format!("cannot read file:// URL: {e}")));
        }
        if url_or_path.starts_with("http://") || url_or_path.starts_with("https://") {
            self.validate_transfer_download_url(url_or_path).await?;
            let mut req = self.http_client.get(url_or_path);
            if let Some(tok) = bearer_token.filter(|t| !t.trim().is_empty()) {
                req = req.bearer_auth(tok);
            }
            let mut resp = req.send().await
                .map_err(|e| StoreError::business("MTX-TRANSFER-DOWNLOAD", format!("download failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(StoreError::business("MTX-TRANSFER-DOWNLOAD", format!("download HTTP {}", resp.status())));
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| StoreError::business("MTX-TRANSFER-DOWNLOAD", e.to_string()))? {
                if (buf.len() + chunk.len()) as u64 > DEFAULT_MAX_TOTAL_BYTES {
                    return Err(StoreError::business("MTX-PKG-SIZE", "downloaded package exceeds byte budget"));
                }
                buf.extend_from_slice(&chunk);
            }
            return Ok(buf);
        }
        tokio::fs::read(url_or_path).await.map_err(|e| StoreError::invalid_params(format!("cannot read local package path {url_or_path}: {e}")))
    }

    pub async fn handle(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("");
        match action {
            "export_plan" | "export" => self.handle_export(auth, input, action == "export").await,
            "import_plan" => {
                let bytes = self.read_input_package_bytes(auth, input).await?;
                self.import_plan_bytes(auth, &bytes, input, None).await
            }
            "import" => self.handle_import_execute(auth, input).await,
            _ => Err(StoreError::invalid_params(format!("unknown transfer action '{action}'"))),
        }
    }

    async fn read_input_package_bytes(&self, auth: &AuthContext, input: &Value) -> MResult<Vec<u8>> {
        let url = input.get("upload_url").and_then(Value::as_str)
            .ok_or_else(|| StoreError::invalid_params("upload_url required for import_plan via transfer tool"))?;
        let base_exports = format!("{}/v1/exports/", self.engine.config.public_base_url.trim_end_matches('/'));
        if let Some(fname) = url.strip_prefix(&base_exports).filter(|f| !f.contains('/') && !f.is_empty()) {
            let key = fname.strip_suffix(".mtrace").unwrap_or(fname);
            if let Some(bytes) = get_transfer_object(self.engine.store.clone(), self.cfg.s3.clone(), "export".into(), auth.tenant_id, key.to_string()).await? {
                return Ok(bytes);
            }
            let local = self.cfg.blob_dir.join("exports").join(fname);
            if let Ok(bytes) = std::fs::read(&local) {
                return Ok(bytes);
            }
        }
        let token = input.get("upload_bearer_token").and_then(Value::as_str);
        self.load_bytes_from_url_or_path(url, token).await
    }

    async fn export_bundle_from_input(&self, auth: &AuthContext, input: &Value) -> MResult<crate::bundle::ExportedBundle> {
        auth.require_scope(ScopeName::Export)?;
        let space_id = match input.get("space_id").and_then(Value::as_str) {
            Some(s) => Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("space_id invalid uuid"))?,
            None => return Err(StoreError::invalid_params("space_id required for transfer export")),
        };
        self.engine.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let branch_id = input.get("branch_id").and_then(Value::as_str).and_then(|b| Uuid::parse_str(b).ok());
        let from_commit_id = input.get("from_commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let to_commit_id = input.get("commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let package_kind = input.get("package_kind").and_then(Value::as_str).unwrap_or("snapshot").to_string();
        let redaction_profile = input.get("redaction_profile").and_then(Value::as_str).unwrap_or(&self.cfg.redaction_profile_default).to_string();
        let include_vectors = input.get("include_vectors").and_then(Value::as_bool).unwrap_or(true);
        let profile = self.engine.embedder.profile();

        if package_kind == "incremental" && from_commit_id.is_none() {
            return Err(StoreError::invalid_params("incremental export requires from_commit_id"));
        }

        let req = ExportRequest {
            origin_namespace: self.cfg.origin_namespace.clone(),
            package_kind,
            identity_policy: "provenance_preserve".into(),
            redaction_profile,
            include_vectors,
            pinned_model_profiles: vec![profile.to_manifest_json()],
        };

        crate::bundle::export_space_to_bundle(&self.engine, 
            auth, space_id, branch_id, from_commit_id, to_commit_id, &req,
            &self.cfg.origin_namespace, self.cfg.signing_private_key_pem.as_deref(), &self.cfg.blob_dir,
        ).await
    }

    async fn handle_export(&self, auth: &AuthContext, input: &Value, write_file: bool) -> MResult<Value> {
        let bundle = self.export_bundle_from_input(auth, input).await?;
        if !write_file {
            return Ok(json!({"status": "planned", "manifest": bundle.manifest, "report": bundle.report}));
        }
        let tar_bytes = write_tar_bytes(&bundle.files)?;
        let exports_dir = self.cfg.blob_dir.join("exports");
        std::fs::create_dir_all(&exports_dir).map_err(|e| StoreError::internal(e.to_string()))?;
        let pkg_id = bundle.manifest["package_id"].as_str().unwrap_or("").to_string();
        let out_path = exports_dir.join(format!("{pkg_id}.mtrace"));
        if let Err(e) = std::fs::write(&out_path, &tar_bytes) {
            tracing::warn!(path = %out_path.display(), error = %e, "local export cache write failed; shared export storage still written");
        }
        let pkg_sha_hex = sha_tag(&tar_bytes);
        put_transfer_object(
            self.engine.store.clone(), self.cfg.s3.clone(), "export".into(), auth.tenant_id, pkg_id.clone(), Bytes::from(tar_bytes), None,
        ).await?;

        let oci_dir = exports_dir.join(format!("{pkg_id}.oci"));
        let _ = write_oci_layout(&bundle.files, &oci_dir, "latest");

        let download_url = format!("{}/v1/exports/{}.mtrace", self.engine.config.public_base_url.trim_end_matches('/'), pkg_id);
        let mut report = bundle.report.clone();
        report["download_url"] = json!(download_url);
        report["local_path"] = json!(out_path.to_string_lossy());
        report["package_sha256"] = json!(pkg_sha_hex);
        Ok(json!({
            "status": "completed",
            "download_url": download_url,
            "manifest": bundle.manifest,
            "report": report,
        }))
    }

    pub async fn import_plan_from_path(&self, auth: &AuthContext, path: &Path, input: &Value, trust_override: Option<TrustPolicy>) -> MResult<Value> {
        let files = self.load_files_from_local_path(path)?;
        self.import_plan_files(auth, files, input, trust_override).await
    }

    pub async fn import_plan_bytes(&self, auth: &AuthContext, raw_bytes: &[u8], input: &Value, trust_override: Option<TrustPolicy>) -> MResult<Value> {
        let files = self.unpack_package_bytes(raw_bytes)?;
        self.import_plan_files(auth, files, input, trust_override).await
    }

    pub async fn import_plan_files(
        &self,
        auth: &AuthContext,
        files: BTreeMap<String, Vec<u8>>,
        input: &Value,
        trust_override: Option<TrustPolicy>,
    ) -> MResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let trust = trust_override.unwrap_or_else(|| self.trust_policy());
        let verified = verify_package_files(files, &trust)?;
        self.build_and_store_import_plan(auth, input, verified, trust).await
    }

    pub async fn import_plan_with_tool_manifest(
        &self,
        auth: &AuthContext,
        files: BTreeMap<String, Vec<u8>>,
        input: &Value,
        tool_manifest: Option<&[memtrace_core::workflow::ToolInfo]>,
    ) -> MResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let trust = self.trust_policy();
        let verified = verify_package_files(files, &trust)?;
        self.build_and_store_import_plan_inner(auth, input, verified, tool_manifest).await
    }

    async fn build_and_store_import_plan(
        &self,
        auth: &AuthContext,
        input: &Value,
        verified: VerifiedPackage,
        _trust: TrustPolicy,
    ) -> MResult<Value> {
        self.build_and_store_import_plan_inner(auth, input, verified, None).await
    }

    async fn build_and_store_import_plan_inner(
        &self,
        auth: &AuthContext,
        input: &Value,
        verified: VerifiedPackage,
        tool_manifest: Option<&[memtrace_core::workflow::ToolInfo]>,
    ) -> MResult<Value> {
        let files: Arc<BTreeMap<String, Vec<u8>>> = verified.files.clone();
        let manifest = &verified.manifest;
        let identity_policy = manifest["identity_policy"].as_str().unwrap_or("provenance_preserve");
        if identity_policy == "persona_transfer" && !auth.persona_transfer_authorized {
            return Err(StoreError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "manifest requests persona_transfer without runtime authorization"));
        }

        let source_space_id = Uuid::parse_str(manifest["source"]["space_id"].as_str().unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("manifest source.space_id invalid uuid"))?;
        let source_branch_id = Uuid::parse_str(manifest["source"]["branch_id"].as_str().unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("manifest source.branch_id invalid"))?;

        let conflict_policy = input.get("conflict_policy").and_then(Value::as_str).unwrap_or("into_new_space").to_string();
        let target_space_id: Option<Uuid> = input.get("target_space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let target_branch_id: Option<Uuid> = input.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());

        if let Some(ts) = target_space_id {
            self.engine.ensure_space_access(auth, ts, ScopeName::Write).await?;
        }

        let mut expected_base_local_seq: i64 = 0;
        let mut cas_branch_id: Option<Uuid> = target_branch_id;
        if target_space_id.is_some() && conflict_policy != "into_new_space" {
            let sid_for_base = target_space_id.unwrap_or(source_space_id);
            if cas_branch_id.is_none() {
                cas_branch_id = Some(self.engine.default_branch_of(sid_for_base).await?);
            }
            if let Some(cb) = cas_branch_id {
                expected_base_local_seq = sqlx::query_scalar::<_, i64>("SELECT head_local_seq FROM branches WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3")
                    .bind(auth.tenant_id).bind(sid_for_base).bind(cb)
                    .fetch_optional(&self.engine.store.admin_pool).await?.unwrap_or(0);
            }
        }

        let package_digest_input = json!({"package_id": manifest["package_id"], "files": manifest["files"]});
        let package_sha = sha_tag(&jcs_bytes(&package_digest_input).map_err(StoreError::from)?);
        let manifest_file_sha = sha_tag(&files["mtrace-manifest.json"]);

        let vectors_present = verified.files.keys().any(|k| k.starts_with("vectors/") && k.ends_with(".parquet"));
        let source_model_fp = manifest["embedding_models"].as_array().and_then(|a| a.first())
            .and_then(|m| m.get("fingerprint_sha256")).and_then(Value::as_str).unwrap_or("").to_string();
        let target_prof = self.engine.embedder.profile();
        let target_fp = target_prof.computed_fingerprint().map_err(|e| StoreError::invalid_params(e.to_string()))?;
        let mode_reuse = vectors_present && !source_model_fp.is_empty() && source_model_fp == target_fp;
        let rev_count = verified.records.iter().filter(|r| r["record_type"] == "assertion_revision").count();
        let reembed_items = if mode_reuse { 0 } else { rev_count };

        let mut wf_count = 0usize;
        let mut tool_step_count = 0usize;
        let mut capabilities_declared = std::collections::BTreeSet::new();
        for r in &verified.records {
            if r["record_type"] == "procedure_version" {
                if let Some(wf) = r.get("workflow").filter(|w| !w.is_null()) {
                    wf_count += 1;
                    for c in wf.get("required_capabilities").and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.get("capability").and_then(Value::as_str)) {
                        capabilities_declared.insert(c.to_string());
                    }
                    for s in wf.get("steps").and_then(Value::as_array).into_iter().flatten() {
                        if s.get("type").and_then(Value::as_str) == Some("tool_call") {
                            tool_step_count += 1;
                        }
                    }
                }
            }
        }
        let mut binding_summary = json!({
            "tool_manifest_provided": tool_manifest.is_some(),
            "workflows_count": wf_count,
            "tool_call_steps": tool_step_count,
            "capabilities_declared": capabilities_declared.into_iter().collect::<Vec<_>>(),
        });
        if let Some(tm) = tool_manifest {
            let mut per_wf = Vec::new();
            for r in &verified.records {
                if let Some(wf) = r.get("workflow").filter(|w| !w.is_null()) {
                    let s = memtrace_core::workflow::check_workflow_binding(wf, Some(tm), false);
                    per_wf.push(json!({"status": s.status.as_str(), "missing_capabilities": s.missing_capabilities, "disabled_steps": s.steps.iter().filter(|x| !x.enabled).map(|x| x.step_id.clone()).collect::<Vec<_>>()}));
                }
            }
            binding_summary["per_workflow"] = json!(per_wf);
        }

        let import_plan_id = Uuid::now_v7();
        let mut plan_doc = json!({
            "import_plan_id": import_plan_id,
            "package_kind": manifest["package_kind"],
            "source_package_sha256": package_sha,
            "source_manifest_file_sha256": manifest_file_sha,
            "origin_namespace": manifest["source"]["origin_namespace"],
            "source_space_id": source_space_id,
            "source_branch_id": source_branch_id,
            "conflict_policy": conflict_policy,
            "target_space_id": target_space_id,
            "target_branch_id": cas_branch_id,
            "expected_base_local_seq": expected_base_local_seq,
            "identity_policy": identity_policy,
            "redaction_profile": manifest["policy"]["redaction_profile"],
            "vector_restore": {
                "mode": if mode_reuse { "reuse_vectors" } else { "reembed_only" },
                "reembed_items": reembed_items,
                "llm_extract_calls": 0,
            },
            "cross_trust_skills_default_status": "candidate",
            "record_counts": record_counts_by_type(&verified.records),
            "binding_summary": binding_summary,
            "loss_report_note": "Omitted or redacted evidence details are in records/redaction_loss_report.json and manifest.dependency_closure.",
        });
        let plan_hash = sha_tag(&jcs_bytes(&plan_doc).map_err(StoreError::from)?);
        plan_doc["plan_hash"] = json!(plan_hash);

        let plan_doc_c = plan_doc.clone();
        let plan_hash_c = plan_hash.clone();
        let package_sha_c = package_sha.clone();
        self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<()> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    sqlx::query(
                        "INSERT INTO import_plans (tenant_id, import_plan_id, plan_hash, source_package_sha256, target_space_id, target_branch_id, target_base_local_seq, plan, status, created_by)
                         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, 'planned', $8)",
                    )
                    .bind(import_plan_id).bind(&plan_hash_c).bind(&package_sha_c)
                    .bind(target_space_id).bind(cas_branch_id).bind(expected_base_local_seq)
                    .bind(&plan_doc_c).bind(&auth.principal_id)
                    .execute(&mut *conn).await?;
                    Ok(())
                }).await;
                (tx, res)
            })
        }).await?;

        self.cache_put_plan(import_plan_id, files.clone());
        let tar_bytes = write_tar_bytes(files.as_ref())?;
        let plan_dir = self.cfg.blob_dir.join("plan_pkgs");
        if let Err(e) = std::fs::create_dir_all(&plan_dir) {
            tracing::warn!(dir = %plan_dir.display(), error = %e, "local plan cache dir create failed; using shared plan storage");
        } else {
            let disk_pkg = plan_dir.join(format!("{import_plan_id}.mtrace"));
            if !disk_pkg.exists() {
                if let Err(e) = std::fs::write(&disk_pkg, &tar_bytes) {
                    tracing::warn!(path = %disk_pkg.display(), error = %e, "local plan cache write failed; using shared plan storage");
                }
            }
        }
        put_transfer_object(
            self.engine.store.clone(), self.cfg.s3.clone(), "plan".into(), auth.tenant_id, import_plan_id.to_string(),
            Bytes::from(tar_bytes), Some(self.cfg.plan_ttl_seconds),
        ).await?;

        Ok(json!({
            "status": "planned",
            "import_plan_id": import_plan_id,
            "plan_hash": plan_hash,
            "report": plan_doc,
        }))
    }

    async fn handle_import_execute(&self, auth: &AuthContext, input: &Value) -> MResult<Value> {
        if input.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
            let bytes = self.read_input_package_bytes(auth, input).await?;
            let mut p = input.clone();
            p["dry_run"] = json!(false);
            let mut out = self.import_plan_bytes(auth, &bytes, &p, None).await?;
            out["status"] = json!("dry_run");
            return Ok(out);
        }
        auth.require_scope(ScopeName::Write)?;
        let plan_id_s = input.get("import_plan_id").and_then(Value::as_str)
            .ok_or_else(|| StoreError::invalid_params("import_plan_id required for non-dry-run import"))?;
        let plan_id = Uuid::parse_str(plan_id_s).map_err(|_| StoreError::invalid_params("import_plan_id must be UUID"))?;
        let input_plan_hash = input.get("plan_hash").and_then(Value::as_str)
            .ok_or_else(|| StoreError::invalid_params("plan_hash required for non-dry-run import"))?;
        self.execute_plan_by_id(auth, plan_id, input_plan_hash).await
    }

    pub async fn execute_plan_by_id(&self, auth: &AuthContext, plan_id: Uuid, input_plan_hash: &str) -> MResult<Value> {
        let row = self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<Option<(String, Value, String, f64)>> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    let r = sqlx::query("SELECT plan_hash, plan, status, EXTRACT(EPOCH FROM (clock_timestamp() - created_at))::float8 AS age_secs FROM import_plans WHERE import_plan_id=$1")
                        .bind(plan_id).fetch_optional(&mut *conn).await?;
                    match r {
                        Some(row) => Ok(Some((row.get("plan_hash"), row.get("plan"), row.get("status"), row.get("age_secs")))),
                        None => Ok(None),
                    }
                }).await;
                (tx, res)
            })
        }).await?.ok_or_else(|| StoreError::not_found("import_plan_id not found for current tenant"))?;

        let (stored_hash, plan_doc, status, age_secs) = row;
        if stored_hash != input_plan_hash {
            return Err(StoreError::business("MTX-IMPORT-PLAN-STALE", "plan_hash does not match stored import plan"));
        }
        if status == "applied" {
            if let Some(receipt) = plan_doc.get("receipt") {
                return Ok(receipt.clone());
            }
        }

        if age_secs > self.cfg.plan_ttl_seconds as f64 {
            let plan_id_c = plan_id;
            let _ = self.engine.store.run_in_tenant_tx(auth, |mut tx| {
                Box::pin(async move {
                    let r = sqlx::query("UPDATE import_plans SET status='expired', updated_at=clock_timestamp() WHERE import_plan_id=$1")
                        .bind(plan_id_c).execute(&mut *tx).await.map(|_| ());
                    (tx, r.map_err(StoreError::from))
                })
            }).await;
            self.cache_remove_plan(plan_id);
            return Err(StoreError::business("MTX-IMPORT-PLAN-EXPIRED", "import plan exceeded configured plan TTL; rerun import_plan"));
        }

        let files: Arc<BTreeMap<String, Vec<u8>>> = if let Some(f) = self.cache_get_plan(plan_id) {
            f
        } else if let Some(shared_tar) = get_transfer_object(
            self.engine.store.clone(), self.cfg.s3.clone(), "plan".into(), auth.tenant_id, plan_id.to_string(),
        ).await? {
            let arc: Arc<BTreeMap<String, Vec<u8>>> = Arc::new(read_tar_bytes(&shared_tar)?);
            self.cache_put_plan(plan_id, arc.clone());
            arc
        } else {
            let disk_pkg = self.cfg.blob_dir.join("plan_pkgs").join(format!("{plan_id}.mtrace"));
            let tar_bytes = std::fs::read(&disk_pkg).map_err(|_| StoreError::business("MTX-IMPORT-PLAN-EXPIRED", "staged package bytes not found in shared storage or local cache; rerun import_plan"))?;
            Arc::new(read_tar_bytes(&tar_bytes)?)
        };

        let verified = verify_package_files_arc(files, &self.trust_policy())?;
        let computed_pkg_sha = sha_tag(&jcs_bytes(&json!({"package_id": verified.manifest["package_id"], "files": verified.manifest["files"]})).map_err(StoreError::from)?);
        if computed_pkg_sha != plan_doc["source_package_sha256"].as_str().unwrap_or("") {
            return Err(StoreError::business("MTX-IMPORT-PLAN-STALE", "package content digest differs from ImportPlan"));
        }

        let receipt = self.run_import_staging_and_publish(auth, &plan_doc, &verified).await?;
        let receipt_json = json!({"receipt": receipt.clone()});
        self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
            Box::pin(async move {
                let res: SResult<()> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    sqlx::query("UPDATE import_plans SET status='applied', updated_at=clock_timestamp(), plan = plan || $2::jsonb WHERE import_plan_id=$1")
                        .bind(plan_id).bind(&receipt_json).execute(&mut *conn).await?;
                    Ok(())
                }).await;
                (tx, res)
            })
        }).await?;
        self.cache_remove_plan(plan_id);
        Ok(receipt)
    }

    async fn run_import_staging_and_publish(&self, auth: &AuthContext, plan: &Value, pkg: &VerifiedPackage) -> MResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let origin_ns = plan["origin_namespace"].as_str().unwrap_or("memtrace-import").to_string();
        let source_space_id = Uuid::parse_str(plan["source_space_id"].as_str().unwrap_or(""))
            .map_err(|_| StoreError::internal("plan source_space_id invalid"))?;
        let source_branch_id = Uuid::parse_str(plan["source_branch_id"].as_str().unwrap_or(""))
            .map_err(|_| StoreError::internal("plan source_branch_id invalid"))?;
        let conflict_policy = plan["conflict_policy"].as_str().unwrap_or("into_new_space").to_string();
        let plan_hash = plan["plan_hash"].as_str().unwrap_or("").to_string();
        let plan_id = Uuid::parse_str(plan["import_plan_id"].as_str().unwrap_or(""))
            .map_err(|_| StoreError::internal("plan import_plan_id invalid"))?;
        let manifest_sha = sha_tag(&pkg.files["mtrace-manifest.json"]);

        if pkg.manifest["identity_policy"].as_str() == Some("persona_transfer") && !auth.persona_transfer_authorized {
            return Err(StoreError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "persona_transfer not authorized"));
        }

        // 1. Target container (space + branch).
        let (target_space_id, target_branch_id, baseline_local_seq) =
            self.resolve_target_container(auth, plan, &origin_ns, source_space_id, &conflict_policy).await?;

        // 2. Content-addressed blobs written before DB staging.
        for (rel, bytes) in &pkg.blobs {
            if let Some(hex) = rel.strip_prefix("blobs/sha256/") {
                put_transfer_object(
                    self.engine.store.clone(), self.cfg.s3.clone(), "blob".into(), auth.tenant_id, hex.to_string(), Bytes::from(bytes.clone()), None,
                ).await?;
                if let Err(e) = write_blob_atomic(&self.cfg.blob_dir, hex, bytes) {
                    tracing::warn!(blob = %hex, error = %e, "local blob cache write failed; shared blob storage already persisted");
                }
            }
        }

        // 3. Resume or create import_batches staging header.
        let effective_batch_id = match self.find_batch_by_plan(auth, target_space_id, &plan_hash).await? {
            Some((bid, st)) if st != "published" => bid,
            Some(_) => return self.build_existing_receipt(auth, target_space_id, plan_id, &plan_hash).await,
            None => {
                let bid = Uuid::now_v7();
                let ph_ins = plan_hash.clone();
                let mh_ins = manifest_sha.clone();
                self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
                    Box::pin(async move {
                        let res: SResult<()> = (async {
                            let conn: &mut PgConnection = &mut tx;
                            sqlx::query(
                                "INSERT INTO import_batches (tenant_id, space_id, batch_id, plan_hash, target_branch_id, state, total_parts, completed_parts, manifest_sha256)
                                 VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'staging', 4, 0, $5)",
                            )
                            .bind(target_space_id).bind(bid).bind(&ph_ins).bind(target_branch_id).bind(&mh_ins)
                            .execute(&mut *conn).await?;
                            Ok(())
                        }).await;
                        (tx, res)
                    })
                }).await?;
                bid
            }
        };

        // 4. Pre-register stable ID mappings and stage reference tables (no branch events!).
        self.stage_reference_mappings_and_entities(auth, target_space_id, &origin_ns, source_space_id, &pkg.records).await?;
        let completed_parts = self.stage_content_batches(auth, target_space_id, effective_batch_id, &origin_ns, source_space_id, &pkg.records).await?;
        let _ = completed_parts;

        self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<()> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    sqlx::query("UPDATE import_plans SET status='running', updated_at=clock_timestamp() WHERE import_plan_id=$1")
                        .bind(plan_id).execute(&mut *conn).await?;
                    Ok(())
                }).await;
                (tx, res)
            })
        }).await?;

        // 5. Compute vectors outside publish tx (reuse from parquet or reembed only; llm_extract_calls always 0).
        let (vec_rows, vec_mode, reembed_count, pq_source_fp) =
            self.prepare_vectors(auth, target_space_id, &origin_ns, source_space_id, pkg, &conflict_policy).await?;

        // Build final latest branch-history state per source assertion_id.
        let mut latest_by_aid: HashMap<Uuid, (Option<Uuid>, String, i64)> = HashMap::new();
        for r in &pkg.records {
            if r["record_type"] == "branch_history_entry" {
                let bid_match = r["branch_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(source_branch_id);
                if !bid_match {
                    continue;
                }
                if let Ok(aid) = Uuid::parse_str(r["assertion_id"].as_str().unwrap_or("")) {
                    let lf = r["local_seq_from"].as_i64().unwrap_or(0);
                    let st = r["state"].as_str().unwrap_or("active").to_string();
                    let rid = r.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    let replace = match latest_by_aid.get(&aid) {
                        Some((_, _, prev_lf)) => lf >= *prev_lf,
                        None => true,
                    };
                    if replace {
                        latest_by_aid.insert(aid, (rid, st, lf));
                    }
                }
            }
        }
        if latest_by_aid.is_empty() {
            for r in &pkg.records {
                if r["record_type"] == "assertion_revision" {
                    let st = r.get("status").and_then(Value::as_str).unwrap_or("active").to_string();
                    if st != "candidate" {
                        if let (Ok(aid), Some(rid)) = (Uuid::parse_str(r["assertion_id"].as_str().unwrap_or("")), r.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok())) {
                            latest_by_aid.insert(aid, (Some(rid), st, 0));
                        }
                    }
                }
            }
        }

        // Load id_map from origin_identity_map via admin pool (explicit tenant filter).
        let map_rows = sqlx::query("SELECT source_id, target_id FROM origin_identity_map WHERE tenant_id=$1 AND origin_namespace=$2 AND source_space_id=$3")
            .bind(auth.tenant_id).bind(&origin_ns).bind(source_space_id)
            .fetch_all(&self.engine.store.admin_pool).await?;
        let mut id_map: HashMap<Uuid, Uuid> = HashMap::new();
        for r in &map_rows {
            id_map.insert(r.get("source_id"), r.get("target_id"));
        }

        let records_c = pkg.records.clone();
        let cp_c = conflict_policy.clone();
        let plan_hash_c = plan_hash.clone();
        let plan_id_c = plan_id;
        let origin_ns_c = origin_ns.clone();
        let source_space_c = source_space_id;

let vec_mode_in = vec_mode.clone();
        let (commit_id, space_seq, published_count, conflict_skips) = self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
            Box::pin(async move {
                let res: SResult<(Uuid, i64, usize, usize)> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    let batch_row = sqlx::query("SELECT state, target_commit_id FROM import_batches WHERE space_id=$1 AND batch_id=$2 FOR UPDATE")
                        .bind(target_space_id).bind(effective_batch_id).fetch_one(&mut *conn).await?;
                    if batch_row.get::<String, _>("state") == "published" {
                        let cid: Option<Uuid> = batch_row.try_get("target_commit_id")?;
                        return Ok((cid.unwrap_or_else(Uuid::nil), 0, 0, 0));
                    }

                    let bm = load_branch_meta(conn, target_space_id, target_branch_id).await?;
                    // Verify plan CAS on target branch head_local_seq.
                    let expected_ls = if baseline_local_seq >= 0 { baseline_local_seq } else { bm.head_local_seq };
                    if bm.head_local_seq != expected_ls {
                        return Err(StoreError::business("MTX-IMPORT-PLAN-STALE", format!("target branch head_local_seq changed (expected {expected_ls}, current {})", bm.head_local_seq)));
                    }

                    let mut events: Vec<BranchEventSpec> = Vec::new();
                    for (src_aid, (src_rid, st, _)) in &latest_by_aid {
                        let tgt_aid = id_map.get(src_aid).copied().unwrap_or(*src_aid);
                        if st == "retracted" || st == "superseded" {
                            events.push(BranchEventSpec { assertion_id: tgt_aid, revision_id: None, state: "retracted".into() });
                            continue;
                        }
                        if let Some(sr) = src_rid {
                            let mapped_r = id_map.get(sr).copied().unwrap_or(*sr);
                            let pub_st = if st == "disputed" { "contested".to_string() } else { st.clone() };
                            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assertion_revisions WHERE space_id=$1 AND revision_id=$2)")
                                .bind(target_space_id).bind(mapped_r).fetch_one(&mut *conn).await?;
                            if exists {
                                events.push(BranchEventSpec { assertion_id: tgt_aid, revision_id: Some(mapped_r), state: pub_st });
                            }
                        }
                    }

                    let conflict_skips = 0usize;
                    if cp_c == "fail_on_conflict" && !events.is_empty() {
                        // Fail if publishing to an existing branch that already has visible facts (except into_new_branch fresh branch).
                        let existing = query_visible_facts(conn, target_space_id, target_branch_id, bm.head_local_seq, Utc::now(), false, &[], &[]).await?;
                        if !existing.is_empty() {
                            
                            return Err(StoreError::business("MTX-IMPORT-CONFLICT", "fail_on_conflict policy aborted publish on non-empty target branch"));
                        }
                    }

                    let published_count = events.len();
                    let commit = commit_batch(
                        conn, target_space_id, target_branch_id, &auth.principal_id, &auth.agent_id,
                        "atomic import publish", &format!("import:{plan_id_c}"), None,
                        "import.publish", &json!({"import_plan_id": plan_id_c, "batch_id": effective_batch_id, "plan_hash": plan_hash_c}), &events,
                    ).await?;

                    // Publish search_documents for staged episodes & revisions now (same tx as branch events).
                    let ep_staged = sqlx::query("SELECT episode_id, content->>'inline_text' AS txt FROM episodes WHERE space_id=$1 AND import_batch_id=$2 AND erased_at IS NULL")
                        .bind(target_space_id).bind(effective_batch_id).fetch_all(&mut *conn).await?;
                    for r in &ep_staged {
                        let txt: Option<String> = r.try_get("txt")?;
                        let body = memtrace_store::search_text::to_index_terms(&txt.unwrap_or_default());
                        let epid: Uuid = r.get("episode_id");
                        sqlx::query("INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body) VALUES (memtrace_ticket_tenant(), $1, 'episode', $2, $3) ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body=EXCLUDED.body, updated_at=clock_timestamp()")
                            .bind(target_space_id).bind(epid).bind(body).execute(&mut *conn).await?;
                        memtrace_store::facts::record_branch_episode(conn, target_space_id, target_branch_id, epid, commit.local_seq).await?;
                    }
                    let rev_staged = sqlx::query("SELECT revision_id, assertion_statement FROM assertion_revisions WHERE space_id=$1 AND import_batch_id=$2")
                        .bind(target_space_id).bind(effective_batch_id).fetch_all(&mut *conn).await?;
                    for r in &rev_staged {
                        let st: String = r.try_get("assertion_statement")?;
                        let body = memtrace_store::search_text::to_index_terms(&st);
                        sqlx::query("INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body) VALUES (memtrace_ticket_tenant(), $1, 'assertion_revision', $2, $3) ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body=EXCLUDED.body, updated_at=clock_timestamp()")
                            .bind(target_space_id).bind(r.get::<Uuid, _>("revision_id")).bind(body).execute(&mut *conn).await?;
                    }

                    // Insert evidence_links (verified hashes already checked in verify_package; span null for redacted/erased).
                    for r in &records_c {
                        if r["record_type"] != "evidence_link" {
                            continue;
                        }
                        let src_rev = Uuid::parse_str(r["revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                        let src_ep = Uuid::parse_str(r["episode_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                        let ev_id = Uuid::parse_str(r["evidence_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                        let tr = id_map.get(&src_rev).copied().unwrap_or(src_rev);
                        let te = id_map.get(&src_ep).copied().unwrap_or(src_ep);
                        let rev_vis: bool = events.iter().any(|e| e.revision_id == Some(tr));
                        if !rev_vis {
                            // Only link evidence for revisions that exist in target; safe to insert all mapped revisions.
                            let rev_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assertion_revisions WHERE space_id=$1 AND revision_id=$2)")
                                .bind(target_space_id).bind(tr).fetch_one(&mut *conn).await?;
                            if !rev_exists { continue; }
                        }
                        let ep_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM episodes WHERE space_id=$1 AND episode_id=$2)")
                            .bind(target_space_id).bind(te).fetch_one(&mut *conn).await?;
                        if !ep_exists { continue; }
                        memtrace_store::facts::record_branch_episode(conn, target_space_id, target_branch_id, te, commit.local_seq).await?;
                        sqlx::query(
                            "INSERT INTO evidence_links (tenant_id, space_id, evidence_id, revision_id, episode_id, role, span_start, span_end, quote_sha256)
                             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
                        )
                        .bind(target_space_id).bind(ev_id).bind(tr).bind(te).bind(r["role"].as_str().unwrap_or("supports"))
                        .bind(r.get("span_start").and_then(Value::as_i64)).bind(r.get("span_end").and_then(Value::as_i64))
                        .bind(r.get("quote_sha256").and_then(Value::as_str))
                        .execute(&mut *conn).await?;
                    }

                    // Revision links (only if both mapped revisions exist in target).
                    for r in &records_c {
                        if r["record_type"] != "revision_link" {
                            continue;
                        }
                        let fr_s = Uuid::parse_str(r["from_revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                        let tr_s = Uuid::parse_str(r["to_revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                        let fr = id_map.get(&fr_s).copied().unwrap_or(fr_s);
                        let to = id_map.get(&tr_s).copied().unwrap_or(tr_s);
                        if fr == to {
                            continue;
                        }
                        let f_ok: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assertion_revisions WHERE space_id=$1 AND revision_id=$2)")
                            .bind(target_space_id).bind(fr).fetch_one(&mut *conn).await?;
                        let t_ok: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assertion_revisions WHERE space_id=$1 AND revision_id=$2)")
                            .bind(target_space_id).bind(to).fetch_one(&mut *conn).await?;
                        if f_ok && t_ok {
                            sqlx::query("INSERT INTO revision_links (tenant_id, space_id, from_revision_id, to_revision_id, link_type, created_by) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5) ON CONFLICT DO NOTHING")
                                .bind(target_space_id).bind(fr).bind(to).bind(r["link_type"].as_str().unwrap_or("SUPERSEDES")).bind(&auth.principal_id)
                                .execute(&mut *conn).await?;
                        }
                    }

                    // Procedures (cross-trust imported skills default to candidate).
                    for r in &records_c {
                        if r["record_type"] != "procedure_version" {
                            continue;
                        }
                        let pid_src = Uuid::parse_str(r["procedure_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                        let mapped_pid = id_map.get(&pid_src).copied().unwrap_or(pid_src);
                        let (vd_from, vd_to) = parse_valid_interval(&r["valid_during"]);
                        let skill_manifest = r.get("skill_files").and_then(Value::as_array).map(|arr| {
                            json!({"files": arr, "compatibility": r.get("compatibility").cloned().unwrap_or(json!("agent-skills-v1"))})
                        });
                        let derived_rev_ids: Vec<Uuid> = r.get("derived_from_revision_ids").and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).filter_map(|s| Uuid::parse_str(s).ok()).filter_map(|u| id_map.get(&u).copied()).collect())
                            .unwrap_or_default();
                        let derived_ep_ids: Vec<Uuid> = r.get("derived_from_episode_ids").and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).filter_map(|s| Uuid::parse_str(s).ok()).filter_map(|u| id_map.get(&u).copied()).collect())
                            .unwrap_or_default();
                        let live_drv_ep: i64 = if derived_ep_ids.is_empty() {
                            0
                        } else {
                            sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL AND episode_id = ANY($2::uuid[])")
                                .bind(target_space_id).bind(&derived_ep_ids).fetch_one(&mut *conn).await?
                        };
                        let import_status = memtrace_core::erasure::imported_procedure_status(
                            r["status"].as_str().unwrap_or("candidate"),
                            !derived_ep_ids.is_empty() && live_drv_ep < derived_ep_ids.len() as i64,
                        );
                        let spec = ProcVersionSpec {
                            procedure_id: mapped_pid,
                            name: r["name"].as_str().unwrap_or("imported-skill").to_string(),
                            display_description: r["display_description"].as_str().unwrap_or("Imported procedure (candidate)").to_string(),
                            kind: r["kind"].as_str().unwrap_or("rule").to_string(),
                            status: import_status.to_string(),
                            risk_tier: r["risk_tier"].as_str().unwrap_or("read_only").to_string(),
                            origin_trust_tier: r["origin_trust_tier"].as_str().unwrap_or("external_untrusted").to_string(),
                            target_role: r["target_role"].as_str().unwrap_or("any").to_string(),
                            scope: r.get("scope").cloned().unwrap_or(json!({})),
                            rule: r.get("rule").cloned().filter(|v| !v.is_null()),
                            workflow: r.get("workflow").cloned().filter(|v| !v.is_null()),
                            skill_manifest,
                            derived_from_revision_ids: derived_rev_ids,
                            derived_from_episode_ids: derived_ep_ids,
                            activation: None,
                            valid_from: vd_from.unwrap_or_else(Utc::now),
                            valid_to: vd_to,
                        };
                        insert_procedure_version_tx(conn, target_space_id, &spec, &auth.principal_id).await?;
                    }

                    // Context blocks upsert inside publish tx.
                    for r in &records_c {
                        if r["record_type"] != "context_block" {
                            continue;
                        }
                        let bsrc = Uuid::parse_str(r["block_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                        let bid = id_map.get(&bsrc).copied().unwrap_or(bsrc);
                        let token_limit = r["token_limit"].as_i64().unwrap_or(512).clamp(1, 32768);
                        sqlx::query(
                            "INSERT INTO context_blocks (tenant_id, space_id, block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version)
                             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, 1)
                             ON CONFLICT (tenant_id, space_id, block_id) DO NOTHING",
                        )
                        .bind(target_space_id).bind(bid).bind(r["scope"].as_str().unwrap_or("space"))
                        .bind(r.get("session_id").and_then(Value::as_str)).bind(r["label"].as_str().unwrap_or("block"))
                        .bind(r["content"].as_str().unwrap_or("").chars().take(32000).collect::<String>())
                        .bind(token_limit as i32).bind(r["pinned"].as_bool().unwrap_or(false)).bind(r["write_policy"].as_str().unwrap_or("agents_with_grant"))
                        .execute(&mut *conn).await?;
                    }

                    // Observations with covered_commit_id from this import commit.
                    for r in &records_c {
                        if r["record_type"] != "observation_revision" {
                            continue;
                        }
                        let osrc = Uuid::parse_str(r["observation_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                        let oid = id_map.get(&osrc).copied().unwrap_or(osrc);
                        let sup: Vec<Uuid> = r["supporting_revision_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
                            .filter_map(|s| Uuid::parse_str(s).ok()).filter_map(|u| id_map.get(&u).copied()).collect();
                        let con: Vec<Uuid> = r["contradicting_revision_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
                            .filter_map(|s| Uuid::parse_str(s).ok()).filter_map(|u| id_map.get(&u).copied()).collect();
                        let roots: Vec<Uuid> = r["root_episode_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
                            .filter_map(|s| Uuid::parse_str(s).ok()).filter_map(|u| id_map.get(&u).copied()).collect();
                        let (vf, vt) = parse_valid_interval(&r["valid_during"]);
                        let ver: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(version_seq), 0) + 1 FROM observations WHERE space_id=$1 AND observation_id=$2")
                            .bind(target_space_id).bind(oid).fetch_one(&mut *conn).await?;
                        sqlx::query(
                            "INSERT INTO observations (tenant_id, space_id, observation_id, version_seq, revision_id, statement, supporting_revision_ids, contradicting_revision_ids, root_episode_ids, root_proof_count, confidence, valid_from, valid_to, status, covered_commit_id)
                             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
                        )
                        .bind(target_space_id).bind(oid).bind(ver).bind(sup.first().copied().unwrap_or(commit.commit_id))
                        .bind(r["statement"].as_str().unwrap_or("")).bind(&sup).bind(&con).bind(&roots)
                        .bind(roots.len() as i32).bind(r["confidence"].as_f64().unwrap_or(0.5))
                        .bind(vf.unwrap_or_else(Utc::now)).bind(vt).bind(r["status"].as_str().unwrap_or("active")).bind(commit.commit_id)
                        .execute(&mut *conn).await?;
                    }

                    // Vectors (mapped item IDs, zero LLM extraction calls).
                    for vr in &vec_rows {
                        if let Some(mapped_id) = id_map.get(&vr.source_item_id) {
                            upsert_embedding_row(conn, target_space_id, &self.engine.embedder.profile().model_profile_id, &vr.rep_kind, *mapped_id, &format!("import-vec-{}", vr.source_item_id), &vr.values, &vr.source_item_kind).await?;
                        }
                    }

                    sqlx::query("UPDATE import_batches SET state='published', completed_parts=total_parts, target_commit_id=$3, updated_at=clock_timestamp() WHERE space_id=$1 AND batch_id=$2")
                        .bind(target_space_id).bind(effective_batch_id).bind(commit.commit_id).execute(&mut *conn).await?;
                    append_audit(conn, "import.publish", Some(target_space_id), "import_batch", &effective_batch_id.to_string(), "published", &json!({"import_plan_id": plan_id_c, "vector_mode": vec_mode_in, "reembed_count": reembed_count, "llm_extract_calls": 0})).await?;

                    let _ = (origin_ns_c, source_space_c);
                    Ok((commit.commit_id, commit.space_seq, published_count, conflict_skips))
                }).await;
                (tx, res)
            })
        }).await?;

        let (vector_mode_str, reembed_items_report, _f) = (vec_mode, reembed_count, pq_source_fp);
        let revert_commit_id = commit_id;
        Ok(json!({
            "status": "completed",
            "import_plan_id": plan_id,
            "plan_hash": plan_hash,
            "report": {
                "target_space_id": target_space_id,
                "target_branch_id": target_branch_id,
                "target_commit_id": commit_id,
                "import_commit_id": commit_id,
                "space_seq": space_seq,
                "published_assertion_events": published_count,
                "conflict_skips": conflict_skips,
                "vector_restore": {
                    "mode": vector_mode_str,
                    "reembed_items": reembed_items_report,
                    "llm_extract_calls": 0,
                },
                "skills_imported_status": "candidate",
                "revert_via": {"action": "revert", "commit_id": revert_commit_id},
                "revert_commit_id": revert_commit_id,
            }
        }))
    }

    async fn resolve_target_container(
        &self,
        auth: &AuthContext,
        plan: &Value,
        origin_ns: &str,
        source_space_id: Uuid,
        conflict_policy: &str,
    ) -> MResult<(Uuid, Uuid, i64)> {
        // Find or allocate target space via origin_identity_map for source space_id.
        let existing_map: Option<(Uuid, Uuid)> = self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<Option<(Uuid, Uuid)>> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    let r = sqlx::query("SELECT target_id, space_id FROM origin_identity_map WHERE origin_namespace=$1 AND source_space_id=$2 AND source_id=$2 LIMIT 1")
                        .bind(origin_ns).bind(source_space_id).fetch_optional(&mut *conn).await?;
                    Ok(r.map(|row| (row.get("target_id"), row.get("space_id"))))
                }).await;
                (tx, res)
            })
        }).await?;

        let explicit_target_space = plan.get("target_space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());

        let target_space_id: Uuid = if conflict_policy != "into_new_space" && explicit_target_space.is_some() {
            explicit_target_space.unwrap_or(source_space_id)
        } else if let Some((mapped_space, _)) = existing_map {
            // Reuse mapped target space if it exists.
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spaces WHERE tenant_id=$1 AND space_id=$2)")
                .bind(auth.tenant_id).bind(mapped_space).fetch_one(&self.engine.store.admin_pool).await?;
            if exists { mapped_space } else { self.create_space_at(auth, mapped_space).await? }
        } else if let Some(ts) = explicit_target_space {
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spaces WHERE tenant_id=$1 AND space_id=$2)")
                .bind(auth.tenant_id).bind(ts).fetch_one(&self.engine.store.admin_pool).await?;
            if exists { ts } else { self.create_space_at(auth, ts).await? }
        } else {
            self.create_space_at(auth, Uuid::now_v7()).await?
        };

        // Persist explicit mapping for source space UUID -> target space UUID.
        self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<()> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    sqlx::query("INSERT INTO origin_identity_map (tenant_id, space_id, origin_namespace, source_space_id, source_id, target_id, item_kind) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $3, $4, 'space') ON CONFLICT (tenant_id, origin_namespace, source_space_id, source_id) DO NOTHING")
                        .bind(target_space_id).bind(origin_ns).bind(source_space_id).bind(target_space_id)
                        .execute(&mut *conn).await?;
                    Ok(())
                }).await;
                (tx, res)
            })
        }).await?;

        // Target branch selection.
        let default_bid = self.engine.default_branch_of(target_space_id).await?;
        let plan_base_ls = plan.get("expected_base_local_seq").and_then(Value::as_i64).unwrap_or(0);

        if conflict_policy == "into_new_branch" {
            // Create (or reuse on resume) a branch dedicated to this import plan.
            let pname = plan["import_plan_id"].as_str().unwrap_or("plan");
            let suffix: String = pname.chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect();
            let bname = format!("import-{suffix}");
            let existing_bid: Option<Uuid> = self.store_find_branch_by_name(auth, target_space_id, &bname).await?;
            if let Some(bid) = existing_bid {
                return Ok((target_space_id, bid, self.current_branch_head_ls(auth, target_space_id, bid).await?));
            }
            let parent_branch = plan.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or(default_bid);
            let parent_cur_head = self.current_branch_head_ls(auth, target_space_id, parent_branch).await?;
            let author = auth.principal_id.clone();
            let agent = auth.agent_id.clone();
            let bn = bname.clone();
            let (new_b, c) = self.engine.store.run_in_tenant_tx(auth, |mut tx| {
                Box::pin(async move {
                    let res: SResult<(Uuid, memtrace_store::commits::CommitOutcome)> = (async {
                        let conn: &mut PgConnection = &mut tx;
                        fork_branch_internal(conn, target_space_id, parent_branch, Some(parent_cur_head), &bn, &author, &agent).await
                    }).await;
                    (tx, res)
                })
            }).await?;
            let _ = plan_base_ls;
            return Ok((target_space_id, new_b, c.local_seq));
        }

        // Default: import into target branch specified or default branch, with CAS baseline.
        let tb = plan.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or(default_bid);
        let cur_ls = self.current_branch_head_ls(auth, target_space_id, tb).await?;
        let base_ls = if conflict_policy == "into_new_space" { cur_ls } else { plan_base_ls.max(0).min(cur_ls) };
        Ok((target_space_id, tb, base_ls))
    }

    async fn create_space_at(&self, auth: &AuthContext, space_id: Uuid) -> MResult<Uuid> {
        // Reuse public create_space when id differs? We need exact id for mapping: create via create_space then map target space? Simpler use Engine create_space and return its id (mapping points to returned id anyway!).
        let sp = self.engine.create_space(auth, "shared_brain", &json!({"imported": true})).await?;
        let sid = Uuid::parse_str(sp["space_id"].as_str().unwrap_or("")).unwrap_or(space_id);
        let _ = space_id;
        Ok(sid)
    }

    async fn current_branch_head_ls(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid) -> MResult<i64> {
        let v = sqlx::query_scalar::<_, i64>("SELECT head_local_seq FROM branches WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3")
            .bind(auth.tenant_id).bind(space_id).bind(branch_id)
            .fetch_optional(&self.engine.store.admin_pool).await?.unwrap_or(0);
        Ok(v)
    }

    async fn store_find_branch_by_name(&self, auth: &AuthContext, space_id: Uuid, name: &str) -> MResult<Option<Uuid>> {
        sqlx::query_scalar("SELECT branch_id FROM branches WHERE tenant_id=$1 AND space_id=$2 AND name=$3")
            .bind(auth.tenant_id).bind(space_id).bind(name)
            .fetch_optional(&self.engine.store.admin_pool).await.map_err(StoreError::from)
    }

    async fn find_batch_by_plan(&self, auth: &AuthContext, space_id: Uuid, plan_hash: &str) -> MResult<Option<(Uuid, String)>> {
        let ph = plan_hash.to_string();
        self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
            Box::pin(async move {
                let res: SResult<Option<(Uuid, String)>> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    let r = sqlx::query("SELECT batch_id, state FROM import_batches WHERE space_id=$1 AND plan_hash=$2 ORDER BY created_at DESC LIMIT 1")
                        .bind(space_id).bind(&ph).fetch_optional(&mut *conn).await?;
                    Ok(r.map(|row| (row.get("batch_id"), row.get("state"))))
                }).await;
                (tx, res)
            })
        }).await
    }

    async fn build_existing_receipt(&self, _auth: &AuthContext, space_id: Uuid, plan_id: Uuid, plan_hash: &str) -> MResult<Value> {
        Ok(json!({"status": "completed", "import_plan_id": plan_id, "plan_hash": plan_hash, "report": {"target_space_id": space_id, "idempotent_replay": true}}))
    }

    async fn stage_reference_mappings_and_entities(&self, auth: &AuthContext, target_space_id: Uuid, origin_ns: &str, source_space_id: Uuid, records: &[Value]) -> MResult<()> {
        // Pre-register all logical UUID IDs into origin_identity_map (idempotent ON CONFLICT) inside batched tenant txs.
        let mut pairs: Vec<(Uuid, &'static str)> = Vec::new();
        for r in records {
            let rt = r.get("record_type").and_then(Value::as_str).unwrap_or("");
            let keys: &[&str] = match rt {
                "entity" => &["entity_id"],
                "episode" => &["episode_id"],
                "assertion_revision" => &["revision_id", "assertion_id"],
                "branch" => &["branch_id"],
                "commit" => &["commit_id"],
                "procedure_version" => &["procedure_id", "procedure_version_id"],
                "observation_revision" => &["observation_id"],
                "context_block" => &["block_id"],
                _ => &[],
            };
            for k in keys {
                if let Some(u) = r.get(*k).and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                    pairs.push((u, k));
                }
            }
            // Reference-only UUIDs (object entity_id, branch parent, commit parent) that appear in closure records are already included.
        }

        for chunk in pairs.chunks(300) {
            let chunk_vec = chunk.to_vec();
            let ns = origin_ns.to_string();
            self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
                Box::pin(async move {
                    let res: SResult<()> = (async {
                        let conn: &mut PgConnection = &mut tx;
                        for (src_id, kind) in &chunk_vec {
                            map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, *src_id, kind).await?;
                        }
                        Ok(())
                    }).await;
                    (tx, res)
                })
            }).await?;
        }

        // Stage entities + predicates + slots (reference tables only).
        let ent_recs: Vec<Value> = records.iter().filter(|r| r["record_type"] == "entity").cloned().collect();
        for chunk in ent_recs.chunks(200) {
            let ch = chunk.to_vec();
            let ns = origin_ns.to_string();
            self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
                Box::pin(async move {
                    let res: SResult<()> = (async {
                        let conn: &mut PgConnection = &mut tx;
                        for r in &ch {
                            let src_eid = Uuid::parse_str(r["entity_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                            let eid = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, src_eid, "entity").await?;
                            let etype = normalize_entity_type(r["entity_type"].as_str().unwrap_or("Entity"));
                            sqlx::query("INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4) ON CONFLICT (tenant_id, space_id, entity_id) DO NOTHING")
                                .bind(target_space_id).bind(eid).bind(&etype)
                                .bind(r["canonical_name"].as_str().unwrap_or("entity").chars().take(512).collect::<String>())
                                .execute(&mut *conn).await?;
                            for al in r["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                                sqlx::query("INSERT INTO entity_aliases (tenant_id, space_id, entity_id, normalized_alias) VALUES (memtrace_ticket_tenant(), $1, $2, $3) ON CONFLICT DO NOTHING")
                                    .bind(target_space_id).bind(eid).bind(al.to_lowercase()).execute(&mut *conn).await?;
                            }
                            for ek in r["external_keys"].as_array().into_iter().flatten() {
                                let kt = ek["key_type"].as_str().unwrap_or("external");
                                let nv = ek["normalized_value"].as_str().unwrap_or("");
                                if !nv.is_empty() {
                                    sqlx::query("INSERT INTO entity_keys (tenant_id, space_id, entity_id, key_type, normalized_value) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4) ON CONFLICT DO NOTHING")
                                        .bind(target_space_id).bind(eid).bind(kt).bind(nv).execute(&mut *conn).await?;
                                }
                            }
                        }
                        Ok(())
                    }).await;
                    (tx, res)
                })
            }).await?;
        }

        // Predicates.
        let preds: Vec<Value> = records.iter().filter(|r| r["record_type"] == "predicate_def").cloned().collect();
        self.engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: SResult<()> = (async {
                    let conn: &mut PgConnection = &mut tx;
                    for p in &preds {
                        let dims: Vec<String> = p["conflict_scope_dims"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                        let mutex: Vec<String> = p["mutually_exclusive_with"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                        sqlx::query(
                            "INSERT INTO predicate_defs (tenant_id, space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims, authority_policy, mutually_exclusive_with, pii_class, ontology_version)
                             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (tenant_id, space_id, predicate_id) DO NOTHING",
                        )
                        .bind(target_space_id).bind(p["name"].as_str().unwrap_or("unknown")).bind(p["value_type"].as_str().unwrap_or("string"))
                        .bind(p["cardinality"].as_str().unwrap_or("many")).bind(p["temporal_kind"].as_str().unwrap_or("state"))
                        .bind(&dims).bind(p["authority_policy"].as_str().unwrap_or("latest_verified_same_tier"))
                        .bind(&mutex).bind(p["pii_class"].as_str().unwrap_or("none")).bind(p["ontology_version"].as_str().unwrap_or("1"))
                        .execute(&mut *conn).await?;
                    }
                    Ok(())
                }).await;
                (tx, res)
            })
        }).await
    }

    async fn stage_content_batches(&self, auth: &AuthContext, target_space_id: Uuid, batch_id: Uuid, origin_ns: &str, source_space_id: Uuid, records: &[Value]) -> MResult<usize> {
        // Episodes staged with import_batch_id; no search_documents & no branch events -> invisible.
        let eps: Vec<Value> = records.iter().filter(|r| r["record_type"] == "episode").cloned().collect();
        let mut parts_done = 0usize;
        for chunk in eps.chunks(150) {
            let ch = chunk.to_vec();
            let ns = origin_ns.to_string();
            self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
                Box::pin(async move {
                    let res: SResult<()> = (async {
                        let conn: &mut PgConnection = &mut tx;
                        for ep in &ch {
                            let src_eid = Uuid::parse_str(ep["episode_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                            let eid = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, src_eid, "episode").await?;
                            let erased = ep.get("erased_at").map(|v| !v.is_null()).unwrap_or(false);
                            let content_obj = ep.get("content").cloned();
                            let (content_sql, blob_sha, blob_bytes) = if erased || content_obj.is_none() {
                                (None, None, None)
                            } else if let Some(c) = content_obj {
                                if let Some(bs) = c.get("blob_sha256").and_then(Value::as_str) {
                                    (None, Some(bs.to_string()), c.get("byte_size").and_then(Value::as_u64).map(|x| x as i64))
                                } else {
                                    (c.get("inline_text").map(|t| json!({"inline_text": t})).or_else(|| c.get("inline_json").map(|j| json!({"inline_json": j}))), None, None)
                                }
                            } else {
                                (None, None, None)
                            };
                            if content_sql.is_none() && blob_sha.is_none() && !erased {
                                continue; // Violates content XOR if non-erased without content -> skip cleanly or report.
                            }
                            let body_text = content_sql.as_ref().and_then(|c| c.get("inline_text")).and_then(Value::as_str).unwrap_or("").to_string();
                            let content_sha = ep.get("content_sha256").and_then(Value::as_str).unwrap_or("");
                            let occurred_from = ep.pointer("/occurred_during/from").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
                            let occurred_to = ep.pointer("/occurred_during/to").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
                            let ref_time = ep.get("reference_time").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(occurred_from);
                            let created_at = ep.get("created_at").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(ref_time);
                            let erased_at = ep.get("erased_at").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
                            let subject_ids: Vec<String> = ep["subject_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| s.strip_prefix("entity:").filter(|u| Uuid::parse_str(u).is_ok()).unwrap_or(s).to_string()).collect();
                            let time_zone = ep.get("time_zone").and_then(Value::as_str).map(str::to_string);
                            let time_text = ep.get("time_text").and_then(Value::as_str).map(str::to_string);
                            let session_id = ep.get("session_id").and_then(Value::as_str).map(str::to_string);
                            let content_sha_opt = if erased || content_sha.is_empty() { None } else { Some(content_sha.to_string()) };
                            let search_body = if erased { String::new() } else { body_text.clone() };
                            sqlx::query(
                                "INSERT INTO episodes (tenant_id, space_id, episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content, blob_sha256, blob_bytes, content_sha256, search_body, sensitivity, legal_hold, erased_at, import_batch_id, created_at)
                                 VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26)
                                 ON CONFLICT (tenant_id, space_id, episode_id) DO NOTHING",
                            )
                            .bind(target_space_id).bind(eid).bind(&session_id)
                            .bind(ep["actor_id"].as_str().unwrap_or("user:unknown")).bind(ep["experiencer_id"].as_str().unwrap_or("user:unknown"))
                            .bind(&subject_ids).bind(ep["source_kind"].as_str().unwrap_or("external_doc")).bind(ep["trust_tier"].as_str().unwrap_or("external_untrusted"))
                            .bind(ep["modality"].as_str().unwrap_or("actual")).bind(ep["polarity"].as_str().unwrap_or("positive"))
                            .bind(ref_time).bind(occurred_from).bind(occurred_to).bind(ep["time_precision"].as_str().unwrap_or("instant"))
                            .bind(&time_zone).bind(&time_text).bind(&content_sql).bind(&blob_sha).bind(blob_bytes).bind(&content_sha_opt)
                            .bind(&search_body).bind(ep["sensitivity"].as_str().unwrap_or("internal")).bind(ep["legal_hold"].as_bool().unwrap_or(false))
                            .bind(erased_at).bind(batch_id).bind(created_at)
                            .execute(&mut *conn).await?;
                        }
                        Ok(())
                    }).await;
                    (tx, res)
                })
            }).await?;
            parts_done += 1;
        }

        // Slots mapping (persist into origin_identity_map with item_kind='slot') and assertion_revisions staged.
        let revs: Vec<Value> = records.iter().filter(|r| r["record_type"] == "assertion_revision").cloned().collect();
        for chunk in revs.chunks(150) {
            let ch = chunk.to_vec();
            let ns = origin_ns.to_string();
            self.engine.store.run_in_tenant_tx(auth, move |mut tx| {
                Box::pin(async move {
                    let res: SResult<()> = (async {
                        let conn: &mut PgConnection = &mut tx;
                        let mut sm: HashMap<Uuid, Uuid> = HashMap::new();
                        for rev in &ch {
                            let src_rid = Uuid::parse_str(rev["revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                            let rid = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, src_rid, "revision").await?;
                            let src_aid = Uuid::parse_str(rev["assertion_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                            let aid = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, src_aid, "assertion").await?;
                            let subj_src = Uuid::parse_str(rev["subject_entity_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                            let subj = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, subj_src, "entity").await?;
                            // Ensure entity exists (subset stub safety).
                            let ename: String = sqlx::query_scalar("SELECT canonical_name FROM entities WHERE space_id=$1 AND entity_id=$2")
                                .bind(target_space_id).bind(subj).fetch_optional(&mut *conn).await?.flatten().unwrap_or_else(|| subj.to_string());
                            sqlx::query("INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name) VALUES (memtrace_ticket_tenant(), $1, $2, 'Entity', $3) ON CONFLICT DO NOTHING")
                                .bind(target_space_id).bind(subj).bind(&ename).execute(&mut *conn).await?;

                            let slot_src_opt = rev.get("slot_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                            let slot_tgt = if let Some(ss) = slot_src_opt {
                                if let Some(existing_t) = sm.get(&ss) {
                                    Some(*existing_t)
                                } else {
                                    let scope = rev.get("scope").cloned().unwrap_or(json!({}));
                                    let ts = Engine::ensure_slot_id(conn, target_space_id, subj, rev["predicate_id"].as_str().unwrap_or("fact"), &scope).await?;
                                    sm.insert(ss, ts);
                                    Some(ts)
                                }
                            } else {
                                None
                            };

                            let obj_entity_src = rev.pointer("/object/entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                            let obj_entity_tgt = if let Some(oe) = obj_entity_src {
                                let m = map_uuid_in_origin(conn, target_space_id, &ns, source_space_id, oe, "entity").await?;
                                sqlx::query("INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name) VALUES (memtrace_ticket_tenant(), $1, $2, 'Entity', $3) ON CONFLICT DO NOTHING")
                                    .bind(target_space_id).bind(m).bind(m.to_string()).execute(&mut *conn).await?;
                                Some(m)
                            } else { None };
                            let obj_val = rev.pointer("/object/value").cloned().filter(|_| obj_entity_tgt.is_none());
                            if obj_entity_tgt.is_none() && obj_val.is_none() {
                                continue;
                            }

                            let vf = rev.pointer("/valid_during/from").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
                            let vt = rev.pointer("/valid_during/to").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
                            let ref_time = rev.get("reference_time").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(vf);
                            let created_at = rev.get("created_at").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(ref_time);
                            let scope = rev.get("scope").cloned().unwrap_or(json!({}));
                            let sh = memtrace_core::hash::scope_hash(&scope).unwrap_or_default();
                            let obj_label = if let Some(oe) = obj_entity_tgt {
                                sqlx::query_scalar::<_, String>("SELECT canonical_name FROM entities WHERE space_id=$1 AND entity_id=$2")
                                    .bind(target_space_id).bind(oe).fetch_optional(&mut *conn).await?.unwrap_or_else(|| oe.to_string())
                            } else {
                                obj_val.as_ref().and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| obj_val.as_ref().map(Value::to_string).unwrap_or_default())
                            };
                            let stmt = format!("{ename} {} {obj_label}", rev["predicate_id"].as_str().unwrap_or(""));
                            let tt = rev.get("time_text").and_then(Value::as_str).map(str::to_string);
                            let pred_id = rev["predicate_id"].as_str().unwrap_or("fact");

                            sqlx::query(
                                "INSERT INTO assertion_revisions (tenant_id, space_id, revision_id, assertion_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, scope_hash, valid_from, valid_to, time_precision, time_text, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, import_batch_id, trust_tier, source_kind, assertion_statement, created_at)
                                 VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25)
                                 ON CONFLICT (tenant_id, space_id, revision_id) DO NOTHING",
                            )
                            .bind(target_space_id).bind(rid).bind(aid).bind(slot_tgt).bind(subj).bind(pred_id)
                            .bind(obj_entity_tgt).bind(&obj_val).bind(&scope).bind(&sh).bind(vf).bind(vt)
                            .bind(rev["time_precision"].as_str().unwrap_or("instant")).bind(&tt).bind(ref_time)
                            .bind(rev["modality"].as_str().unwrap_or("actual")).bind(rev["polarity"].as_str().unwrap_or("positive"))
                            .bind(rev["confidence"].as_f64().unwrap_or(0.8)).bind(rev["status"].as_str().unwrap_or("active"))
                            .bind(rev["epistemic_origin"].as_str().unwrap_or("imported")).bind(batch_id)
                            .bind("trusted_first_party").bind(rev["epistemic_origin"].as_str().unwrap_or("imported")).bind(&stmt).bind(created_at)
                            .execute(&mut *conn).await?;
                        }
                        Ok(())
                    }).await;
                    (tx, res)
                })
            }).await?;
            parts_done += 1;
        }
        Ok(parts_done)
    }

    async fn prepare_vectors(&self, auth: &AuthContext, target_space_id: Uuid, origin_ns: &str, source_space_id: Uuid, pkg: &VerifiedPackage, _cp: &str) -> MResult<(Vec<VectorRow>, String, usize, String)> {
        let target_prof = self.engine.embedder.profile();
        let target_fp = target_prof.computed_fingerprint().map_err(|e| StoreError::invalid_params(e.to_string()))?;
        let mut vectors_present = false;
        let mut pq_rows = Vec::new();
        for (path, bytes) in pkg.files.iter() {
            if path.starts_with("vectors/") && path.ends_with(".parquet") {
                let rows = read_vectors_parquet(bytes.clone())?;
                if !rows.is_empty() {
                    vectors_present = true;
                }
                pq_rows.extend(rows);
            }
        }

        let src_fp = pkg.manifest["embedding_models"].as_array().and_then(|a| a.first())
            .and_then(|m| m.get("fingerprint_sha256")).and_then(Value::as_str).unwrap_or("").to_string();

        // Verify target vectors dimension compatibility (embeddings_mp_default is vector(1024)).
        if src_fp == target_fp && vectors_present && pq_rows.iter().all(|r| r.dim as usize == target_prof.dim as usize) {
            return Ok((pq_rows, "reuse_vectors".into(), 0, target_fp));
        }

        // Reembed only (never re-extract via LLM).
        let mut id_map_q = Vec::new();
        for r in &pkg.records {
            if r["record_type"] == "assertion_revision" {
                let rid = Uuid::parse_str(r["revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::now_v7());
                id_map_q.push(rid);
            }
        }
        if !id_map_q.is_empty() {
            let mapped_pairs: Vec<(Uuid, Uuid)> = {
                let mr = sqlx::query("SELECT source_id, target_id FROM origin_identity_map WHERE tenant_id=$1 AND origin_namespace=$2 AND source_space_id=$3")
                    .bind(auth.tenant_id).bind(origin_ns).bind(source_space_id).fetch_all(&self.engine.store.admin_pool).await?;
                let mut m = HashMap::new();
                for x in &mr { m.insert(x.get::<Uuid, _>("source_id"), x.get::<Uuid, _>("target_id")); }
                id_map_q.iter().filter_map(|rid| m.get(rid).map(|t| (*rid, *t))).collect()
            };
            let mapped_tids: Vec<Uuid> = mapped_pairs.iter().map(|x| x.1).collect();
            let mut rev_t2s: HashMap<Uuid, Uuid> = HashMap::new();
            for (s_id, t_id) in &mapped_pairs {
                rev_t2s.insert(*t_id, *s_id);
            }
            let mut text_rows: Vec<(Uuid, String)> = Vec::new();
            if !mapped_tids.is_empty() {
                let tr = sqlx::query("SELECT revision_id, assertion_statement FROM assertion_revisions WHERE space_id=$1 AND revision_id = ANY($2)")
                    .bind(target_space_id).bind(&mapped_tids).fetch_all(&self.engine.store.admin_pool).await?;
                for r in &tr {
                    let tid: Uuid = r.get("revision_id");
                    if let Some(sid) = rev_t2s.get(&tid) {
                        text_rows.push((*sid, r.get("assertion_statement")));
                    }
                }
            }
            let mut out = Vec::new();
            for chunk in text_rows.chunks(128) {
                let texts: Vec<String> = chunk.iter().map(|x| x.1.clone()).collect();
                let vecs = self.engine.embedder.embed(&texts).await?;
                for ((sid, _), v) in chunk.iter().zip(vecs) {
                    out.push(VectorRow { source_item_id: *sid, rep_kind: "fact_text".into(), source_item_kind: "assertion_revision".into(), model_fingerprint: target_fp.clone(), dim: v.len() as i32, values: v });
                }
            }
            let n = out.len();
            return Ok((out, "reembed_only".into(), n, target_fp));
        }
        Ok((Vec::new(), "reembed_only".into(), 0, target_fp))
    }
}

impl TransferHandler for TransferService {
    fn handle_transfer<'a>(&'a self, auth: &'a AuthContext, input: &'a Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = SResult<Value>> + Send + 'a>> {
        Box::pin(async move { self.handle(auth, input).await })
    }
}

pub fn record_counts_by_type(records: &[Value]) -> Value {
    let mut m: BTreeMap<String, i64> = BTreeMap::new();
    for r in records {
        let rt = r.get("record_type").and_then(Value::as_str).unwrap_or("unknown").to_string();
        *m.entry(rt).or_insert(0) += 1;
    }
    serde_json::to_value(m).unwrap_or(json!({}))
}

async fn map_uuid_in_origin(conn: &mut PgConnection, target_space_id: Uuid, origin_ns: &str, source_space_id: Uuid, source_id: Uuid, item_kind: &str) -> SResult<Uuid> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT target_id FROM origin_identity_map WHERE origin_namespace=$1 AND source_space_id=$2 AND source_id=$3 LIMIT 1",
    )
    .bind(origin_ns).bind(source_space_id).bind(source_id).fetch_optional(&mut *conn).await?;
    if let Some(t) = found {
        return Ok(t);
    }
    let new_target = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO origin_identity_map (tenant_id, space_id, origin_namespace, source_space_id, source_id, target_id, item_kind)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6) ON CONFLICT (tenant_id, origin_namespace, source_space_id, source_id) DO NOTHING",
    )
    .bind(target_space_id).bind(origin_ns).bind(source_space_id).bind(source_id).bind(new_target).bind(item_kind)
    .execute(&mut *conn).await?;
    let final_t: Uuid = sqlx::query_scalar("SELECT target_id FROM origin_identity_map WHERE origin_namespace=$1 AND source_space_id=$2 AND source_id=$3 LIMIT 1")
        .bind(origin_ns).bind(source_space_id).bind(source_id).fetch_one(&mut *conn).await?;
    Ok(final_t)
}

fn normalize_entity_type(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if cleaned.is_empty() {
        return "Entity".into();
    }
    let mut chs = cleaned.chars();
    let first = chs.next().unwrap_or('E').to_ascii_uppercase();
    let rest: String = chs.collect();
    format!("{first}{rest}").chars().take(64).collect()
}

fn parse_valid_interval(v: &Value) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let f = v.get("from").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
    let t = v.get("to").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
    (f, t)
}

#[allow(clippy::too_many_arguments)]
fn query_visible_facts<'a>(
    conn: &'a mut PgConnection,
    space_id: Uuid,
    branch_id: Uuid,
    local_seq: i64,
    valid_at: DateTime<Utc>,
    include_disputed: bool,
    predicates: &'a [String],
    subjects: &'a [Uuid],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = SResult<Vec<memtrace_store::fact_view::FactView>>> + Send + 'a>> {
    Box::pin(async move {
        memtrace_store::fact_view::query_visible_facts(&mut *conn, space_id, branch_id, local_seq, valid_at, include_disputed, predicates, subjects).await
    })
}

pub(crate) fn is_safe_internal_http_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast() {
                return false;
            }
            v4.is_loopback() || v4.is_private()
        }
        std::net::IpAddr::V6(v6) => {
            let first_seg = v6.segments()[0];
            let is_ula = (first_seg & 0xfe00) == 0xfc00;
            v6.is_loopback() || is_ula
        }
    }
}

#[cfg(test)]
mod transfer_http_guard_tests {
    #[test]
    fn internal_ip_allowlist_classification() {
        use std::net::IpAddr;
        use std::str::FromStr;
        assert!(super::is_safe_internal_http_ip(&IpAddr::from_str("127.0.0.1").unwrap()));
        assert!(super::is_safe_internal_http_ip(&IpAddr::from_str("10.0.3.7").unwrap()));
        assert!(super::is_safe_internal_http_ip(&IpAddr::from_str("172.18.0.4").unwrap()));
        assert!(super::is_safe_internal_http_ip(&IpAddr::from_str("192.168.5.9").unwrap()));
        assert!(!super::is_safe_internal_http_ip(&IpAddr::from_str("169.254.169.254").unwrap()));
        assert!(!super::is_safe_internal_http_ip(&IpAddr::from_str("8.8.8.8").unwrap()));
        assert!(super::is_safe_internal_http_ip(&IpAddr::from_str("fd12:3456::1").unwrap()));
        assert!(!super::is_safe_internal_http_ip(&IpAddr::from_str("fe80::1").unwrap()));
    }
}

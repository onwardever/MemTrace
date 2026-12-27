use std::path::{Path, PathBuf};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::hash::sha_tag;
use memtrace_core::types::ScopeName;

use crate::backup::{
    create_online_snapshot, export_archive_dir_for, export_markdown_readable, list_online_backups,
    restore_check_sync, validate_backup_basename,
};
use crate::db::DbPaths;
use crate::error::{LocalResult, PersonalError};
use crate::http_api::HttpState;
use crate::mcp_config_gen::{
    apply_mcp_config_to_path, build_mcp_preview, canonical_exe_string, default_config_path_for_host,
    find_host_spec, normalize_exe_path_string, stdio_self_check, McpPreviewRequest,
};
use crate::mtrace_export::{
    export_personal_bundle, pack_export_files, set_restrictive_file_perms, write_file_atomic, PersonalExportOptions,
};
use crate::mtrace_import::{
    execute_import_plan, peek_import_plan, plan_import_from_bytes, plan_import_from_path, ImportPlanOptions,
    UnpackOptions,
};
use crate::papi::personal_err_response;
use crate::transfer_keys::{
    add_trusted_signer, extract_signer_from_manifest_files, list_trusted_signer_pems, list_trusted_signers,
    load_or_create_signing_identity, remove_trusted_signer,
};

fn err_with_extra(status: StatusCode, code: &str, msg: String, extra: Value) -> Response {
    let mut obj = serde_json::Map::new();
    obj.insert("error".into(), json!(msg));
    obj.insert("code".into(), json!(code));
    if let Some(map) = extra.as_object() {
        for (k, v) in map {
            obj.insert(k.clone(), v.clone());
        }
    }
    (status, Json(Value::Object(obj))).into_response()
}

pub fn mp3_err_response(e: PersonalError, signer_hint: Option<Value>) -> Response {
    match e.code.as_str() {
        "POLICY_SIGNER_NOT_TRUSTED" => {
            let extra = signer_hint.unwrap_or_else(|| json!({}));
            err_with_extra(StatusCode::UNPROCESSABLE_ENTITY, "POLICY_SIGNER_NOT_TRUSTED", e.public_message(), {
                let mut v = extra;
                v["needs_trust"] = json!(true);
                v
            })
        }
        "POLICY_UNSIGNED_REJECTED" => err_with_extra(
            StatusCode::UNPROCESSABLE_ENTITY, "POLICY_UNSIGNED_REJECTED", e.public_message(),
            json!({"unsigned_package": true}),
        ),
        "MTX-IMPORT-PLAN-STALE" | "MTX-IMPORT-PLAN-EXPIRED" | "MTX-DATABASE-IN-USE" | "MTX-ALREADY-EXISTS" | "MTX-IMPORT-CONFLICT" => {
            personal_err_status_override(StatusCode::CONFLICT, &e)
        }
        _ => personal_err_response(e),
    }
}

fn personal_err_status_override(status: StatusCode, e: &PersonalError) -> Response {
    (status, Json(json!({"error": e.public_message(), "code": e.code}))).into_response()
}

fn clean_dir_string(p: &Path) -> String {
    let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    normalize_exe_path_string(&canon.to_string_lossy())
}

fn validate_json_config_path(s: &str) -> LocalResult<PathBuf> {
    let t = s.trim();
    if t.is_empty() {
        return Err(PersonalError::invalid_params("config_path must not be empty"));
    }
    if !t.to_ascii_lowercase().ends_with(".json") {
        return Err(PersonalError::invalid_params("config_path must point to a .json file"));
    }
    Ok(PathBuf::from(t))
}

// ---------------- P-05 MCP host config ----------------

#[derive(Debug, Deserialize)]
pub struct McpConfigQuery {
    pub host: Option<String>,
    pub mode: Option<String>,
    pub read_only: Option<bool>,
    pub config_path: Option<String>,
}

pub async fn mcp_config_get_handler(State(st): State<HttpState>, Query(q): Query<McpConfigQuery>) -> Response {
    match build_mcp_config_response(&st, q) {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

fn build_mcp_config_response(st: &HttpState, q: McpConfigQuery) -> LocalResult<Value> {
    let mode = q.mode.as_deref().unwrap_or("stdio");
    if mode != "stdio" && mode != "http" {
        return Err(PersonalError::invalid_params("mode must be stdio or http"));
    }
    let read_only = q.read_only.unwrap_or(st.engine.db().read_only);
    let exe = canonical_exe_string()?;
    let port = st.port;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let token = st.bearer_token.clone();
    let custom_path = match &q.config_path {
        Some(s) => Some(validate_json_config_path(s)?),
        None => None,
    };
    let root = st.engine.root_dir().to_path_buf();

    let make_preview = |host: &str| -> LocalResult<Value> {
        build_mcp_preview(&McpPreviewRequest {
            host, mode, read_only,
            config_path: custom_path.as_deref(),
            mcp_http_url: &mcp_url,
            bearer_token: &token,
            data_dir: &root,
            exe_path: &exe,
        })
    };

    if let Some(h) = &q.host {
        return make_preview(h);
    }
    let mut cards = Vec::new();
    for host in ["claude-code", "cursor", "claude-desktop", "vscode"] {
        cards.push(make_preview(host)?);
    }
    let server_token_path = DbPaths::from_root(&root).root.join("server_token").display().to_string();
    Ok(json!({
        "hosts": cards,
        "mcp_http_url": mcp_url,
        "server_token_path": server_token_path,
        "data_dir": root.display().to_string(),
        "exe_path": exe,
    }))
}

pub async fn mcp_config_apply_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }
    let host = body.get("host").and_then(Value::as_str).unwrap_or("");
    let spec = match find_host_spec(host) {
        Ok(s) => s,
        Err(e) => return mp3_err_response(e, None),
    };
    if body.get("mode").and_then(Value::as_str).unwrap_or("stdio") != "stdio" {
        return mp3_err_response(PersonalError::invalid_params("自动代写仅支持 stdio 免 Token 模式；HTTP 配置请手动复制"), None);
    }
    let read_only = body.get("read_only").and_then(Value::as_bool).unwrap_or(st.engine.db().read_only);
    let target = match body.get("config_path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        Some(s) => match validate_json_config_path(s) {
            Ok(p) => p,
            Err(e) => return mp3_err_response(e, None),
        },
        None => match default_config_path_for_host(host) {
            Ok(p) => p,
            Err(e) => return mp3_err_response(e, None),
        },
    };

    let exe = match canonical_exe_string() {
        Ok(e) => e,
        Err(e) => return mp3_err_response(e, None),
    };
    let dir_str = clean_dir_string(st.engine.root_dir());
    let entry = crate::mcp_config_gen::build_stdio_entry(&exe, &dir_str, read_only, host == "vscode", None);
    let merge_key = spec.merge_key;

    let out = tokio::task::spawn_blocking(move || {
        apply_mcp_config_to_path(&target, merge_key, crate::mcp_config_gen::MEMTRACE_SERVER_KEY, entry)
    }).await;
    match out {
        Ok(Ok(mut v)) => {
            v["host"] = json!(host);
            Json(v).into_response()
        }
        Ok(Err(e)) => mp3_err_response(e, None),
        Err(e) => mp3_err_response(PersonalError::internal(format!("apply join error: {e}")), None),
    }
}

pub async fn mcp_config_self_check_handler(State(st): State<HttpState>, body: Bytes) -> Response {
    let v: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(&body).unwrap_or_else(|_| json!({})) };
    let ro_child = v.get("read_only").and_then(Value::as_bool).unwrap_or(st.engine.db().read_only) || st.engine.db().read_only;
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return mp3_err_response(PersonalError::internal(e.to_string()), None),
    };
    let root = st.engine.root_dir().to_path_buf();
    let res = stdio_self_check(&exe, &root, ro_child, std::time::Duration::from_secs(15)).await;
    Json(res).into_response()
}

// ---------------- Spaces ----------------

pub async fn spaces_list_handler(State(st): State<HttpState>) -> Response {
    let def_sid = st.engine.default_space_id().to_string();
    let r = st.engine.db().read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT s.space_id, s.name, s.space_kind, s.default_branch_id, s.created_at, \
             (SELECT COUNT(*) FROM episodes e WHERE e.space_id=s.space_id AND e.erased_at IS NULL) AS ep_n, \
             (SELECT COUNT(*) FROM assertion_revisions ar WHERE ar.space_id=s.space_id) AS rev_n \
             FROM spaces s ORDER BY s.created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok(json!({
            "space_id": r.get::<_, String>(0)?,
            "name": r.get::<_, String>(1)?,
            "space_kind": r.get::<_, String>(2)?,
            "default_branch_id": r.get::<_, Option<String>>(3)?,
            "created_at": r.get::<_, String>(4)?,
            "episode_count": r.get::<_, i64>(5)?,
            "revision_count": r.get::<_, i64>(6)?,
        })))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            out.push(r);
        }
        Ok(out)
    }).await;
    match r {
        Ok(spaces) => Json(json!({"spaces": spaces, "default_space_id": def_sid})).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

// ---------------- Backups ----------------

pub async fn backups_list_handler(State(st): State<HttpState>) -> Response {
    match list_online_backups(&st.engine).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

pub async fn backups_create_handler(State(st): State<HttpState>) -> Response {
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }
    match create_online_snapshot(&st.engine).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

pub async fn backups_restore_check_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    let name = body.get("file_name").and_then(Value::as_str).unwrap_or("");
    if let Err(e) = validate_backup_basename(name) {
        return mp3_err_response(e, None);
    }
    let path = DbPaths::from_root(st.engine.root_dir()).backups_dir.join(name);
    let out = tokio::task::spawn_blocking(move || restore_check_sync(&path)).await;
    match out {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => mp3_err_response(e, None),
        Err(e) => mp3_err_response(PersonalError::internal(e.to_string()), None),
    }
}

fn is_safe_download_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn binary_download_response(bytes: Vec<u8>, file_name: &str) -> Response {
    let ct = if file_name.ends_with(".tar") { "application/x-tar" } else if file_name.ends_with(".json") { "application/json" } else { "application/octet-stream" };
    let cd = format!("attachment; filename=\"{file_name}\"");
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, ct),
            (header::CONTENT_DISPOSITION, cd.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    ).into_response()
}

#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    pub name: String,
}

pub async fn backups_download_handler(State(st): State<HttpState>, Query(q): Query<DownloadQuery>) -> Response {
    if !is_safe_download_name(&q.name) || !q.name.ends_with(".db") {
        return mp3_err_response(PersonalError::invalid_params("invalid backup download name"), None);
    }
    let p = DbPaths::from_root(st.engine.root_dir()).backups_dir.join(&q.name);
    match tokio::fs::read(&p).await {
        Ok(b) => binary_download_response(b, &q.name),
        Err(_) => mp3_err_response(PersonalError::not_found(format!("backup file {} not found", q.name)), None),
    }
}

pub async fn markdown_export_handler(State(st): State<HttpState>) -> Response {
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }
    match export_markdown_readable(&st.engine).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

pub async fn exports_download_handler(State(st): State<HttpState>, Query(q): Query<DownloadQuery>) -> Response {
    if !is_safe_download_name(&q.name) {
        return mp3_err_response(PersonalError::invalid_params("invalid export download name"), None);
    }
    let p = export_archive_dir_for(st.engine.root_dir()).join(&q.name);
    match tokio::fs::read(&p).await {
        Ok(b) => binary_download_response(b, &q.name),
        Err(_) => mp3_err_response(PersonalError::not_found(format!("export file {} not found", q.name)), None),
    }
}

// ---------------- Signing & trusted signers ----------------

pub async fn signing_key_handler(State(st): State<HttpState>) -> Response {
    let paths = DbPaths::from_root(st.engine.root_dir());
    match load_or_create_signing_identity(&paths) {
        Ok(id) => {
            let kid = id.key_id.clone();
            let pem = id.public_pem.clone();
            let _ = st.engine.db().write(move |conn| {
                add_trusted_signer(conn, &kid, Some(&pem))?;
                Ok(())
            }).await;
            Json(json!({
                "key_id": id.key_id, "public_key_pem": id.public_pem,
                "key_fingerprint_sha256": id.key_id,
                "private_key_hint": "私钥保存在数据目录 keys/ed25519-private.pem（仅本机保存，不会通过接口返回私钥内容）",
            })).into_response()
        }
        Err(e) => mp3_err_response(e, None),
    }
}

pub async fn trusted_signers_get_handler(State(st): State<HttpState>) -> Response {
    let r = st.engine.db().read(|conn| {
        Ok((list_trusted_signers(conn)?, list_trusted_signer_pems(conn)?))
    }).await;
    match r {
        Ok((keys, pems)) => {
            let items: Vec<Value> = keys.into_iter().map(|k| {
                let pem = pems.get(&k).cloned().unwrap_or_default();
                json!({"key_id": k, "public_key_pem": pem})
            }).collect();
            Json(json!({"items": items})).into_response()
        }
        Err(e) => mp3_err_response(e, None),
    }
}

pub async fn trusted_signers_post_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }
    let r = st.engine.db().write(move |conn| {
        if let Some(rm) = body.get("remove_key_id").and_then(Value::as_str) {
            let removed = remove_trusted_signer(conn, rm)?;
            return Ok(json!({"removed": removed}));
        }
        let kid = body.get("key_id").and_then(Value::as_str).unwrap_or("");
        let pem = body.get("public_key_pem").and_then(Value::as_str);
        add_trusted_signer(conn, kid, pem)?;
        Ok(json!({"added": kid, "items_count": list_trusted_signers(conn)?.len()}))
    }).await;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

// ---------------- Transfer export / two-phase import ----------------

pub async fn transfer_export_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = st.auth.require_scope(ScopeName::Export) {
        return mp3_err_response(e, None);
    }
    if body.get("encrypt_passphrase").and_then(Value::as_str).map(|s| s.is_empty()).unwrap_or(false) {
        return mp3_err_response(PersonalError::invalid_params("encryption passphrase must not be empty (omit field for unencrypted package)"), None);
    }
    let space_id = match body.get("space_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(s) => match Uuid::parse_str(s) {
            Ok(u) => Some(u),
            Err(_) => return mp3_err_response(PersonalError::invalid_params("space_id must be a UUID"), None),
        },
        None => None,
    };
    let opts = PersonalExportOptions {
        space_id,
        include_vectors: body.get("include_vectors").and_then(Value::as_bool).unwrap_or(true),
        sign: body.get("sign").and_then(Value::as_bool).unwrap_or(true),
        redaction_profile: "none".into(),
        ..Default::default()
    };
    let pass = body.get("encrypt_passphrase").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let use_zstd = body.get("use_zstd").and_then(Value::as_bool).unwrap_or(false);

    let (bundle, extra) = match export_personal_bundle(&st.engine, &opts).await {
        Ok(v) => v,
        Err(e) => return mp3_err_response(e, None),
    };
    let raw = match pack_export_files(&bundle.files, use_zstd, pass.as_deref(), &[]) {
        Ok(r) => r,
        Err(e) => return mp3_err_response(e, None),
    };
    let pkg_id = bundle.manifest["package_id"].as_str().unwrap_or("package").to_string();
    let mut fname = if use_zstd { format!("{pkg_id}.mtrace.zst") } else { format!("{pkg_id}.mtrace") };
    if pass.is_some() {
        fname = format!("{fname}.age");
    }
    let exports_dir = export_archive_dir_for(st.engine.root_dir());
    let dest = exports_dir.join(&fname);
    if let Err(e) = write_file_atomic(&dest, &raw) {
        return mp3_err_response(e, None);
    }
    set_restrictive_file_perms(&dest);

    let signer_kid = extra["signer"]["key_id"].as_str().unwrap_or("").to_string();
    let signer_pem = extra["signer"]["public_key_pem"].as_str().unwrap_or("").to_string();
    Json(json!({
        "status": "completed",
        "file_name": fname,
        "download_name": fname,
        "size_bytes": raw.len() as u64,
        "package_sha256": sha_tag(&raw),
        "encrypted": pass.is_some(),
        "use_zstd": use_zstd,
        "signed": body.get("sign").and_then(Value::as_bool).unwrap_or(true),
        "signer_key_id": signer_kid,
        "signer_public_key_pem": signer_pem,
        "vector_export_mode": extra["vector_export_mode"],
        "vector_note": extra["vector_note"],
        "record_counts": extra["record_counts"],
        "warnings": extra["warnings"],
        "origin_namespace": extra["origin_namespace"],
        "source_space_id": space_id.unwrap_or_else(|| st.engine.default_space_id()).to_string(),
        "note": "导出前已通过逐条 Schema 校验与整包 verify_package_files 自验（含 Ed25519 签名与域规则）。tags/collections 为本地组织维度未写入包内。",
    })).into_response()
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ImportWebOptions {
    passphrase: Option<String>,
    conflict_policy: Option<String>,
    target_space_id: Option<String>,
    target_branch_id: Option<String>,
    trusted_key_ids: Vec<String>,
    trusted_public_keys_pem: Vec<String>,
    allow_unsigned: bool,
    remember_signer: bool,
    fail_on_conflict: bool,
    file_path: Option<String>,
}

fn parse_import_web_options(raw: &[u8]) -> LocalResult<ImportWebOptions> {
    if raw.is_empty() {
        return Ok(ImportWebOptions::default());
    }
    serde_json::from_slice(raw).map_err(|e| PersonalError::invalid_params(format!("invalid import options JSON: {e}")))
}

fn to_engine_plan_options(w: &ImportWebOptions) -> LocalResult<ImportPlanOptions> {
    let tsid = match w.target_space_id.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => Some(Uuid::parse_str(s).map_err(|_| PersonalError::invalid_params(format!("invalid target_space_id uuid '{s}'")))?),
        None => None,
    };
    let tbid = match w.target_branch_id.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => Some(Uuid::parse_str(s).map_err(|_| PersonalError::invalid_params(format!("invalid target_branch_id uuid '{s}'")))?),
        None => None,
    };
    Ok(ImportPlanOptions {
        conflict_policy: w.conflict_policy.clone().unwrap_or_else(|| "into_new_space".into()),
        target_space_id: tsid,
        target_branch_id: tbid,
        passphrase: w.passphrase.clone(),
        trusted_key_ids: w.trusted_key_ids.clone(),
        trusted_public_keys_pem: w.trusted_public_keys_pem.clone(),
        allow_unsigned: w.allow_unsigned,
        remember_signer: w.remember_signer,
        fail_on_conflict: w.fail_on_conflict,
        identities: Vec::new(),
    })
}

pub async fn transfer_import_plan_handler(State(st): State<HttpState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(e) = st.auth.require_scope(ScopeName::Write) {
        return mp3_err_response(e, None);
    }
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }

    let ct_json = headers.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().starts_with("application/json"))
        .unwrap_or(false);

    let mut raw_package_bytes: Vec<u8> = Vec::new();
    let mut local_file_path: Option<PathBuf> = None;
    let wopts: ImportWebOptions = if ct_json {
        let w = match parse_import_web_options(&body) {
            Ok(v) => v,
            Err(e) => return mp3_err_response(e, None),
        };
        if let Some(fp) = w.file_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            local_file_path = Some(PathBuf::from(fp));
        }
        w
    } else {
        raw_package_bytes = body.to_vec();
        let hdr = headers.get("x-memtrace-import-options-b64")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        match hdr {
            Some(h) => {
                let decoded = base64::engine::general_purpose::STANDARD.decode(h.trim())
                    .map_err(|e| PersonalError::invalid_params(format!("invalid x-memtrace-import-options-b64 base64: {e}")));
                match decoded {
                    Ok(bytes) => match parse_import_web_options(&bytes) {
                        Ok(v) => v,
                        Err(e) => return mp3_err_response(e, None),
                    },
                    Err(e) => return mp3_err_response(e, None),
                }
            }
            None => ImportWebOptions::default(),
        }
    };

    let iopts = match to_engine_plan_options(&wopts) {
        Ok(v) => v,
        Err(e) => return mp3_err_response(e, None),
    };

    // Keep raw bytes for signer hint extraction on untrusted errors (binary upload).
    let hint_bytes = raw_package_bytes.clone();
    let hint_path = local_file_path.clone();
    let hint_opts = iopts.clone();

    let res = if let Some(fp) = local_file_path {
        plan_import_from_path(&st.engine, &fp, &iopts, true).await
    } else {
        if raw_package_bytes.is_empty() {
            return mp3_err_response(PersonalError::invalid_params("请选择要上传的 .mtrace 文件或在 JSON 中提供 file_path"), None);
        }
        plan_import_from_bytes(&st.engine, &raw_package_bytes, &iopts, true).await
    };

    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            let signer_hint = if e.code == "POLICY_SIGNER_NOT_TRUSTED" {
                let uopts = UnpackOptions { passphrase: hint_opts.passphrase.clone(), identities: hint_opts.identities.clone() };
                let files_opt = if let Some(fp) = hint_path {
                    crate::mtrace_import::load_package_files_from_path(&fp, &uopts).ok()
                } else {
                    crate::mtrace_import::unpack_package_bytes(&hint_bytes, &uopts).ok()
                };
                files_opt.map(|f| {
                    let (st_type, kid, pem) = extract_signer_from_manifest_files(&f);
                    json!({"signer_type": st_type, "signer_key_id": kid, "signer_public_key_pem": pem, "signer_signature_crypto_verified": true})
                })
            } else {
                None
            };
            mp3_err_response(e, signer_hint)
        }
    }
}

pub async fn transfer_import_execute_handler(State(st): State<HttpState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = st.auth.require_scope(ScopeName::Write) {
        return mp3_err_response(e, None);
    }
    if st.engine.db().read_only {
        return mp3_err_response(PersonalError::scope_denied("server is running in --read-only mode"), None);
    }
    let pid_s = body.get("import_plan_id").and_then(Value::as_str).unwrap_or("");
    let ph = body.get("plan_hash").and_then(Value::as_str).unwrap_or("");
    let plan_id = match Uuid::parse_str(pid_s) {
        Ok(u) => u,
        Err(_) => return mp3_err_response(PersonalError::invalid_params("import_plan_id must be a valid UUID"), None),
    };
    if ph.is_empty() {
        return mp3_err_response(PersonalError::invalid_params("plan_hash is required"), None);
    }
    if body.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
        match peek_import_plan(&st.engine, plan_id, ph).await {
            Ok(mut v) => {
                v["status"] = json!("dry_run");
                Json(v).into_response()
            }
            Err(e) => mp3_err_response(e, None),
        }
    } else {
        match execute_import_plan(&st.engine, &st.auth, plan_id, ph).await {
            Ok(v) => Json(v).into_response(),
            Err(e) => mp3_err_response(e, None),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ReembedProgressQuery {
    pub space_id: String,
}

pub async fn reembed_progress_handler(State(st): State<HttpState>, Query(q): Query<ReembedProgressQuery>) -> Response {
    let sid = match Uuid::parse_str(&q.space_id) {
        Ok(u) => u,
        Err(_) => return mp3_err_response(PersonalError::invalid_params("space_id must be UUID"), None),
    };
    let prof_id = st.engine.current_embedder().profile().model_profile_id;
    let r = st.engine.db().read(move |conn| {
        let mut jobs_by_status = serde_json::Map::new();
        for s in ["queued", "running", "retry_wait", "succeeded", "failed"] {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE space_id=?1 AND status=?2", rusqlite::params![sid.to_string(), s], |r| r.get(0))?;
            jobs_by_status.insert(s.into(), json!(n));
        }
        let active_jobs_all: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running','retry_wait')", [], |r| r.get(0))?;
        let vec_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM embeddings WHERE model_profile_id=?1 AND ((item_kind='episode' AND item_id IN (SELECT episode_id FROM episodes WHERE space_id=?2)) OR (item_kind='fact' AND item_id IN (SELECT revision_id FROM assertion_revisions WHERE space_id=?2)))",
            rusqlite::params![prof_id, sid.to_string()], |r| r.get(0),
        )?;
        let item_total: i64 = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NULL) + (SELECT COUNT(*) FROM assertion_revisions WHERE space_id=?1)",
            rusqlite::params![sid.to_string()], |r| r.get(0),
        )?;
        let jobs_pending_total = jobs_by_status.get("queued").and_then(Value::as_i64).unwrap_or(0)
            + jobs_by_status.get("running").and_then(Value::as_i64).unwrap_or(0)
            + jobs_by_status.get("retry_wait").and_then(Value::as_i64).unwrap_or(0);
        Ok(json!({
            "space_id": sid.to_string(),
            "jobs_by_status": jobs_by_status,
            "jobs_pending_total": jobs_pending_total,
            "active_jobs_all_spaces": active_jobs_all,
            "vectors_current_profile": vec_count,
            "items_total": item_total,
        }))
    }).await;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => mp3_err_response(e, None),
    }
}

#![deny(clippy::print_stdout)]

use std::ffi::OsString;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{error::ErrorKind, Parser, Subcommand};
use serde_json::{json, Value};

use crate::auth::PersonalAuth;
use crate::db::DbPaths;
use crate::jobs::spawn_job_worker;
use crate::mcp::run_stdio_mcp;
use crate::serve_runner::default_data_dir;
use crate::PersonalEngine;

#[derive(Parser, Debug)]
#[command(name = "memtrace-personal", version, about = "MemTrace Personal local memory database (SQLite + MCP stdio/HTTP)")]
pub struct Cli {
    /// Data directory (defaults to MEMTRACE_HOME or OS local app data directory).
    #[arg(long, global = true, env = "MEMTRACE_HOME")]
    pub data_dir: Option<PathBuf>,

    /// Open database in strict read-only mode (reject all writes).
    #[arg(long, global = true, default_value_t = false)]
    pub read_only: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Initialize (or verify) a local personal memory database.
    Init,
    /// Start local HTTP server (loopback only) exposing MCP HTTP endpoint and local status API.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8766")]
        listen: String,
        #[arg(long, default_value_t = false)]
        no_worker: bool,
        #[arg(long, default_value_t = false)]
        no_browser: bool,
        #[arg(long)]
        pair_ticket: Option<String>,
    },
    /// Run MCP server over stdio (for Claude Code, Cursor, Claude Desktop etc.). Pass --stdio explicitly for clarity.
    Mcp {
        #[arg(long, action = clap::ArgAction::SetTrue)]
        stdio: bool,
    },
    /// Export signed (or unsigned) .mtrace package (self-verified before writing).
    Export {
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long = "space-id")]
        space_id: Option<String>,
        #[arg(long = "collection-id")]
        collection_id: Option<String>,
        #[arg(long = "include-vectors", default_value_t = true, action = clap::ArgAction::Set)]
        include_vectors: bool,
        #[arg(long = "no-sign")]
        no_sign: bool,
        #[arg(long = "zstd")]
        zstd: bool,
        #[arg(long = "encrypt-passphrase")]
        encrypt_passphrase: Option<String>,
        #[arg(long = "encrypt-passphrase-stdin")]
        encrypt_passphrase_stdin: bool,
        #[arg(long = "recipient-public-key")]
        recipient_public_key: Vec<String>,
    },
    /// Two-phase .mtrace import: preflight (default or --plan) then execute with --yes --plan-hash <hash>.
    Import {
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long = "plan")]
        plan: bool,
        #[arg(long = "yes")]
        yes: bool,
        #[arg(long = "plan-hash")]
        plan_hash: Option<String>,
        #[arg(long = "import-plan-id")]
        import_plan_id: Option<String>,
        #[arg(long = "conflict-policy", default_value = "into_new_space")]
        conflict_policy: String,
        #[arg(long = "target-space-id")]
        target_space_id: Option<String>,
        #[arg(long = "target-branch-id")]
        target_branch_id: Option<String>,
        #[arg(long = "trust-key")]
        trust_key: Vec<String>,
        #[arg(long = "trust-public-key-file")]
        trust_public_key_file: Vec<PathBuf>,
        #[arg(long = "allow-unsigned")]
        allow_unsigned: bool,
        #[arg(long = "remember-signer")]
        remember_signer: bool,
        #[arg(long = "age-passphrase")]
        age_passphrase: Option<String>,
        #[arg(long = "age-passphrase-stdin")]
        age_passphrase_stdin: bool,
        #[arg(long = "wait-reembed")]
        wait_reembed: bool,
    },
    /// Manage persisted trusted .mtrace signer key fingerprints.
    Trust {
        #[arg(long = "add")]
        add: Option<String>,
        #[arg(long = "pem-file")]
        pem_file: Option<PathBuf>,
        #[arg(long = "remove")]
        remove: Option<String>,
    },
    /// Restore memory.db from a consistency snapshot (refuses while serve/mcp processes are running).
    Restore {
        #[arg(long = "from")]
        from: PathBuf,
    },
    /// Export human-readable Markdown + index.md + episodes.jsonl directory and .tar archive.
    ExportMarkdown,
    /// Reconcile search_docs with canonical records and rebuild the FTS5 full-text index.
    RebuildIndexes,
    /// Switch (or verify) an embedding profile and run background re-embedding jobs until idle.
    Reembed {
        #[arg(long, default_value_t = false)]
        offline_hash: bool,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        dim: Option<u32>,
        #[arg(long)]
        profile_id: Option<String>,
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        max_steps: Option<usize>,
    },
    /// Run local health checks, or --restore-check <backup.db> on a snapshot file without opening the live DB.
    Doctor {
        #[arg(long = "restore-check")]
        restore_check: Option<PathBuf>,
        #[arg(long = "verify-erasure")]
        verify_erasure: Option<String>,
    },
    /// Mint and print a one-time browser pairing URL (JSON) from a running local serve instance.
    AuthUrl,
}

impl Default for Commands {
    fn default() -> Self {
        Self::Serve {
            listen: "127.0.0.1:8766".to_string(),
            no_worker: false,
            no_browser: false,
            pair_ticket: None,
        }
    }
}

fn write_stdout_json(v: &Value) -> anyhow::Result<()> {
    let s = serde_json::to_string_pretty(v)?;
    let mut lock = io::stdout().lock();
    lock.write_all(s.as_bytes())?;
    lock.write_all(b"\n")?;
    lock.flush()?;
    Ok(())
}

pub fn init_tracing_stderr() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init();
}

pub async fn run_with_os_args<I, T>(args: I) -> anyhow::Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = Cli::try_parse_from(args).unwrap_or_else(|e| e.exit());
    let root = cli.data_dir.clone().unwrap_or_else(default_data_dir);
    let read_only = cli.read_only;
    let command = cli.command.unwrap_or_default();

    match command {
        Commands::Init => {
            let engine = PersonalEngine::open(&root, false).await?;
            let space_id = engine.default_space_id();
            write_stdout_json(&json!({
                "status": "ok",
                "data_dir": root.display().to_string(),
                "db_path": root.join("memory.db").display().to_string(),
                "space_id": space_id.to_string(),
            }))?;
        }
        Commands::Mcp { stdio: _ } => {
            // Never write non-protocol bytes to stdout in MCP stdio mode.
            let engine = PersonalEngine::open(&root, read_only).await?;
            let auth = PersonalAuth::local_owner(engine.tenant_id(), read_only)?;
            let mut worker_handle = None;
            if !read_only {
                worker_handle = Some(spawn_job_worker(engine.clone()));
            }
            let r = run_stdio_mcp(engine, auth).await;
            if let Some(mut wh) = worker_handle {
                wh.stop();
                if let Some(j) = wh.join.take() {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), j).await;
                }
            }
            r?;
        }
        Commands::Serve { listen, no_worker, no_browser, pair_ticket } => {
            let addr: SocketAddr = listen.parse().with_context(|| format!("invalid listen address '{listen}'"))?;
            let opts = crate::serve_runner::ServeOptions {
                listen: addr,
                no_worker,
                open_browser: !no_browser,
                log_stderr: true,
                pair_ticket,
            };
            let srv = crate::serve_runner::start_local_server(&root, read_only, opts).await?;
            srv.run_foreground_until_ctrl_c().await?;
        }
        Commands::Export { out, space_id, collection_id, include_vectors, no_sign, zstd, encrypt_passphrase, encrypt_passphrase_stdin, recipient_public_key } => {
            let pass = resolve_cli_passphrase(encrypt_passphrase, encrypt_passphrase_stdin)?;
            if pass.is_some() && !recipient_public_key.is_empty() {
                anyhow::bail!("cannot combine --encrypt-passphrase/--encrypt-passphrase-stdin with --recipient-public-key");
            }
            let mut recip = Vec::new();
            for r in recipient_public_key {
                let p = PathBuf::from(&r);
                if p.is_file() {
                    recip.push(std::fs::read_to_string(&p)?);
                } else {
                    recip.push(r);
                }
            }
            let sid = parse_uuid_arg(&space_id, "space-id")?;
            let cid = parse_uuid_arg(&collection_id, "collection-id")?;
            let engine = PersonalEngine::open(&root, read_only).await?;
            let opts = crate::mtrace_export::PersonalExportOptions {
                space_id: sid, collection_id: cid, include_vectors, sign: !no_sign,
                ..Default::default()
            };
            let (bundle, extra) = crate::mtrace_export::export_personal_bundle(&engine, &opts).await?;
            let raw = crate::mtrace_export::pack_export_files(&bundle.files, zstd, pass.as_deref(), &recip)?;
            let pkg_id = bundle.manifest["package_id"].as_str().unwrap_or("package").to_string();
            let mut default_name = if zstd { format!("{pkg_id}.mtrace.zst") } else { format!("{pkg_id}.mtrace") };
            if pass.is_some() || !recip.is_empty() {
                default_name = format!("{default_name}.age");
            }
            let dest = out.unwrap_or_else(|| paths_for(&root).root.join("exports").join(default_name));
            crate::mtrace_export::write_file_atomic(&dest, &raw)?;
            crate::mtrace_export::set_restrictive_file_perms(&dest);
            write_stdout_json(&serde_json::json!({
                "status": "completed",
                "out_path": dest.display().to_string(),
                "size_bytes": raw.len() as u64,
                "package_sha256": memtrace_core::hash::sha_tag(&raw),
                "package_id": pkg_id,
                "signed": !no_sign,
                "encrypted": pass.is_some() || !recip.is_empty(),
                "signer_key_id": extra["signer"]["key_id"],
                "signer_public_key_pem": extra["signer"]["public_key_pem"],
                "vector_export_mode": extra["vector_export_mode"],
                "vector_note": extra["vector_note"],
                "record_counts": extra["record_counts"],
                "warnings": extra["warnings"],
                "origin_namespace": extra["origin_namespace"],
                "self_verified": true,
            }))?;
        }
        Commands::Import { input, plan: _, yes, plan_hash, import_plan_id, conflict_policy, target_space_id, target_branch_id, trust_key, trust_public_key_file, allow_unsigned, remember_signer, age_passphrase, age_passphrase_stdin, wait_reembed } => {
            let pass = resolve_cli_passphrase(age_passphrase, age_passphrase_stdin)?;
            let mut pems = Vec::new();
            for pf in trust_public_key_file {
                pems.push(std::fs::read_to_string(&pf).map_err(|e| anyhow::anyhow!("cannot read trust-public-key-file {}: {e}", pf.display()))?);
            }
            if !yes {
                let input_path = input.ok_or_else(|| anyhow::anyhow!("--input <package> is required for import preflight (--plan)"))?;
                let engine = PersonalEngine::open(&root, false).await?;
                let opts = crate::mtrace_import::ImportPlanOptions {
                    conflict_policy,
                    target_space_id: parse_uuid_arg(&target_space_id, "target-space-id")?,
                    target_branch_id: parse_uuid_arg(&target_branch_id, "target-branch-id")?,
                    passphrase: pass,
                    trusted_key_ids: trust_key,
                    trusted_public_keys_pem: pems,
                    allow_unsigned,
                    remember_signer,
                    fail_on_conflict: false,
                    identities: Vec::new(),
                };
                let res = crate::mtrace_import::plan_import_from_path(&engine, &input_path, &opts, true).await;
                match res {
                    Ok(mut v) => {
                        let pid = v["import_plan_id"].as_str().unwrap_or("").to_string();
                        let ph = v["plan_hash"].as_str().unwrap_or("").to_string();
                        v["stage"] = serde_json::json!("preflight");
                        v["execute_hint"] = serde_json::json!(format!("确认预检报告后执行：memtrace-personal --data-dir {} import --yes --import-plan-id {} --plan-hash {}", root.display(), pid, ph));
                        write_stdout_json(&v)?;
                    }
                    Err(e) => {
                        let mut elog = io::stderr().lock();
                        let _ = writeln!(elog, "import_plan failed [{}]: {}", e.code, e.message);
                        if e.code == "POLICY_SIGNER_NOT_TRUSTED" {
                            let _ = writeln!(elog, "提示：核对签名者指纹后可在下次预检加上 --trust-key <key_id> 重试。");
                        }
                        std::process::exit(2);
                    }
                }
            } else {
                let ph = plan_hash.ok_or_else(|| anyhow::anyhow!("--yes requires --plan-hash <hash> from the preflight step"))?;
                let engine = PersonalEngine::open(&root, read_only).await?;
                let auth = PersonalAuth::local_owner(engine.tenant_id(), read_only)?;
                let pid = match &import_plan_id {
                    Some(s) => uuid::Uuid::parse_str(s).map_err(|_| anyhow::anyhow!("--import-plan-id must be a UUID"))?,
                    None => crate::mtrace_import::find_plan_id_by_hash(&engine, &ph).await?
                        .ok_or_else(|| anyhow::anyhow!("no import_plan found for plan_hash {}; run preflight first", ph))?,
                };
                let mut rec = crate::mtrace_import::execute_import_plan(&engine, &auth, pid, &ph).await?;
                if wait_reembed {
                    let steps = crate::jobs::run_jobs_until_idle(&engine, 10_000).await?;
                    rec["reembed_steps_run"] = serde_json::json!(steps);
                }
                write_stdout_json(&rec)?;
            }
        }
        Commands::Trust { add, pem_file, remove } => {
            let engine = PersonalEngine::open(&root, read_only).await?;
            if add.is_some() || pem_file.is_some() || remove.is_some() {
                let add_c = add.clone();
                let pem_c = match &pem_file {
                    Some(p) => Some(std::fs::read_to_string(p)?),
                    None => None,
                };
                let remove_c = remove.clone();
                engine.db().write(move |conn| -> crate::LocalResult<()> {
                    if let Some(rm) = &remove_c {
                        crate::transfer_keys::remove_trusted_signer(conn, rm)?;
                    }
                    if let Some(pem) = &pem_c {
                        let kid_from_pem = memtrace_core::signing::key_id_from_public_pem(pem)
                            .map_err(|e| crate::PersonalError::invalid_params(format!("invalid --pem-file PEM: {e}")))?;
                        let effective_kid = add_c.as_deref().unwrap_or(&kid_from_pem);
                        if effective_kid != kid_from_pem {
                            return Err(crate::PersonalError::invalid_params(format!("--add key_id {effective_kid} does not match --pem-file fingerprint {kid_from_pem}")));
                        }
                        crate::transfer_keys::add_trusted_signer(conn, effective_kid, Some(pem))?;
                    } else if let Some(kid) = &add_c {
                        crate::transfer_keys::add_trusted_signer(conn, kid, None)?;
                    }
                    Ok(())
                }).await?;
            }
            let (keys, pems) = engine.db().read(|conn| {
                Ok((crate::transfer_keys::list_trusted_signers(conn)?, crate::transfer_keys::list_trusted_signer_pems(conn)?))
            }).await?;
            let items: Vec<serde_json::Value> = keys.into_iter().map(|k| {
                let pem = pems.get(&k).cloned().unwrap_or_default();
                serde_json::json!({"key_id": k, "public_key_pem": pem})
            }).collect();
            write_stdout_json(&serde_json::json!({"trusted": items}))?;
        }
        Commands::Restore { from } => {
            let r = root.clone();
            let report = tokio::task::spawn_blocking(move || {
                crate::backup::restore_from_backup_sync(&r, &from)
            }).await??;
            write_stdout_json(&report)?;
        }
        Commands::ExportMarkdown => {
            let engine = PersonalEngine::open(&root, false).await?;
            let report = crate::backup::export_markdown_readable(&engine).await?;
            write_stdout_json(&report)?;
        }
        Commands::RebuildIndexes => {
            let engine = PersonalEngine::open(&root, read_only).await?;
            let rep = crate::maintenance::rebuild_search_indexes(&engine).await?;
            let ok = rep["ok"].as_bool().unwrap_or(false);
            write_stdout_json(&rep)?;
            if !ok { std::process::exit(1); }
        }
        Commands::Reembed { offline_hash, base_url, model, dim, profile_id, api_key, max_steps } => {
            if !offline_hash && model.as_deref().map(str::trim).unwrap_or("").is_empty() {
                anyhow::bail!("--model is required for reembed unless --offline-hash is given");
            }
            let engine = PersonalEngine::open(&root, false).await?;
            let auth = PersonalAuth::local_owner(engine.tenant_id(), false)?;
            let mut body = json!({"use_offline_hash": offline_hash});
            if let Some(u) = base_url { body["base_url"] = json!(u); }
            if let Some(m) = model { body["model"] = json!(m); }
            if let Some(d) = dim { body["dim"] = json!(d); }
            if let Some(p) = profile_id { body["profile_id"] = json!(p); }
            if let Some(k) = api_key { body["api_key"] = json!(k); }
            let switch_info = engine.papi_rebuild_embeddings(&auth, &body).await?;
            let steps = crate::jobs::run_jobs_until_idle(&engine, max_steps.unwrap_or(200_000)).await?;
            let _ = engine.db().checkpoint_wal_truncate().await;
            let summary = engine.db().read(move |conn| -> crate::LocalResult<Value> {
                let pid: String = conn.query_row("SELECT value FROM meta_kv WHERE key='embedding_profile_json'", [], |r| r.get::<_, String>(0))
                    .ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("model_profile_id").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                let vec_rows: i64 = conn.query_row("SELECT COUNT(*) FROM embeddings WHERE model_profile_id=?1", rusqlite::params![pid], |r| r.get(0))?;
                let remaining: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running','retry_wait')", [], |r| r.get(0))?;
                let failed: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status='failed'", [], |r| r.get(0))?;
                let quick: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
                Ok(json!({
                    "ok": remaining == 0 && failed == 0 && quick == "ok",
                    "model_profile_id": pid,
                    "vector_rows": vec_rows,
                    "job_steps_executed": steps,
                    "jobs_remaining": remaining,
                    "jobs_failed_total": failed,
                    "quick_check": quick,
                    "switch": switch_info,
                }))
            }).await?;
            let ok = summary["ok"].as_bool().unwrap_or(false);
            write_stdout_json(&summary)?;
            if !ok { std::process::exit(1); }
        }
        Commands::Doctor { restore_check, verify_erasure } => {
            if let Some(ep_s) = verify_erasure {
                let ep_id = uuid::Uuid::parse_str(&ep_s).map_err(|_| anyhow::anyhow!("--verify-erasure requires a valid episode UUID"))?;
                let engine = PersonalEngine::open(&root, true).await?;
                let auth = PersonalAuth::local_owner(engine.tenant_id(), true)?;
                let rep = engine.verify_episode_erasure_local(&auth, engine.default_space_id(), ep_id).await?;
                let ok = rep["ok"].as_bool().unwrap_or(false);
                write_stdout_json(&rep)?;
                if !ok { std::process::exit(1); }
                return Ok(());
            }
            if let Some(bp) = restore_check {
                let rep = tokio::task::spawn_blocking(move || crate::backup::restore_check_sync(&bp)).await??;
                let ok = rep["ok"].as_bool().unwrap_or(false);
                write_stdout_json(&rep)?;
                if !ok { std::process::exit(1); }
                return Ok(());
            }
            let paths = DbPaths::from_root(&root);
            let engine = PersonalEngine::open(&root, true).await?;
            let report = engine.db().read(move |conn| {
                let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                let quick_check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
                let fts5_enabled: i64 = conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| r.get(0))?;
                let sqlite_ver: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0))?;
                let trigger_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'trg_%'", [], |r| r.get(0))?;
                let table_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0))?;
                let mut stmt = conn.prepare("SELECT dim, COUNT(*) FROM embeddings GROUP BY dim")?;
                let dims: Vec<Value> = stmt.query_map([], |r| Ok(json!({"dim": r.get::<_, i64>(0)?, "count": r.get::<_, i64>(1)?})))?.flatten().collect();
                Ok(json!({
                    "db_path": paths.db_path.display().to_string(),
                    "user_version": user_version,
                    "quick_check": quick_check,
                    "sqlite_version": sqlite_ver,
                    "fts5_enabled": fts5_enabled == 1,
                    "trigger_count": trigger_cnt,
                    "table_count": table_cnt,
                    "embedding_dims": dims,
                    "ok": user_version == i64::from(crate::ddl::SCHEMA_VERSION) && quick_check == "ok" && fts5_enabled == 1 && trigger_cnt >= 12,
                }))
            }).await?;
            let ok = report["ok"].as_bool().unwrap_or(false);
            write_stdout_json(&report)?;
            if !ok {
                std::process::exit(1);
            }
        }
        Commands::AuthUrl => {
            let paths = DbPaths::from_root(&root);
            let info_raw = std::fs::read_to_string(paths.root.join("server.json")).map_err(|_| {
                anyhow::anyhow!(
                    "local server info not found at {}; start `memtrace-personal serve` first (it also prints and opens a pairing URL on startup)",
                    paths.root.join("server.json").display()
                )
            })?;
            let info: Value = serde_json::from_str(&info_raw)?;
            let port = info["port"]
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .context("server.json missing valid port; start `memtrace-personal serve` first")?;
            let token = std::fs::read_to_string(paths.root.join("server_token"))
                .context("server_token not found; start `memtrace-personal serve` first")?;
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(5))
                .build()?;
            let base = format!("http://127.0.0.1:{port}");
            let resp = client
                .post(format!("{base}/papi/auth/invite"))
                .bearer_auth(token.trim())
                .header("x-memtrace-local", "1")
                .json(&json!({}))
                .send()
                .await
                .with_context(|| format!("failed to reach local server at {base}; start `memtrace-personal serve` first"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                anyhow::bail!("local server rejected pairing invite (HTTP {status}): {}", body["error"].as_str().unwrap_or("unknown error"));
            }
            write_stdout_json(&body)?;
        }
    }
    Ok(())
}

fn paths_for(root: &Path) -> crate::db::DbPaths {
    crate::db::DbPaths::from_root(root)
}

fn parse_uuid_arg(v: &Option<String>, field: &str) -> anyhow::Result<Option<uuid::Uuid>> {
    match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Ok(Some(uuid::Uuid::parse_str(s).map_err(|_| anyhow::anyhow!("--{field} must be a UUID"))?)),
        None => Ok(None),
    }
}

fn resolve_cli_passphrase(flag: Option<String>, stdin_flag: bool) -> anyhow::Result<Option<String>> {
    if flag.is_some() && stdin_flag {
        anyhow::bail!("specify either passphrase argument or passphrase-stdin, not both");
    }
    if let Some(p) = flag {
        if p.is_empty() { anyhow::bail!("passphrase must not be empty"); }
        return Ok(Some(p));
    }
    if stdin_flag {
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        while buf.ends_with('\n') || buf.ends_with('\r') { buf.pop(); }
        if buf.is_empty() { anyhow::bail!("passphrase read from stdin is empty"); }
        return Ok(Some(buf));
    }
    Ok(None)
}

const CLI_SUBCOMMANDS: &[&str] = &[
    "init",
    "serve",
    "mcp",
    "export",
    "import",
    "trust",
    "restore",
    "export-markdown",
    "rebuild-indexes",
    "reembed",
    "doctor",
    "auth-url",
];

/// Returns true when the process arguments request a headless CLI/MCP subcommand rather than the GUI.
/// Bare invocation, `--data-dir <dir>` alone, or GUI flags such as `--pair-ticket` select the GUI.
pub fn looks_like_cli_args(args: &[OsString]) -> bool {
    if args.is_empty() {
        return false;
    }
    let argv = std::iter::once(OsString::from("memtrace-personal")).chain(args.iter().cloned());
    match Cli::try_parse_from(argv) {
        Ok(cli) => return cli.command.is_some(),
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => return true,
        Err(_) => {}
    }

    let mut i = 0usize;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        if s == "--data-dir" {
            i += 2;
            continue;
        }
        if s.starts_with("--data-dir=") || s == "--read-only" {
            i += 1;
            continue;
        }
        if s == "-h" || s == "--help" || s == "-V" || s == "--version" {
            return true;
        }
        if s.starts_with('-') {
            i += 1;
            continue;
        }
        return CLI_SUBCOMMANDS.contains(&s.as_ref());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    fn assert_default_serve(cmd: Commands) {
        match cmd {
            Commands::Serve { listen, no_worker, no_browser, pair_ticket } => {
                assert_eq!(listen, "127.0.0.1:8766");
                assert!(!no_worker);
                assert!(!no_browser);
                assert!(pair_ticket.is_none());
            }
            other => panic!("expected default Serve command, got {other:?}"),
        }
    }

    #[test]
    fn default_command_is_loopback_serve_with_browser() {
        assert_default_serve(Commands::default());
        let cli = Cli::try_parse_from(["memtrace-personal", "--data-dir", "/tmp/mt-x"]).unwrap();
        assert!(cli.command.is_none());
        assert_default_serve(cli.command.unwrap_or_default());
    }

    #[test]
    fn bare_or_global_only_args_select_desktop_gui() {
        assert!(!looks_like_cli_args(&os_args(&[])));
        assert!(!looks_like_cli_args(&os_args(&["--data-dir", "/tmp/mt-data"])));
        assert!(!looks_like_cli_args(&os_args(&["--data-dir=/tmp/mt-data"])));
        assert!(!looks_like_cli_args(&os_args(&["--read-only", "--data-dir", "/tmp/mt-data"])));
        assert!(!looks_like_cli_args(&os_args(&["--data-dir", "/tmp/mt-data", "--pair-ticket", "ticket-abc"])));
        assert!(!looks_like_cli_args(&os_args(&["--pair-ticket", "ticket-abc"])));
        assert!(!looks_like_cli_args(&os_args(&["-psn_0_12345"])));
    }

    #[test]
    fn cli_subcommands_select_headless_cli() {
        assert!(looks_like_cli_args(&os_args(&["init"])));
        assert!(looks_like_cli_args(&os_args(&["serve", "--no-browser"])));
        assert!(looks_like_cli_args(&os_args(&["mcp", "--stdio"])));
        assert!(looks_like_cli_args(&os_args(&["mcp", "--stdio", "--data-dir", "/tmp/mt-data"])));
        assert!(looks_like_cli_args(&os_args(&["--data-dir", "/tmp/mt-data", "--read-only", "mcp", "--stdio"])));
        assert!(looks_like_cli_args(&os_args(&["--data-dir", "/tmp/mt-data", "init"])));
        assert!(looks_like_cli_args(&os_args(&["export"])));
        assert!(looks_like_cli_args(&os_args(&["import", "--input", "a.mtrace"])));
        assert!(looks_like_cli_args(&os_args(&["trust"])));
        assert!(looks_like_cli_args(&os_args(&["restore", "--from", "b.db"])));
        assert!(looks_like_cli_args(&os_args(&["export-markdown"])));
        assert!(looks_like_cli_args(&os_args(&["rebuild-indexes"])));
        assert!(looks_like_cli_args(&os_args(&["reembed", "--offline-hash"])));
        assert!(looks_like_cli_args(&os_args(&["doctor"])));
        assert!(looks_like_cli_args(&os_args(&["auth-url"])));
    }

    #[test]
    fn help_version_and_invalid_cli_flags_stay_on_cli_side() {
        assert!(looks_like_cli_args(&os_args(&["--help"])));
        assert!(looks_like_cli_args(&os_args(&["-V"])));
        assert!(looks_like_cli_args(&os_args(&["mcp", "--not-a-real-flag"])));
        assert!(looks_like_cli_args(&os_args(&["doctor", "--restore-check"])));
    }
}

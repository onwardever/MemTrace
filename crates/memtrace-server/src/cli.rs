use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use memtrace_core::signing::generate_ed25519_keypair;
use memtrace_core::types::ScopeName;
use memtrace_mtrace::TransferService;
use memtrace_store::authz::{generate_random_token_hex, sha256_hex_tag};
use memtrace_store::{AuthContext, Store};

use crate::app::{build_runtime_with_store, store_config_for, transfer_config_for, AppState};
use crate::bench::{run_phase0_bench, BenchOptions};
use crate::config::MemTraceConfig;
use crate::doctor::run_doctor;
use crate::http::serve_listener;
use crate::stdio::{build_stdio_auth, run_stdio_local, run_stdio_proxy};

#[derive(Parser, Debug)]
#[command(name = "memtrace", version, about = "MemTrace Agent Memory & Context Database (MCP + PostgreSQL)")]
pub struct Cli {
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    #[arg(long, global = true)]
    pub database_url: Option<String>,
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    Serve(ServeArgs),
    Worker(ServeArgs),
    Mcp(McpArgs),
    Migrate,
    Doctor,
    Transfer(TransferCmd),
    Space(SpaceCmd),
    Mount(MountCmd),
    Token(TokenCmd),
    Keygen(KeygenArgs),
    Bench(BenchArgs),
}

#[derive(Args, Debug)]
pub struct ServeArgs {
    #[arg(long)]
    pub listen: Option<String>,
    #[arg(long, default_value_t = false)]
    pub no_worker: bool,
    #[arg(long, default_value_t = false)]
    pub no_migrate: bool,
}

#[derive(Args, Debug)]
pub struct McpArgs {
    #[arg(long, default_value_t = false)]
    pub stdio: bool,
    #[arg(long, default_value_t = false)]
    pub migrate: bool,
    #[arg(long)]
    pub mount: Option<String>,
    #[arg(long)]
    pub proxy: Option<String>,
    #[arg(long)]
    pub bearer: Option<String>,
    #[arg(long, default_value = "local:owner")]
    pub principal: String,
    #[arg(long)]
    pub scopes: Option<String>,
}

#[derive(Args, Debug)]
pub struct KeygenArgs {
    #[arg(long, default_value = "./keys")]
    pub out_dir: PathBuf,
}

#[derive(Args, Debug)]
pub struct BenchArgs {
    #[arg(long, default_value_t = 100_000)]
    pub vectors: usize,
    #[arg(long, default_value_t = 10_000)]
    pub spaces: usize,
    #[arg(long, default_value_t = 24)]
    pub queries: usize,
    #[arg(long, default_value_t = 128)]
    pub ef_search: i32,
    #[arg(long, default_value = "benchmarks/phase0-local.json")]
    pub output: PathBuf,
    #[arg(long, default_value_t = false)]
    pub reuse_existing: bool,
}

#[derive(Args, Debug)]
pub struct TokenCmd {
    #[command(subcommand)]
    pub action: TokenAction,
}

#[derive(Subcommand, Debug)]
pub enum TokenAction {
    Issue(TokenIssueArgs),
    Revoke(TokenRevokeArgs),
}

#[derive(Args, Debug)]
pub struct TokenIssueArgs {
    #[arg(long, default_value = "local:owner")]
    pub principal: String,
    #[arg(long)]
    pub scopes: Option<String>,
    #[arg(long)]
    pub tenant_id: Option<Uuid>,
    #[arg(long, default_value_t = 365)]
    pub days: i64,
    #[arg(long)]
    pub space_ids: Option<Vec<Uuid>>,
}

#[derive(Args, Debug)]
pub struct TokenRevokeArgs {
    #[arg(long)]
    pub key_id: Uuid,
}

#[derive(Args, Debug)]
pub struct MountCmd {
    #[command(subcommand)]
    pub action: MountAction,
}

#[derive(Subcommand, Debug)]
pub enum MountAction {
    Create(MountCreateArgs),
    List,
    Revoke(MountRevokeArgs),
}

#[derive(Args, Debug)]
pub struct MountCreateArgs {
    #[arg(long)]
    pub space_id: Uuid,
    #[arg(long, default_value = "live_ro")]
    pub mode: String,
    #[arg(long, default_value = "memtrace-mounted")]
    pub name: String,
    #[arg(long, default_value = "provenance_preserve")]
    pub identity_policy: String,
    #[arg(long, default_value_t = 86_400)]
    pub ttl_seconds: i64,
    #[arg(long)]
    pub ref_name: Option<String>,
    #[arg(long)]
    pub principal: Option<String>,
}

#[derive(Args, Debug)]
pub struct MountRevokeArgs {
    #[arg(long)]
    pub mount_id: Option<String>,
    #[arg(long)]
    pub mount_profile_id: Option<String>,
    #[arg(long)]
    pub principal: Option<String>,
}

#[derive(Args, Debug)]
pub struct TransferCmd {
    #[command(subcommand)]
    pub action: TransferAction,
}

#[derive(Subcommand, Debug)]
pub enum TransferAction {
    Export(TransferExportArgs),
    Import(TransferImportArgs),
    Plan(TransferImportArgs),
}

#[derive(Args, Debug, Clone)]
pub struct TransferExportArgs {
    #[arg(long)]
    pub space_id: Uuid,
    #[arg(long)]
    pub branch_id: Option<Uuid>,
    #[arg(long, default_value = "snapshot")]
    pub package_kind: String,
    #[arg(long)]
    pub from_commit_id: Option<Uuid>,
    #[arg(long)]
    pub commit_id: Option<Uuid>,
    #[arg(long)]
    pub redaction_profile: Option<String>,
    #[arg(long, default_value_t = true)]
    pub include_vectors: bool,
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[arg(long)]
    pub signing_key_file: Option<PathBuf>,
    #[arg(long)]
    pub age_passphrase: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct TransferImportArgs {
    #[arg(long)]
    pub input: PathBuf,
    #[arg(long)]
    pub target_space_id: Option<Uuid>,
    #[arg(long)]
    pub target_branch_id: Option<Uuid>,
    #[arg(long, default_value = "into_new_space")]
    pub conflict_policy: String,
    #[arg(long)]
    pub pin_key: Vec<String>,
    #[arg(long, default_value_t = false)]
    pub allow_unsigned: bool,
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,
    #[arg(long)]
    pub age_passphrase: Option<String>,
}

#[derive(Args, Debug)]
pub struct SpaceCmd {
    #[command(subcommand)]
    pub action: SpaceAction,
}

#[derive(Subcommand, Debug)]
pub enum SpaceAction {
    Create {
        #[arg(long, default_value = "agent_experience")]
        kind: String,
        #[arg(long)]
        principal: Option<String>,
    },
    List,
    Export(TransferExportArgs),
    Import(TransferImportArgs),
    Rebalance {
        #[arg(long)]
        space_id: Uuid,
        #[arg(long)]
        target_shard_group: i32,
        #[arg(long)]
        principal: Option<String>,
    },
}

fn init_tracing(default_filter: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn load_cfg(cli: &Cli) -> anyhow::Result<MemTraceConfig> {
    let cfg_path = cli.config.clone().or_else(|| {
        std::env::var("MEMTRACE_CONFIG").ok().filter(|s| !s.trim().is_empty()).map(PathBuf::from)
    });
    let mut cfg = match &cfg_path {
        Some(p) => MemTraceConfig::from_toml_file(p)?,
        None => MemTraceConfig::default(),
    };
    if let Some(u) = &cli.database_url {
        cfg.database_url = u.clone();
    }
    cfg.apply_env_overrides();
    Ok(cfg)
}

fn cli_auth(cfg: &MemTraceConfig, principal: Option<&str>) -> AuthContext {
    let p = principal.unwrap_or("local:owner");
    let mut a = AuthContext::new(cfg.default_tenant_id, p, ScopeName::all().iter().copied())
        .unwrap_or_else(|_| AuthContext::system_worker(cfg.default_tenant_id));
    a.persona_transfer_authorized = true;
    a
}

fn print_json(v: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn build_transfer_override(
    state: &Arc<AppState>,
    signing_key_file: Option<&PathBuf>,
    age_passphrase: Option<&str>,
    pin_keys: &[String],
    allow_unsigned: bool,
) -> anyhow::Result<Arc<TransferService>> {
    let mut tcfg = transfer_config_for(&state.cfg);
    if let Some(kf) = signing_key_file {
        tcfg.signing_private_key_pem = Some(std::fs::read_to_string(kf)?);
    }
    if let Some(p) = age_passphrase {
        tcfg.age_passphrase = Some(p.to_string());
    }
    let ts = TransferService::new(state.engine.clone(), tcfg);
    for k in pin_keys {
        ts.pin_trusted_signer(k);
    }
    if allow_unsigned {
        ts.set_allow_unsigned_local(true);
    }
    state.engine.set_transfer_handler(ts.clone());
    Ok(ts)
}

async fn do_transfer_export(state: &Arc<AppState>, args: &TransferExportArgs, principal: Option<&str>) -> anyhow::Result<Value> {
    let ts = build_transfer_override(
        state,
        args.signing_key_file.as_ref(),
        args.age_passphrase.as_deref(),
        &[],
        false,
    )?;
    let auth = cli_auth(&state.cfg, principal);
    let mut input = json!({
        "action": "export",
        "space_id": args.space_id,
        "package_kind": args.package_kind,
        "include_vectors": args.include_vectors,
    });
    if let Some(b) = args.branch_id { input["branch_id"] = json!(b); }
    if let Some(fc) = args.from_commit_id { input["from_commit_id"] = json!(fc); }
    if let Some(tc) = args.commit_id { input["commit_id"] = json!(tc); }
    if let Some(rp) = &args.redaction_profile { input["redaction_profile"] = json!(rp); }

    let mut out = state.engine.execute_tool(&auth, "memtrace_transfer", &input).await?;

    if let Some(pass) = &args.age_passphrase {
        if let Some(local) = out["report"]["local_path"].as_str() {
            let raw = std::fs::read(local)?;
            let enc = memtrace_mtrace::crypto::age_encrypt_passphrase(&raw, pass).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let enc_path = format!("{local}.age");
            std::fs::write(&enc_path, &enc)?;
            out["report"]["encrypted_path"] = json!(enc_path);
        }
    }

    if let Some(dest) = &args.out {
        let local = out["report"]["local_path"].as_str().unwrap_or("").to_string();
        let src = PathBuf::from(&local);
        if dest.extension().map(|e| e == "oci").unwrap_or(false) || dest.to_string_lossy().ends_with(".oci") {
            let files = ts.load_files_from_local_path(&src)?;
            ts.export_to_local_path(&files, dest)?;
        } else if let Some(enc_path) = out["report"]["encrypted_path"].as_str() {
            std::fs::copy(enc_path, dest)?;
        } else {
            std::fs::copy(&src, dest)?;
        }
        out["output_path"] = json!(dest.to_string_lossy());
    }
    Ok(out)
}

async fn do_transfer_import(state: &Arc<AppState>, args: &TransferImportArgs, execute: bool, principal: Option<&str>) -> anyhow::Result<Value> {
    let ts = build_transfer_override(state, None, args.age_passphrase.as_deref(), &args.pin_key, args.allow_unsigned)?;
    let auth = cli_auth(&state.cfg, principal);

    if args.dry_run && execute {
        let url = if args.input.is_dir() {
            return Err(anyhow::anyhow!("dry_run tool path expects a file input; omit --dry-run for directory planning"));
        } else {
            format!("file://{}", args.input.canonicalize().unwrap_or_else(|_| args.input.clone()).display())
        };
        let mut dry_input = json!({
            "action": "import",
            "dry_run": true,
            "upload_url": url,
            "conflict_policy": args.conflict_policy,
        });
        if let Some(tsid) = args.target_space_id { dry_input["target_space_id"] = json!(tsid); }
        return state
            .engine
            .execute_tool(&auth, "memtrace_transfer", &dry_input)
            .await
            .map_err(|e| anyhow::anyhow!(e.public_message()));
    }

    let mut plan_input = json!({ "conflict_policy": args.conflict_policy });
    if let Some(tsid) = args.target_space_id { plan_input["target_space_id"] = json!(tsid); }
    if let Some(tbid) = args.target_branch_id { plan_input["target_branch_id"] = json!(tbid); }

    let plan = ts
        .import_plan_from_path(&auth, &args.input, &plan_input, None)
        .await
        .map_err(|e| anyhow::anyhow!("import_plan failed: {}", e.public_message()))?;

    if !execute || args.dry_run {
        return Ok(plan);
    }

    let plan_id = plan["import_plan_id"].as_str().unwrap_or("").to_string();
    let plan_hash = plan["plan_hash"].as_str().unwrap_or("").to_string();
    let exec_in = json!({
        "action": "import",
        "dry_run": false,
        "import_plan_id": plan_id,
        "plan_hash": plan_hash,
    });
    let receipt = state
        .engine
        .execute_tool(&auth, "memtrace_transfer", &exec_in)
        .await
        .map_err(|e| anyhow::anyhow!("import execute failed: {}", e.public_message()))?;
    Ok(json!({"import_plan_id": plan_id, "plan_hash": plan_hash, "receipt": receipt}))
}

pub async fn run_from_args() -> anyhow::Result<()> {
    let cli = Cli::parse();
    run_with_cli(cli).await
}

pub async fn run_with_cli(cli: Cli) -> anyhow::Result<()> {
    let is_stdio_local = matches!(&cli.command, Commands::Mcp(m) if m.proxy.is_none());
    if is_stdio_local {
        init_tracing("warn");
    } else {
        init_tracing("info");
    }

    match &cli.command {
        Commands::Migrate => {
            let cfg = load_cfg(&cli)?;
            ensure_database_exists(&cfg.database_url).await?;
            let store = Store::connect(store_config_for(&cfg)).await?;
            let applied = store.migrate().await?;
            let shard_databases_migrated = store.ensure_shard_databases_migrated().await?;
            print_json(&json!({"ok": true, "applied": applied, "database": redact_db_url(&cfg.database_url), "shard_databases_migrated": shard_databases_migrated}))?;
            return Ok(());
        }
        Commands::Doctor => {
            let cfg = load_cfg(&cli)?;
            let store = Store::connect(store_config_for(&cfg)).await?;
            let (ok, report) = run_doctor(store).await?;
            print_json(&report)?;
            if !ok {
                std::process::exit(1);
            }
            return Ok(());
        }
        Commands::Keygen(k) => {
            std::fs::create_dir_all(&k.out_dir)?;
            let kp = generate_ed25519_keypair();
            let priv_path = k.out_dir.join("ed25519-private.pem");
            let pub_path = k.out_dir.join("ed25519-public.pem");
            std::fs::write(&priv_path, &kp.private_key_pkcs8_pem)?;
            std::fs::write(&pub_path, &kp.public_key_pem)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&priv_path, std::fs::Permissions::from_mode(0o600))?;
            }
            print_json(&json!({
                "key_id": kp.key_id,
                "private_key_file": priv_path.to_string_lossy(),
                "public_key_file": pub_path.to_string_lossy(),
                "public_key_pem": kp.public_key_pem,
            }))?;
            return Ok(());
        }
        Commands::Mcp(m) if m.proxy.is_some() => {
            let token = m.bearer.clone()
                .or_else(|| std::env::var("MEMTRACE_API_KEY").ok())
                .or_else(|| std::env::var("MEMTRACE_BEARER_TOKEN").ok());
            run_stdio_proxy(m.proxy.clone().unwrap_or_default(), token, Vec::new()).await?;
            return Ok(());
        }
        _ => {}
    }

    let mut cfg = load_cfg(&cli)?;
    let store_only = Store::connect(store_config_for(&cfg)).await?;

    match &cli.command {
        Commands::Worker(s) => {
            let mut wcfg = cfg.clone();
            wcfg.enable_worker = true;
            let state = build_runtime_with_store(wcfg, store_only.clone(), !s.no_migrate).await?;
            let ct = CancellationToken::new();
            let ct_clone = ct.clone();
            tokio::spawn(async move {
                shutdown_signal().await;
                ct_clone.cancel();
            });
            let worker_handle = crate::http::spawn_background_worker(state.clone(), ct.clone());
            tokio::select! {
                _ = ct.cancelled() => {},
                _ = worker_handle => {},
            }
            ct.cancel();
        }
        Commands::Serve(s) => {
            if let Some(l) = &s.listen {
                cfg.listen = l.clone();
            }
            if s.no_worker {
                cfg.enable_worker = false;
            }
            if cfg.public_base_url == "http://127.0.0.1:8765" {
                cfg.public_base_url = format!("http://{}", cfg.listen);
            }
            let state = build_runtime_with_store(cfg.clone(), store_only.clone(), !s.no_migrate).await?;
            let listener = tokio::net::TcpListener::bind(&cfg.listen).await?;
            let local_addr = listener.local_addr()?;
            let bound_json = json!({"event": "listening", "listen": local_addr.to_string(), "mcp_url": format!("http://{local_addr}/mcp")});
            println!("{}", serde_json::to_string(&bound_json)?);
            std::io::stdout().flush()?;
            let ct = CancellationToken::new();
            let ct_clone = ct.clone();
            tokio::spawn(async move {
                shutdown_signal().await;
                ct_clone.cancel();
            });
            serve_listener(state, listener, ct).await?;
        }
        Commands::Mcp(m) => {
            let state = build_runtime_with_store(cfg.clone(), store_only.clone(), m.migrate).await?;
            let scopes: Vec<String> = m.scopes.as_deref().map(|s| s.split(',').map(|x| x.trim().to_string()).collect()).unwrap_or_default();
            let auth = build_stdio_auth(cfg.default_tenant_id, &m.principal, &scopes)?;
            run_stdio_local(state, auth, m.mount.clone()).await?;
        }
        Commands::Bench(b) => {
            let state = build_runtime_with_store(cfg.clone(), store_only.clone(), true).await?;
            let report = run_phase0_bench(state.store.clone(), BenchOptions {
                vectors: b.vectors, spaces: b.spaces, queries: b.queries, ef_search: b.ef_search, seed: 42, output: b.output.clone(), reuse_existing: b.reuse_existing,
            }).await?;
            print_json(&json!({
                "ok": true,
                "output": b.output.to_string_lossy(),
                "data_load_seconds": report["data_load_seconds"],
                "vector_hnsw_filtered": report["vector_hnsw_filtered"],
                "bm25_filtered": report["bm25_filtered"],
            }))?;
        }
        Commands::Token(t) => match &t.action {
            TokenAction::Issue(a) => {
                let token = format!("mtk_{}", generate_random_token_hex(24));
                let hash = sha256_hex_tag(&token);
                let key_id = Uuid::now_v7();
                let tenant = a.tenant_id.unwrap_or(cfg.default_tenant_id);
                let scopes: Vec<String> = match &a.scopes {
                    Some(s) => s.split(',').map(|x| x.trim().to_string()).collect(),
                    None => ScopeName::all().iter().map(|s| s.as_str().to_string()).collect(),
                };
                let exp = chrono::Utc::now() + chrono::Duration::days(a.days.max(1));
                sqlx::query(
                    "INSERT INTO api_keys (tenant_id, key_id, key_hash, principal_id, scopes, space_ids, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(tenant).bind(key_id).bind(&hash).bind(&a.principal).bind(&scopes).bind(&a.space_ids).bind(exp)
                .execute(&store_only.admin_pool)
                .await?;
                print_json(&json!({"key_id": key_id, "token": token, "principal": a.principal, "scopes": scopes, "expires_at": exp.to_rfc3339(), "note": "store this token now; only its SHA-256 hash is persisted"}))?;
            }
            TokenAction::Revoke(a) => {
                let r = sqlx::query("UPDATE api_keys SET revoked_at=clock_timestamp() WHERE key_id=$1 AND revoked_at IS NULL")
                    .bind(a.key_id).execute(&store_only.admin_pool).await?;
                print_json(&json!({"revoked": r.rows_affected() > 0, "key_id": a.key_id}))?;
            }
        },
        Commands::Mount(m) => {
            let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
            let (principal, input) = match &m.action {
                MountAction::Create(a) => {
                    let mut sr = json!({"space_id": a.space_id, "mode": a.mode});
                    if let Some(rn) = &a.ref_name { sr["ref_name"] = json!(rn); }
                    (a.principal.clone(), json!({
                        "action": "create", "name": a.name, "identity_policy": a.identity_policy,
                        "ttl_seconds": a.ttl_seconds, "space_refs": [sr],
                    }))
                }
                MountAction::List => (None, json!({"action": "list"})),
                MountAction::Revoke(a) => {
                    let mut v = json!({"action": "revoke"});
                    if let Some(mid) = &a.mount_id { v["mount_id"] = json!(mid); }
                    if let Some(mp) = &a.mount_profile_id { v["mount_profile_id"] = json!(mp); }
                    (a.principal.clone(), v)
                }
            };
            let auth = cli_auth(&cfg, principal.as_deref());
            let out = state.engine.execute_tool(&auth, "memtrace_mount", &input).await?;
            print_json(&out)?;
        }
        Commands::Space(s) => match &s.action {
            SpaceAction::Create { kind, principal } => {
                let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
                let auth = cli_auth(&cfg, principal.as_deref());
                let out = state.engine.create_space(&auth, kind, &json!({})).await?;
                print_json(&out)?;
            }
            SpaceAction::Rebalance { space_id, target_shard_group, principal } => {
                let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
                let auth = cli_auth(&cfg, principal.as_deref());
                let out = state.engine.rebalance_space(&auth, *space_id, *target_shard_group).await?;
                print_json(&out)?;
            }
            SpaceAction::List => {
                let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
                let auth = cli_auth(&cfg, None);
                let ids = state.engine.get_allowed_space_ids(&auth).await?;
                print_json(&json!({"space_ids": ids}))?;
            }
            SpaceAction::Export(e) => {
                let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
                let out = do_transfer_export(&state, e, None).await?;
                print_json(&out)?;
            }
            SpaceAction::Import(i) => {
                let state = build_runtime_with_store(cfg.clone(), store_only.clone(), false).await?;
                let out = do_transfer_import(&state, i, true, None).await?;
                print_json(&out)?;
            }
        },
        Commands::Transfer(t) => {
            let state = build_runtime_with_store(cfg.clone(), store_only.clone(), true).await?;
            match &t.action {
                TransferAction::Export(e) => {
                    let out = do_transfer_export(&state, e, None).await?;
                    print_json(&out)?;
                }
                TransferAction::Import(i) => {
                    let out = do_transfer_import(&state, i, true, None).await?;
                    print_json(&out)?;
                }
                TransferAction::Plan(i) => {
                    let out = do_transfer_import(&state, i, false, None).await?;
                    print_json(&out)?;
                }
            }
        }
        Commands::Migrate | Commands::Doctor | Commands::Keygen(_) => {}
    }

    Ok(())
}

async fn ensure_database_exists(url: &str) -> anyhow::Result<()> {
    let opts = sqlx::postgres::PgConnectOptions::from_str(url).map_err(|e| anyhow::anyhow!("invalid database url: {e}"))?;
    let Some(db_name) = opts.get_database().map(str::to_string).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if db_name == "postgres" {
        return Ok(());
    }
    let maint_opts = opts.clone().database("postgres");
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect_with(maint_opts).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname=$1)")
        .bind(&db_name).fetch_one(&pool).await?;
    if !exists {
        let quoted = format!("\"{}\"", db_name.replace('"', "\"\""));
        sqlx::query(&format!("CREATE DATABASE {quoted}")).execute(&pool).await?;
    }
    pool.close().await;
    Ok(())
}

fn redact_db_url(url: &str) -> String {
    if let Some(at) = url.find('@') {
        if let Some(scheme_end) = url.find("://") {
            return format!("{}://***@{}", &url[..scheme_end], &url[at + 1..]);
        }
    }
    url.to_string()
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = sigterm.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

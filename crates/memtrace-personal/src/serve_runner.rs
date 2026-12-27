use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;

use crate::auth::PersonalAuth;
use crate::auth_session::{open_url_in_browser, SessionStore};
use crate::db::{now_micros, DbPaths};
use crate::http_api::{read_or_create_token_file, serve_on_listener};
use crate::jobs::{spawn_job_worker, JobWorkerHandle};
use crate::{LocalResult, PersonalEngine, PersonalError};

pub fn default_data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MEMTRACE_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if cfg!(target_os = "windows") {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("MemTracePersonal");
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library/Application Support/MemTracePersonal");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/memtrace-personal");
    }
    PathBuf::from("./.memtrace-personal")
}

/// Options for starting the embedded local loopback HTTP/MCP server from a library consumer
/// (the `serve` CLI subcommand or the Tauri desktop shell).
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub listen: SocketAddr,
    pub no_worker: bool,
    pub open_browser: bool,
    pub log_stderr: bool,
    pub pair_ticket: Option<String>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8766),
            no_worker: false,
            open_browser: false,
            log_stderr: true,
            pair_ticket: None,
        }
    }
}

/// Handle to a running embedded `memtrace-personal` local server.
///
/// `shutdown(self)` consumes the handle, drains HTTP and the jobs worker, waits for queued
/// writes, runs a best-effort `wal_checkpoint(TRUNCATE)` and drops the engine so that all
/// database handles and the session lock are released before returning.
pub struct RunningLocalServer {
    port: u16,
    base_url: String,
    ui_url: String,
    data_dir: PathBuf,
    read_only: bool,
    shutdown_tx: Option<oneshot::Sender<()>>,
    http_join: Option<tokio::task::JoinHandle<io::Result<()>>>,
    worker: Option<JobWorkerHandle>,
    engine: Option<Arc<PersonalEngine>>,
}

impl std::fmt::Debug for RunningLocalServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningLocalServer")
            .field("port", &self.port)
            .field("base_url", &self.base_url)
            .field("data_dir", &self.data_dir)
            .field("read_only", &self.read_only)
            .finish()
    }
}

impl RunningLocalServer {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// One-time pairing URL containing `#t=<ticket>` for the first window to open.
    pub fn ui_url(&self) -> &str {
        &self.ui_url
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub async fn run_foreground_until_ctrl_c(mut self) -> LocalResult<()> {
        let mut http_join = self.http_join.take().expect("http_join always initialized");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                self.http_join = Some(http_join);
                self.shutdown().await
            }
            res = &mut http_join => {
                let early_err: Option<String> = match res {
                    Ok(Ok(())) => None,
                    Ok(Err(e)) => Some(format!("local HTTP server exited: {e}")),
                    Err(e) => Some(format!("local HTTP server task join error: {e}")),
                };
                self.shutdown().await?;
                match early_err {
                    Some(msg) => Err(PersonalError::internal(msg)),
                    None => Ok(()),
                }
            }
        }
    }

    pub async fn shutdown(mut self) -> LocalResult<()> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(j) = self.http_join.take() {
            let res = tokio::time::timeout(Duration::from_secs(10), j).await;
            if let Ok(Ok(Err(e))) = res {
                return Err(PersonalError::internal(format!("local HTTP server join error: {e}")));
            }
        }

        if let Some(mut wh) = self.worker.take() {
            wh.stop();
            if let Some(j) = wh.join.take() {
                let _ = tokio::time::timeout(Duration::from_secs(3), j).await;
            }
        }

        if let Some(engine) = self.engine.take() {
            if !self.read_only {
                let _ = tokio::time::timeout(Duration::from_secs(5), engine.db().checkpoint_wal_truncate()).await;
            }
            drop(engine);
        }

        Ok(())
    }
}

/// Opens the database, binds a loopback port (scanning up to 10 consecutive ports if occupied,
/// or an OS-assigned ephemeral port when `listen.port() == 0`), starts the optional job worker
/// and serves both the embedded Web UI (`/`) and MCP HTTP (`/mcp`) on the exact same router and
/// security middleware used by `memtrace-personal serve`.
pub async fn start_local_server(root: &Path, read_only: bool, opts: ServeOptions) -> LocalResult<RunningLocalServer> {
    let addr = opts.listen;
    if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(PersonalError::invalid_params(format!("MemTrace Personal only binds 127.0.0.1 loopback (got {addr})")));
    }

    let engine = PersonalEngine::open(root, read_only).await?;
    let auth = PersonalAuth::local_owner(engine.tenant_id(), read_only)?;
    let paths = DbPaths::from_root(root);
    let token = read_or_create_token_file(&paths).map_err(|e| PersonalError::internal(format!("read/create token failed: {e}")))?;

    let mut bound = None;
    for offset in 0..10u16 {
        let cand_port = if addr.port() == 0 { 0 } else { addr.port().checked_add(offset).unwrap_or(addr.port()) };
        let cand = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cand_port);
        match tokio::net::TcpListener::bind(cand).await {
            Ok(l) => {
                let real_port = l.local_addr().map(|la| la.port()).unwrap_or(cand_port);
                bound = Some((l, real_port));
                break;
            }
            Err(_) => continue,
        }
    }
    let Some((listener, port)) = bound else {
        return Err(PersonalError::business("MTX-PORT-UNAVAILABLE", format!("no free loopback port starting at {}", addr.port())));
    };

    let mut worker_handle = None;
    if !read_only && !opts.no_worker {
        worker_handle = Some(spawn_job_worker(engine.clone()));
    }

    let sessions = Arc::new(SessionStore::new());
    let ticket = match opts.pair_ticket.filter(|t| !t.trim().is_empty()) {
        Some(custom) => {
            sessions.register_custom_ticket(&custom);
            custom
        }
        None => sessions.mint_ticket(),
    };
    let base_url = format!("http://127.0.0.1:{port}");
    let ui_url = format!("{base_url}/#t={ticket}");

    if opts.log_stderr {
        let mut elog = io::stderr().lock();
        let _ = writeln!(elog, "MemTrace Personal local server listening on http://127.0.0.1:{port}");
        let _ = writeln!(elog, "MCP streamable HTTP endpoint: http://127.0.0.1:{port}/mcp (Authorization: Bearer token in {})", paths.root.join("server_token").display());
        let _ = writeln!(elog, "本机配对登录链接（10 分钟内一次性有效）:\n  {ui_url}");
        drop(elog);
    }

    let server_info = json!({
        "port": port,
        "pid": std::process::id(),
        "url": base_url,
        "started_at": now_micros(),
    });
    let _ = std::fs::write(paths.root.join("server.json"), serde_json::to_string_pretty(&server_info).unwrap_or_default());

    if opts.open_browser {
        open_url_in_browser(&ui_url);
    }

    let (tx, rx) = oneshot::channel::<()>();
    let engine_for_http = engine.clone();
    let http_join = tokio::spawn(async move {
        serve_on_listener(engine_for_http, auth, listener, token, sessions, async move {
            let _ = rx.await;
        })
        .await
    });

    Ok(RunningLocalServer {
        port,
        base_url,
        ui_url,
        data_dir: paths.root.clone(),
        read_only,
        shutdown_tx: Some(tx),
        http_join: Some(http_join),
        worker: worker_handle,
        engine: Some(engine),
    })
}

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use memtrace_core::search_text::redact_secrets;

use crate::error::{LocalResult, PersonalError};

pub const MEMTRACE_SERVER_KEY: &str = "memtrace";

#[derive(Debug, Clone)]
pub struct HostSpec {
    pub key: &'static str,
    pub display_name: &'static str,
    pub merge_key: &'static str,
    pub scenario: &'static str,
    pub format_source_url: &'static str,
    pub supports_cli_add: bool,
    pub http_type_field: &'static str,
}

pub fn host_specs() -> Vec<HostSpec> {
    vec![
        HostSpec {
            key: "claude-code",
            display_name: "Claude Code",
            merge_key: "mcpServers",
            scenario: "终端/CLI 编码智能体；支持一条 `claude mcp add` 命令完成挂载。",
            format_source_url: "https://docs.anthropic.com/en/docs/claude-code/mcp",
            supports_cli_add: true,
            http_type_field: "http",
        },
        HostSpec {
            key: "cursor",
            display_name: "Cursor",
            merge_key: "mcpServers",
            scenario: "AI IDE；在项目 `.cursor/mcp.json` 或全局 `~/.cursor/mcp.json` 配置 `mcpServers`。",
            format_source_url: "https://docs.cursor.com/context/model-context-protocol",
            supports_cli_add: false,
            http_type_field: "streamable-http",
        },
        HostSpec {
            key: "claude-desktop",
            display_name: "Claude Desktop",
            merge_key: "mcpServers",
            scenario: "桌面聊天客户端；在 `claude_desktop_config.json` 配置 `mcpServers`，改后需重启应用。",
            format_source_url: "https://modelcontextprotocol.io/quickstart/user",
            supports_cli_add: false,
            http_type_field: "http",
        },
        HostSpec {
            key: "vscode",
            display_name: "VS Code",
            merge_key: "servers",
            scenario: "VS Code 原生 MCP 配置键名是 `servers`（不是 `mcpServers`），放在用户 `mcp.json` 或项目 `.vscode/mcp.json`。",
            format_source_url: "https://code.visualstudio.com/docs/copilot/customization/mcp-servers",
            supports_cli_add: false,
            http_type_field: "http",
        },
    ]
}

pub fn find_host_spec(host: &str) -> LocalResult<HostSpec> {
    host_specs().into_iter().find(|h| h.key == host)
        .ok_or_else(|| PersonalError::invalid_params(format!("unsupported host '{host}' (expected claude-code | cursor | claude-desktop | vscode)")))
}

fn home_dir() -> LocalResult<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
        .ok_or_else(|| PersonalError::internal("cannot determine user home directory"))
}

fn appdata_dir(home: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    if cfg!(target_os = "windows") {
        return home.join("AppData/Roaming");
    }
    if cfg!(target_os = "macos") {
        return home.join("Library/Application Support");
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(x);
    }
    home.join(".config")
}

pub fn default_config_path_for_host(host: &str) -> LocalResult<PathBuf> {
    default_config_path_with_home(host, &home_dir()?)
}

pub fn default_config_path_with_home(host: &str, home: &Path) -> LocalResult<PathBuf> {
    let ad = appdata_dir(home);
    match host {
        "claude-code" => Ok(home.join(".claude.json")),
        "cursor" => Ok(home.join(".cursor/mcp.json")),
        "claude-desktop" => {
            if cfg!(target_os = "macos") {
                Ok(home.join("Library/Application Support/Claude/claude_desktop_config.json"))
            } else if cfg!(target_os = "windows") {
                Ok(ad.join("Claude/claude_desktop_config.json"))
            } else {
                Ok(home.join(".config/Claude/claude_desktop_config.json"))
            }
        }
        "vscode" => {
            if cfg!(target_os = "macos") {
                Ok(home.join("Library/Application Support/Code/User/mcp.json"))
            } else if cfg!(target_os = "windows") {
                Ok(ad.join("Code/User/mcp.json"))
            } else {
                Ok(home.join(".config/Code/User/mcp.json"))
            }
        }
        _ => Err(PersonalError::invalid_params(format!("unknown host '{host}'"))),
    }
}

pub fn placement_hint(host: &str) -> &'static str {
    match host {
        "claude-code" => "默认写入用户级 ~/.claude.json（所有项目可用）；项目级也可粘贴到项目根目录 .mcp.json 的 mcpServers 下",
        "cursor" => "默认写入全局 ~/.cursor/mcp.json；也可放到项目 .cursor/mcp.json 的 mcpServers 下",
        "claude-desktop" => "粘贴到 Claude Desktop 设置里「编辑配置」打开的 claude_desktop_config.json 的 mcpServers 下，保存后完全退出并重启 Claude Desktop",
        "vscode" => "粘贴到用户 mcp.json（命令面板执行 MCP: Open User Configuration）的 servers 下，或项目 .vscode/mcp.json 的 servers 下（注意不是 mcpServers）",
        _ => "",
    }
}

pub fn canonical_exe_string() -> LocalResult<String> {
    let exe = std::env::current_exe().map_err(|e| PersonalError::internal(format!("cannot resolve current_exe: {e}")))?;
    Ok(normalize_exe_path_string(&exe.to_string_lossy()))
}

pub fn normalize_exe_path_string(raw: &str) -> String {
    let mut s = raw.to_string();
    if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
        s = format!("\\\\{rest}");
    } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
        s = rest.to_string();
    }
    s
}

pub fn build_stdio_args(data_dir: &str, read_only: bool) -> Vec<String> {
    let mut args = vec![
        "mcp".to_string(),
        "--stdio".to_string(),
        "--data-dir".to_string(),
        data_dir.to_string(),
    ];
    if read_only {
        args.push("--read-only".to_string());
    }
    args
}

pub fn build_stdio_entry(
    exe_path: &str,
    data_dir: &str,
    read_only: bool,
    include_type_stdio: bool,
    extra_env: Option<&BTreeMap<String, String>>,
) -> Value {
    let args = build_stdio_args(data_dir, read_only);
    let mut entry = json!({"command": exe_path, "args": args});
    if include_type_stdio {
        entry["type"] = json!("stdio");
    }
    if let Some(env) = extra_env.filter(|m| !m.is_empty()) {
        entry["env"] = json!(env);
    }
    entry
}

pub fn build_http_entry(url: &str, bearer_token: &str, http_type_field: &str) -> Value {
    json!({
        "type": http_type_field,
        "url": url,
        "headers": {"Authorization": format!("Bearer {bearer_token}")},
    })
}

pub fn build_host_config_object(
    merge_key: &str,
    entry: Value,
) -> Value {
    json!({merge_key: {MEMTRACE_SERVER_KEY: entry}})
}

fn quote_double(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn claude_code_cli_add(exe_path: &str, data_dir: &str, read_only: bool, scope_user: bool) -> (String, Vec<String>) {
    let mut argv = vec!["claude".to_string(), "mcp".to_string(), "add".to_string()];
    if scope_user {
        argv.push("--scope".to_string());
        argv.push("user".to_string());
    }
    argv.push(MEMTRACE_SERVER_KEY.to_string());
    argv.push("--".to_string());
    argv.push(exe_path.to_string());
    for a in build_stdio_args(data_dir, read_only) {
        argv.push(a);
    }
    let mut s = String::new();
    for (i, a) in argv.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        if a.starts_with('-') || a == "claude" || a == "mcp" || a == "add" || a == "user" || a == MEMTRACE_SERVER_KEY {
            s.push_str(a);
        } else {
            s.push_str(&quote_double(a));
        }
    }
    (s, argv)
}

pub fn merge_mcp_config_json(
    existing_raw: Option<&str>,
    merge_key: &str,
    server_key: &str,
    entry: Value,
) -> LocalResult<Value> {
    let mut base: Value = match existing_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => {
            let v: Value = serde_json::from_str(text).map_err(|e| {
                PersonalError::business("MTX-CONFIG-PARSE", format!("existing config is not valid JSON; original file left untouched: {e}"))
            })?;
            if !v.is_object() {
                return Err(PersonalError::business("MTX-CONFIG-PARSE", "existing config top-level JSON must be an object; refusing to overwrite"));
            }
            v
        }
        None => json!({}),
    };

    let obj = base.as_object_mut().unwrap();
    let mk = obj.entry(merge_key.to_string()).or_insert_with(|| json!({}));
    if mk.is_null() {
        *mk = json!({});
    }
    if !mk.is_object() {
        return Err(PersonalError::business("MTX-CONFIG-PARSE", format!("existing '{merge_key}' field is not a JSON object; refusing to overwrite")));
    }
    mk.as_object_mut().unwrap().insert(server_key.to_string(), entry);
    Ok(base)
}

pub fn pretty_json(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string());
    s.push('\n');
    s
}

pub fn inspect_config_value_at_path(path: &Path, merge_key: &str) -> LocalResult<Value> {
    if !path.exists() {
        return Ok(json!({
            "config_path": path.display().to_string(), "file_exists": false, "already_configured": false,
            "memtrace_keys": [], "other_server_count": 0, "other_server_names": [], "parse_error": Value::Null,
        }));
    }
    let meta = std::fs::metadata(path).map_err(|e| PersonalError::internal(e.to_string()))?;
    if !meta.is_file() {
        return Err(PersonalError::invalid_params(format!("config path {} is not a regular file", path.display())));
    }
    if meta.len() > 16 * 1024 * 1024 {
        return Err(PersonalError::invalid_params("config file larger than 16 MiB safety limit"));
    }
    let raw = std::fs::read_to_string(path)?;
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) if v.is_object() => {
            let empty = serde_json::Map::new();
            let servers = v.get(merge_key).and_then(Value::as_object).unwrap_or(&empty);
            let mut mem_keys: Vec<String> = Vec::new();
            let mut other_names: Vec<String> = Vec::new();
            for (k, entry) in servers {
                let cmd_match = entry.get("command").and_then(Value::as_str).map(|c| c.to_lowercase().contains("memtrace-personal")).unwrap_or(false);
                if k == MEMTRACE_SERVER_KEY || k == "memtrace-personal" || cmd_match {
                    mem_keys.push(k.clone());
                } else {
                    other_names.push(k.clone());
                }
            }
            other_names.sort();
            Ok(json!({
                "config_path": path.display().to_string(), "file_exists": true, "already_configured": !mem_keys.is_empty(),
                "memtrace_keys": mem_keys, "other_server_count": other_names.len(),
                "other_server_names": other_names.iter().take(20).cloned().collect::<Vec<_>>(),
                "parse_error": Value::Null,
            }))
        }
        Ok(_) => Ok(json!({
            "config_path": path.display().to_string(), "file_exists": true, "already_configured": false,
            "memtrace_keys": [], "other_server_count": 0, "other_server_names": [],
            "parse_error": "top-level JSON is not an object",
        })),
        Err(e) => Ok(json!({
            "config_path": path.display().to_string(), "file_exists": true, "already_configured": false,
            "memtrace_keys": [], "other_server_count": 0, "other_server_names": [],
            "parse_error": format!("invalid JSON: {e}"),
        })),
    }
}

pub struct McpPreviewRequest<'a> {
    pub host: &'a str,
    pub mode: &'a str, // "stdio" or "http"
    pub read_only: bool,
    pub config_path: Option<&'a Path>,
    pub mcp_http_url: &'a str,
    pub bearer_token: &'a str,
    pub data_dir: &'a Path,
    pub exe_path: &'a str,
}

pub fn build_mcp_preview(req: &McpPreviewRequest<'_>) -> LocalResult<Value> {
    let spec = find_host_spec(req.host)?;
    let target_path = match req.config_path {
        Some(p) => p.to_path_buf(),
        None => default_config_path_for_host(req.host)?,
    };
    let status = inspect_config_value_at_path(&target_path, spec.merge_key)?;

    let entry = if req.mode == "http" {
        build_http_entry(req.mcp_http_url, req.bearer_token, spec.http_type_field)
    } else {
        let exe = req.exe_path.to_string();
        let dir = req.data_dir.to_string_lossy().to_string();
        build_stdio_entry(&exe, &dir, req.read_only, req.host == "vscode", None)
    };
    let config_obj = build_host_config_object(spec.merge_key, entry.clone());
    let config_text = pretty_json(&config_obj);

    let (cli_command, cli_argv) = if spec.supports_cli_add {
        let (c, a) = claude_code_cli_add(req.exe_path, &req.data_dir.to_string_lossy(), req.read_only, true);
        (json!(c), json!(a))
    } else {
        (Value::Null, Value::Null)
    };

    let file_name = target_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "mcp.json".into());
    Ok(json!({
        "host": spec.key,
        "host_display_name": spec.display_name,
        "scenario": spec.scenario,
        "mode": req.mode,
        "read_only": req.read_only,
        "merge_key": spec.merge_key,
        "uses_servers_key_not_mcpservers": spec.merge_key == "servers",
        "server_key": MEMTRACE_SERVER_KEY,
        "entry": entry,
        "config_object": config_obj,
        "config_text": config_text,
        "target_file_path": target_path.display().to_string(),
        "target_file_name": file_name,
        "placement_hint": placement_hint(spec.key),
        "format_source_url": spec.format_source_url,
        "supports_cli_add": spec.supports_cli_add,
        "cli_command": cli_command,
        "cli_command_argv": cli_argv,
        "mcp_http_url": req.mcp_http_url,
        "http_auth_hint": "stdio 模式免 Token（推荐）。HTTP 模式鉴权令牌保存在数据目录的 server_token 文件中，或在 URL 配置 headers.Authorization 填 Bearer 令牌。",
        "bearer_token": req.bearer_token,
        "status": status,
    }))
}

pub fn apply_mcp_config_to_path(
    path: &Path,
    merge_key: &str,
    server_key: &str,
    entry: Value,
) -> LocalResult<Value> {
    if path.to_string_lossy().is_empty() || path.file_name().is_none() {
        return Err(PersonalError::invalid_params("invalid target config file path"));
    }
    // 1. Read + parse + merge ENTIRELY in memory first. Any parse/type failure aborts with ZERO filesystem writes.
    let existing_raw: Option<String> = if path.exists() {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(PersonalError::invalid_params("target config path is not a regular file"));
        }
        if meta.len() > 16 * 1024 * 1024 {
            return Err(PersonalError::invalid_params("config file larger than 16 MiB safety limit"));
        }
        Some(std::fs::read_to_string(path)?)
    } else {
        None
    };
    let merged = merge_mcp_config_json(existing_raw.as_deref(), merge_key, server_key, entry)?;
    let out_text = pretty_json(&merged);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // 2. Backup original file to <filename>.bak-<timestamp> before overwriting.
    let mut backup_path_str: Option<String> = None;
    if let Some(raw) = &existing_raw {
        let fname = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "config.json".into());
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        let mut bak = path.with_file_name(format!("{fname}.bak-{stamp}"));
        if bak.exists() {
            bak = path.with_file_name(format!("{fname}.bak-{stamp}-{}", &uuid::Uuid::new_v4().simple().to_string()[..4]));
        }
        std::fs::write(&bak, raw.as_bytes())?;
        backup_path_str = Some(bak.display().to_string());
    }

    // 3. Atomic write via sibling temp file + rename.
    let fname = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "config.json".into());
    let tmp = path.with_file_name(format!(".{fname}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, out_text.as_bytes())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(PersonalError::internal(format!("atomic rename config failed: {e}")));
    }

    let mut other_preserved: Vec<String> = Vec::new();
    if let Some(servers) = merged.get(merge_key).and_then(Value::as_object) {
        for k in servers.keys() {
            if k != server_key {
                other_preserved.push(k.clone());
            }
        }
    }
    other_preserved.sort();

    Ok(json!({
        "applied": true,
        "config_path": path.display().to_string(),
        "backup_path": backup_path_str,
        "other_mcp_servers_preserved": other_preserved,
        "message": format!("已写入 {}（原有文件已备份为 .bak 后缀副本，其他 MCP 服务器配置完整保留）", path.display()),
    }))
}

async fn write_rpc_line(stdin: &mut tokio::process::ChildStdin, v: &Value) -> Result<(), String> {
    let mut s = serde_json::to_string(v).map_err(|e| e.to_string())?;
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.map_err(|e| format!("write to MCP stdin failed: {e}"))?;
    stdin.flush().await.map_err(|e| format!("flush MCP stdin failed: {e}"))
}

async fn read_rpc_response<R: AsyncBufRead + Unpin>(reader: &mut R, want_id: i64, timeout_d: Duration) -> Result<Value, String> {
    let fut = async {
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.map_err(|e| format!("read MCP stdout failed: {e}"))?;
            if n == 0 {
                return Err("MCP stdio subprocess closed stdout before expected response (EOF)".to_string());
            }
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(&line)
                .map_err(|e| format!("non-JSON line on stdio stdout (protocol polluted): {} ({e})", line.chars().take(120).collect::<String>()))?;
            if v.get("id").and_then(Value::as_i64) == Some(want_id) {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    return Err(format!("JSON-RPC error response: {err}"));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    };
    tokio::time::timeout(timeout_d, fut).await.map_err(|_| format!("timed out after {:.1}s waiting for JSON-RPC id={want_id}", timeout_d.as_secs_f32()))?
}

pub async fn stdio_self_check(exe_path: &Path, data_dir: &Path, read_only_child: bool, timeout_d: Duration) -> Value {
    let t0 = Instant::now();
    let exe_str = normalize_exe_path_string(&exe_path.to_string_lossy());
    let dir_str = data_dir.to_string_lossy().to_string();
    let entry = build_stdio_entry(&exe_str, &dir_str, read_only_child, false, None);

    let run_result = run_stdio_session(&entry, data_dir, timeout_d).await;
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let secs = elapsed_ms as f64 / 1000.0;

    match run_result {
        Ok(tools) => {
            let count = tools.len();
            let msg = format!("自检通过：你的 AI 将能用这 {count} 个工具读写本记忆库（耗时 {secs:.2}s）");
            json!({
                "ok": true, "tool_count": count, "elapsed_ms": elapsed_ms, "recall_ok": true,
                "command": exe_str, "args": entry["args"],
                "tools": tools, "message": msg,
            })
        }
        Err((stage, detail, stderr_tail)) => {
            json!({
                "ok": false, "elapsed_ms": elapsed_ms, "error_stage": stage, "detail": detail,
                "stderr_tail": stderr_tail, "command": exe_str, "args": entry["args"],
                "message": format!("stdio 自检未通过（阶段：{stage}）：{detail}"),
            })
        }
    }
}

async fn run_stdio_session(entry: &Value, _data_dir: &Path, total_timeout: Duration) -> Result<Vec<String>, (String, String, String)> {
    let command = entry["command"].as_str().unwrap_or("").to_string();
    let args: Vec<String> = entry["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();

    let mut cmd = tokio::process::Command::new(&command);
    cmd.args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if let Some(env_map) = entry.get("env").and_then(Value::as_object) {
        for (k, v) in env_map {
            if let Some(s) = v.as_str() {
                cmd.env(k, s);
            }
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Err(("spawn".to_string(), format!("无法启动子进程 '{command}': {e}"), String::new())),
    };

    let stderr_ring: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let stderr_task = child.stderr.take().map(|mut se| {
        let ring = stderr_ring.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match se.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut r) = ring.lock() {
                            r.extend_from_slice(&buf[..n]);
                            let excess = r.len().saturating_sub(16384);
                            if excess > 0 {
                                r.drain(..excess);
                            }
                        }
                    }
                }
            }
        })
    });

    let stderr_snapshot = |ring: &Arc<Mutex<Vec<u8>>>| -> String {
        let raw = ring.lock().map(|r| r.clone()).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let start = lines.len().saturating_sub(12);
        let tail = lines[start..].join("\n");
        let (clean, _) = redact_secrets(&tail);
        clean.chars().take(3000).collect()
    };

    let inner = async {
        let mut stdin = child.stdin.take().ok_or_else(|| ("spawn".to_string(), "child stdin unavailable".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| ("spawn".to_string(), "child stdout unavailable".into()))?;
        let mut br = BufReader::new(stdout);

        // 1. initialize
        write_rpc_line(&mut stdin, &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "memtrace-stdio-selfcheck", "version": "1.0"}},
        })).await.map_err(|e| ("initialize_write".to_string(), e))?;
        read_rpc_response(&mut br, 1, Duration::from_secs(10)).await.map_err(|e| ("initialize".to_string(), e))?;

        // 2. initialized notification
        write_rpc_line(&mut stdin, &json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}))
            .await.map_err(|e| ("initialized_notify".to_string(), e))?;

        // 3. tools/list
        write_rpc_line(&mut stdin, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}))
            .await.map_err(|e| ("tools_list_write".to_string(), e))?;
        let tl = read_rpc_response(&mut br, 2, Duration::from_secs(10)).await.map_err(|e| ("tools/list".to_string(), e))?;
        let tools_arr = tl.get("tools").and_then(Value::as_array).ok_or_else(|| ("tools/list".to_string(), "tools/list result missing tools array".to_string()))?;
        if tools_arr.len() != 12 {
            return Err(("tools/list".to_string(), format!("expected 12 tools, got {}", tools_arr.len())));
        }
        let tool_names: Vec<String> = tools_arr.iter().filter_map(|t| t.get("name").and_then(Value::as_str)).map(str::to_string).collect();

        // 4. tools/call memtrace_recall (read-only call on self-check word)
        write_rpc_line(&mut stdin, &json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "memtrace_recall", "arguments": {"query": "自检", "top_k": 1}},
        })).await.map_err(|e| ("tools_call_write".to_string(), e))?;
        let call_res = read_rpc_response(&mut br, 3, Duration::from_secs(15)).await.map_err(|e| ("memtrace_recall".to_string(), e))?;
        if call_res.get("isError").and_then(Value::as_bool).unwrap_or(false) {
            return Err(("memtrace_recall".to_string(), format!("recall returned isError=true: {}", call_res.to_string().chars().take(300).collect::<String>())));
        }

        // Close stdin -> clean EOF shutdown; give child a brief window to exit cleanly.
        drop(stdin);
        Ok::<Vec<String>, (String, String)>(tool_names)
    };

    let outcome = tokio::time::timeout(total_timeout, inner).await;

    match outcome {
        Ok(Ok(names)) => {
            let exit_wait = tokio::time::timeout(Duration::from_secs(4), child.wait()).await;
            if exit_wait.is_err() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            if let Some(t) = stderr_task {
                let _ = tokio::time::timeout(Duration::from_secs(1), t).await;
            }
            Ok(names)
        }
        Ok(Err((stage, detail))) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(t) = stderr_task {
                let _ = tokio::time::timeout(Duration::from_secs(1), t).await;
            }
            Err((stage, detail, stderr_snapshot(&stderr_ring)))
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(t) = stderr_task {
                t.abort();
            }
            Err(("timeout".to_string(), format!("整体自检超过 {} 秒未完成，已终止子进程", total_timeout.as_secs()), stderr_snapshot(&stderr_ring)))
        }
    }
}

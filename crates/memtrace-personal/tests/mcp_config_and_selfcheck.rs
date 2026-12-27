use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use memtrace_personal::mcp_config_gen::{
    apply_mcp_config_to_path, build_host_config_object, build_mcp_preview, build_stdio_entry,
    claude_code_cli_add, find_host_spec, inspect_config_value_at_path, merge_mcp_config_json, pretty_json,
    stdio_self_check, McpPreviewRequest,
};
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn four_host_formats_exact_keys_and_windows_path_escaping_snapshots() {
    let exe = r"C:\Users\张三\AppData\Local\MemTrace\memtrace-personal.exe";
    let dir = r"C:\Users\张三\AppData\Local\MemTracePersonal";

    for host in ["claude-code", "cursor", "claude-desktop", "vscode"] {
        let spec = find_host_spec(host).unwrap();
        let expected_key = if host == "vscode" { "servers" } else { "mcpServers" };
        assert_eq!(spec.merge_key, expected_key, "{host} merge_key");

        let entry = build_stdio_entry(exe, dir, false, host == "vscode", None);
        let obj = build_host_config_object(spec.merge_key, entry);
        let text = pretty_json(&obj);
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert!(parsed.get(expected_key).is_some());
        if host == "vscode" {
            assert!(parsed.get("mcpServers").is_none(), "VS Code must NOT use mcpServers");
            assert_eq!(parsed["servers"]["memtrace"]["type"], "stdio");
        } else {
            assert!(parsed.get("servers").is_none(), "{host} must use mcpServers not servers");
        }
        assert_eq!(obj[expected_key]["memtrace"]["command"], exe);
        assert_eq!(obj[expected_key]["memtrace"]["args"], json!(["mcp", "--stdio", "--data-dir", dir]));
        assert!(text.contains(r"C:\\Users\\"), "Windows backslashes JSON-escaped in serialized text: {text}");
    }

    // Deterministic entry snapshot for standard Unix path.
    let unix_entry = build_stdio_entry("/usr/local/bin/memtrace-personal", "/home/u/.local/share/memtrace-personal", true, false, None);
    assert_eq!(pretty_json(&unix_entry), "{\n  \"args\": [\n    \"mcp\",\n    \"--stdio\",\n    \"--data-dir\",\n    \"/home/u/.local/share/memtrace-personal\",\n    \"--read-only\"\n  ],\n  \"command\": \"/usr/local/bin/memtrace-personal\"\n}\n");

    // Optional env passed in stdio entry.
    let mut env = BTreeMap::new();
    env.insert("FOO_BAR".to_string(), "1".to_string());
    let with_env = build_stdio_entry("/bin/x", "/tmp/d", false, false, Some(&env));
    assert_eq!(with_env["env"]["FOO_BAR"], "1");

    // Claude Code CLI command and argv.
    let (cmd_str, argv) = claude_code_cli_add(exe, dir, false, true);
    assert!(cmd_str.starts_with("claude mcp add --scope user memtrace -- "));
    assert_eq!(&argv[..4], &["claude", "mcp", "add", "--scope"]);
    assert!(argv.contains(&exe.to_string()) && argv.contains(&"--stdio".to_string()));

    // Preview with explicit temp config_path (never touches real user config files).
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("vscode-mcp.json");
    std::fs::write(&target, r#"{"servers":{"other":{"command":"node"}}}"#).unwrap();
    let prev = build_mcp_preview(&McpPreviewRequest {
        host: "vscode", mode: "stdio", read_only: false, config_path: Some(&target),
        mcp_http_url: "http://127.0.0.1:8766/mcp", bearer_token: "tok123", data_dir: Path::new(dir),
        exe_path: exe,
    }).unwrap();
    assert_eq!(prev["merge_key"], "servers");
    assert_eq!(prev["status"]["already_configured"], false);
    assert_eq!(prev["status"]["other_server_count"], 1);

    let http_prev = build_mcp_preview(&McpPreviewRequest {
        host: "claude-code", mode: "http", read_only: false, config_path: Some(&target),
        mcp_http_url: "http://127.0.0.1:8766/mcp", bearer_token: "tok123", data_dir: Path::new(dir),
        exe_path: exe,
    }).unwrap();
    assert_eq!(http_prev["entry"]["url"], "http://127.0.0.1:8766/mcp");
    assert_eq!(http_prev["entry"]["headers"]["Authorization"], "Bearer tok123");
}

#[test]
fn apply_writes_bak_preserves_other_servers_unknown_fields_and_refuses_bad_json() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("mcp.json");
    let original = serde_json::json!({
        "mcpServers": {
            "filesystem": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem"], "custom_meta": {"keep": true}},
            "github": {"url": "https://example.invalid/mcp", "headers": {"X-K": "v"}}
        },
        "unknown_top_field": {"nested": [1, 2, 3]},
        "$schema": "https://example.com/schema.json"
    });
    let original_bytes = pretty_json(&original).into_bytes();
    std::fs::write(&path, &original_bytes).unwrap();

    let entry = build_stdio_entry("/usr/local/bin/memtrace-personal", "/data/personal", false, false, None);
    let r1 = apply_mcp_config_to_path(&path, "mcpServers", "memtrace", entry.clone()).unwrap();
    assert_eq!(r1["applied"], true);
    let bak1 = r1["backup_path"].as_str().unwrap().to_string();
    assert!(bak1.contains(".mcp.json.bak-") || Path::new(&bak1).file_name().unwrap().to_string_lossy().contains(".bak-"));
    assert_eq!(std::fs::read(&bak1).unwrap(), original_bytes, ".bak must be byte-identical copy of original");
    assert_eq!(r1["other_mcp_servers_preserved"], json!(["filesystem", "github"]));

    let after1: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after1["mcpServers"]["filesystem"], original["mcpServers"]["filesystem"]);
    assert_eq!(after1["mcpServers"]["github"], original["mcpServers"]["github"]);
    assert_eq!(after1["unknown_top_field"], original["unknown_top_field"]);
    assert_eq!(after1["$schema"], original["$schema"]);
    assert_eq!(after1["mcpServers"]["memtrace"], entry);

    let r2 = apply_mcp_config_to_path(&path, "mcpServers", "memtrace", entry.clone()).unwrap();
    let bak2 = r2["backup_path"].as_str().unwrap().to_string();
    assert_ne!(bak1, bak2, "second apply creates distinct .bak without overwriting first");
    assert!(std::path::Path::new(&bak2).exists());

    let st = inspect_config_value_at_path(&path, "mcpServers").unwrap();
    assert_eq!(st["already_configured"], true);
    assert_eq!(st["other_server_count"], 2);
    assert_eq!(st["parse_error"], Value::Null);

    // Bad JSON -> abort without writing anything or creating .bak.
    let bad_path = tmp.path().join("bad.json");
    std::fs::write(&bad_path, b"{ not valid json ,,, ").unwrap();
    let before_dir_count = std::fs::read_dir(tmp.path()).unwrap().count();
    let e_bad = apply_mcp_config_to_path(&bad_path, "mcpServers", "memtrace", entry.clone()).unwrap_err();
    assert_eq!(e_bad.code, "MTX-CONFIG-PARSE");
    assert_eq!(std::fs::read(&bad_path).unwrap(), b"{ not valid json ,,, ");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), before_dir_count, "no .bak created on parse failure");

    // mcpServers non-object -> refuse without clobbering.
    let bad2_path = tmp.path().join("bad2.json");
    std::fs::write(&bad2_path, br#"{"mcpServers":"string-instead-of-object"}"#).unwrap();
    assert!(apply_mcp_config_to_path(&bad2_path, "mcpServers", "memtrace", entry).is_err());
    assert_eq!(std::fs::read(&bad2_path).unwrap(), br#"{"mcpServers":"string-instead-of-object"}"#);

    // Pure merge function also preserves top-level non-object key and merges into existing mcpServers.
    let merged_pure = merge_mcp_config_json(Some(r#"{"mcpServers":{"a":{"command":"x"}},"keep":1}"#), "mcpServers", "memtrace", json!({"command":"m"})).unwrap();
    assert_eq!(merged_pure["mcpServers"]["a"]["command"], "x");
    assert_eq!(merged_pure["keep"], 1);
    assert!(merge_mcp_config_json(Some("[1,2]"), "mcpServers", "memtrace", json!({})).is_err());

    // VS Code merge into servers never creates mcpServers.
    let merged_vscode = merge_mcp_config_json(Some(r#"{"servers":{"existing":{"type":"stdio","command":"py"}}}"#), "servers", "memtrace", json!({"command":"m"})).unwrap();
    assert_eq!(merged_vscode["servers"]["existing"]["command"], "py");
    assert!(merged_vscode.get("mcpServers").is_none());
}

#[tokio::test]
async fn stdio_real_self_check_spawns_exact_generated_args_and_recovers_12_tools() {
    let tmp = TempDir::new().unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_memtrace-personal"));
    let res = stdio_self_check(&exe, tmp.path(), false, Duration::from_secs(15)).await;
    assert_eq!(res["ok"], true, "real stdio self-check must pass: {res}");
    assert_eq!(res["tool_count"], 12);
    assert_eq!(res["recall_ok"], true);
    let msg = res["message"].as_str().unwrap();
    assert!(msg.contains("自检通过：你的 AI 将能用这 12 个工具读写本记忆库（耗时"), "message text: {msg}");

    // Read-only child mode also passes recall self-check.
    let tmp_ro = TempDir::new().unwrap();
    let res_ro = stdio_self_check(&exe, tmp_ro.path(), true, Duration::from_secs(15)).await;
    assert_eq!(res_ro["ok"], true, "read-only stdio self-check: {res_ro}");

    // Nonexistent binary -> clean failure JSON with spawn stage (no panic, quick return).
    let bad = stdio_self_check(Path::new("/nonexistent-dir-xyz/memtrace-missing-bin"), tmp.path(), false, Duration::from_secs(5)).await;
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error_stage"], "spawn");
}

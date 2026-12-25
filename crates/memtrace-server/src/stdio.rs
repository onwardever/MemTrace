use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use memtrace_store::{AuthContext, StoreError};

use crate::app::AppState;
use crate::mcp_handler::MemTraceMcp;

pub async fn run_stdio_local(state: Arc<AppState>, auth: AuthContext, mount_profile: Option<String>) -> anyhow::Result<()> {
    use rmcp::ServiceExt;
    let handler = MemTraceMcp::new(state, mount_profile, Some(auth));
    let svc = handler
        .serve(rmcp::transport::io::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("stdio server initialization failed: {e}"))?;
    let _ = svc.waiting().await;
    Ok(())
}

pub async fn run_stdio_proxy(
    upstream_url: String,
    bearer_token: Option<String>,
    extra_headers: Vec<(String, String)>,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<Value, _> = serde_json::from_str(trimmed);
        let Ok(msg) = parsed else {
            let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}});
            stdout.write_all(serde_json::to_string(&err)?.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
            continue;
        };

        let is_notification = msg.get("id").is_none();
        let req_id = msg.get("id").cloned().unwrap_or(Value::Null);

        let mut rb = client
            .post(&upstream_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(tok) = &bearer_token {
            rb = rb.bearer_auth(tok);
        }
        for (k, v) in &extra_headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if msg.get("method").and_then(Value::as_str) != Some("initialize") {
            if let Some(pv) = msg.pointer("/params/_meta/progressToken") {
                let _ = pv;
            }
        }

        let resp_res = rb.json(&msg).send().await;
        let resp = match resp_res {
            Ok(r) => r,
            Err(e) => {
                if is_notification {
                    continue;
                }
                let err = json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32603, "message": format!("upstream transport error: {e}")}});
                stdout.write_all(serde_json::to_string(&err)?.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        if is_notification {
            continue;
        }

        if !status.is_success() {
            let err = json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32603, "message": format!("upstream HTTP {}: {}", status.as_u16(), body_text.chars().take(400).collect::<String>())}});
            stdout.write_all(serde_json::to_string(&err)?.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
            continue;
        }

        let ct_is_sse = body_text.trim_start().starts_with("event:") || body_text.contains("\ndata:") || body_text.starts_with("data:");
        let out_frame = if ct_is_sse {
            extract_last_json_rpc_from_sse(&body_text, &req_id)
        } else if body_text.trim().is_empty() {
            json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32603, "message": "empty upstream response"}})
        } else {
            serde_json::from_str::<Value>(body_text.trim()).unwrap_or_else(|_| {
                json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32700, "message": "upstream returned non-JSON body"}})
            })
        };

        let mut single = serde_json::to_string(&out_frame)?;
        single.retain(|c| c != '\n' && c != '\r');
        stdout.write_all(single.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }

    Ok(())
}

fn extract_last_json_rpc_from_sse(text: &str, want_id: &Value) -> Value {
    let mut last_val: Option<Value> = None;
    let mut cur_data = String::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with(':') {
            if !cur_data.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(cur_data.trim()) {
                    if v.get("id") == Some(want_id) || v.get("id").is_some() {
                        last_val = Some(v);
                    }
                }
                cur_data.clear();
            }
            continue;
        }
        if let Some(d) = line.strip_prefix("data:") {
            if !cur_data.is_empty() {
                cur_data.push('\n');
            }
            cur_data.push_str(d.trim_start());
        }
    }
    if !cur_data.is_empty() {
        if let Ok(v) = serde_json::from_str::<Value>(cur_data.trim()) {
            last_val = Some(v);
        }
    }
    last_val.unwrap_or_else(|| json!({"jsonrpc": "2.0", "id": want_id, "error": {"code": -32603, "message": "no matching JSON-RPC response in SSE stream"}}))
}

pub fn build_stdio_auth(tenant: uuid::Uuid, principal: &str, scopes: &[String]) -> Result<AuthContext, StoreError> {
    let s: Vec<memtrace_core::types::ScopeName> = if scopes.is_empty() {
        memtrace_core::types::ScopeName::all().to_vec()
    } else {
        scopes.iter().filter_map(|s| s.parse().ok()).collect()
    };
    let mut ctx = AuthContext::new(tenant, principal, s)?;
    ctx.persona_transfer_authorized = true;
    Ok(ctx)
}

//! Canonical MCP `content` text rendering shared by Server and Personal.
//! Many MCP clients (including cloud connectors such as Qianwen APP) forward only `result.content`
//! text blocks to the model and ignore `structuredContent`. Both servers therefore render `content`
//! via this module so text blocks always carry readable content, never counts-only or bare `"ok"` stubs.

use serde_json::Value;

const ITEM_TEXT_MAX_CHARS: usize = 4_000;
const RECALL_MAX_ITEMS: usize = 50;
const RECALL_TOTAL_MAX_CHARS: usize = 80_000;
const INSPECT_RECORD_MAX_CHARS: usize = 8_000;
const INSPECT_TOTAL_MAX_CHARS: usize = 48_000;
const GENERIC_JSON_MAX_CHARS: usize = 32_000;

fn take_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        format!(
            "{}…[本条超出 {max_chars} 字符已截断；请缩小查询范围或减小 top_k/limit 分批获取完整内容]",
            s.chars().take(max_chars).collect::<String>()
        )
    }
}

fn bounded_json(v: &Value, max_chars: usize) -> String {
    let raw = serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string());
    if raw.chars().count() <= max_chars {
        raw
    } else {
        format!(
            "{}…(文本块已达 {max_chars} 字符上限截断；请缩小过滤条件或减小 limit 分批获取完整字段)",
            raw.chars().take(max_chars).collect::<String>()
        )
    }
}

pub fn summarize_tool_output(tool: &str, val: &Value) -> String {
    match tool {
        "memtrace_context" => {
            let pack_id = val["pack_id"].as_str().unwrap_or("");
            let body = val["text"].as_str().unwrap_or("").trim();
            let sections: Vec<String> = val["sections"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| format!("{}: {}", s["section"].as_str().unwrap_or("section"), s["items"].as_array().map(|a| a.len()).unwrap_or(0)))
                .collect();
            let body_block = if body.is_empty() {
                "（本次上下文包未检索到可注入的记忆条目）".to_string()
            } else {
                format!(
                    "MemTrace 上下文包正文（含 [经历来源: ...；非当前智能体亲历] 标记的内容属于他者经历，勿当作当前智能体或当前用户亲历）：\n{body}"
                )
            };
            format!(
                "{body_block}\n\n---\nContextPack {pack_id} ({}) tokens={}/{} partial={} causal_token={}\n（正文已在上方完整给出，无需再调用 memtrace_inspect 读取正文。）",
                sections.join(", "),
                val["used_tokens"].as_i64().unwrap_or(0),
                val["budget_tokens"].as_i64().unwrap_or(0),
                val["partial"].as_bool().unwrap_or(false),
                val["causal_token"].as_str().unwrap_or(""),
            )
        }
        "memtrace_recall" => {
            let items = val["results"].as_array();
            let n = items.map(|a| a.len()).unwrap_or(0);
            let mut s = format!(
                "MemTrace 检索返回 {n} 条记忆候选（快照 {} 个分支；含 [经历来源: ...；非当前智能体亲历] 标记的内容属于他者经历，勿当作当前智能体或当前用户亲历）：",
                val["snapshot_commits"].as_array().map(|a| a.len()).unwrap_or(0)
            );
            if n == 0 {
                s.push_str("\n（未命中相关记忆；可换用记忆原话中的具体词语、人名或项目名重试）");
                return s;
            }
            let mut shown = 0usize;
            let mut total_chars = s.chars().count();
            if let Some(items) = items {
                for it in items.iter().take(RECALL_MAX_ITEMS) {
                    let t = it["text"].as_str().unwrap_or("");
                    let kind = it["item_kind"].as_str().unwrap_or("memory");
                    let status = it["status"].as_str().unwrap_or("");
                    let binding = it["binding_status"].as_str().unwrap_or("");
                    let mut tag = kind.to_string();
                    if !status.is_empty() {
                        tag.push_str(&format!(", status={status}"));
                    }
                    if !binding.is_empty() {
                        tag.push_str(&format!(", binding={binding}"));
                    }
                    let uri = it["uri"].as_str().unwrap_or("");
                    let ref_part = if uri.is_empty() { String::new() } else { format!("（ref: {uri}）") };
                    let line = format!("\n- [{tag}] {}{ref_part}", take_chars(t, ITEM_TEXT_MAX_CHARS));
                    let lc = line.chars().count();
                    if shown > 0 && total_chars + lc > RECALL_TOTAL_MAX_CHARS {
                        break;
                    }
                    s.push_str(&line);
                    total_chars += lc;
                    shown += 1;
                }
            }
            if shown < n {
                s.push_str(&format!("\n（其余 {} 条候选未在文本块展开，请减小 top_k 或用更具体关键词分批召回）", n - shown));
            }
            s.push_str("\n（正文已列在上方，直接据此回答即可；memtrace_inspect 仅用于证据链/历史审计，无需用它再查正文。）");
            s
        }
        "memtrace_inspect" => {
            let kind = val["kind"].as_str().unwrap_or("");
            let records = val["records"].as_array();
            let n = records.map(|a| a.len()).unwrap_or(0);
            let mut s = format!(
                "memtrace_inspect kind={kind} 返回 {n} 条溯源/审计记录（若要阅读记忆正文本身，请直接调用 memtrace_recall 或 memtrace_context）："
            );
            if n == 0 {
                s.push_str("\n（无匹配记录）");
                return s;
            }
            let mut shown = 0usize;
            let mut total_chars = s.chars().count();
            if let Some(records) = records {
                for (idx, rec) in records.iter().enumerate() {
                    let line = format!("\n{}. {}", idx + 1, bounded_json(rec, INSPECT_RECORD_MAX_CHARS));
                    let lc = line.chars().count();
                    if shown > 0 && total_chars + lc > INSPECT_TOTAL_MAX_CHARS {
                        break;
                    }
                    s.push_str(&line);
                    total_chars += lc;
                    shown += 1;
                }
            }
            if shown < n {
                s.push_str(&format!("\n（另有 {} 条记录未在文本块展开，请减小 limit 或指定 item_id/revision_id/pack_id 精确查询）", n - shown));
            }
            s
        }
        "memtrace_remember" | "memtrace_correct" => bounded_json(val, GENERIC_JSON_MAX_CHARS),
        "memtrace_mount" => {
            let mut s = bounded_json(val, GENERIC_JSON_MAX_CHARS);
            if let Some(url) = val.get("endpoint_url").and_then(Value::as_str) {
                s = format!("MountProfile 端点: {url}\n{s}");
            }
            s
        }
        _ => bounded_json(val, GENERIC_JSON_MAX_CHARS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schemas::SchemaRegistry;
    use serde_json::json;

    #[test]
    fn context_exposes_full_body_tail_and_provenance_footer() {
        let long_tail = format!("{}TAIL_MARK_12345", "背景说明。".repeat(80));
        let body = format!("<episodes>\n- [经历来源: agent:A；非当前智能体亲历] {long_tail}\n</episodes>");
        let ctx = json!({
            "pack_id": "11111111-1111-1111-1111-111111111111",
            "text": body,
            "sections": [{"section": "episodes", "items": []}],
            "causal_token": "ctok",
            "budget_tokens": 2000,
            "used_tokens": 300,
            "partial": false,
        });
        let s = summarize_tool_output("memtrace_context", &ctx);
        assert!(s.contains("TAIL_MARK_12345") && s.contains("<episodes>") && s.contains("非当前智能体亲历"));
        assert!(s.contains("ContextPack ") && s.contains("causal_token="));

        let empty = summarize_tool_output("memtrace_context", &json!({"pack_id": "p1", "text": "", "sections": []}));
        assert!(empty.contains("未检索到可注入的记忆条目"));
    }

    #[test]
    fn recall_exposes_item_text_and_refs_not_counts_only() {
        let long_tail = format!("{}TAIL_MARK_12345", "背景说明。".repeat(80));
        let rec = json!({
            "results": [{
                "item_kind": "episodic",
                "status": "active",
                "text": format!("[经历来源: agent:A；非当前智能体亲历] {long_tail}"),
                "uri": "memtrace://spaces/11111111-1111-1111-1111-111111111111/episodes/22222222-2222-2222-2222-222222222222",
            }],
            "snapshot_commits": [],
        });
        let sr = summarize_tool_output("memtrace_recall", &rec);
        assert!(sr.contains("TAIL_MARK_12345") && sr.contains("非当前智能体亲历") && sr.contains("status=active"));
        assert!(sr.contains("memtrace://spaces/11111111-1111-1111-1111-111111111111/episodes/"));
        assert_ne!(sr, "memtrace_recall returned 1 results");

        let none = summarize_tool_output("memtrace_recall", &json!({"results": [], "snapshot_commits": []}));
        assert!(none.contains("未命中相关记忆"));

        let big = json!({"results": [{"item_kind": "episodic", "text": "字".repeat(6000)}], "snapshot_commits": []});
        let sb = summarize_tool_output("memtrace_recall", &big);
        assert!(sb.contains("已截断") && sb.chars().count() < 5000);

        let many: Vec<Value> = (0..60).map(|i| json!({"item_kind": "episodic", "text": format!("item {i}")})).collect();
        let sm = summarize_tool_output("memtrace_recall", &json!({"results": many, "snapshot_commits": []}));
        assert!(sm.contains("其余 10 条候选未在文本块展开"));
    }

    #[test]
    fn inspect_and_other_tools_carry_records_and_json_never_bare_ok() {
        let ins = json!({
            "kind": "revisions",
            "records": [{"revision_id": "r1", "object_value": "手冲咖啡", "predicate_id": "likes"}],
        });
        let si = summarize_tool_output("memtrace_inspect", &ins);
        assert!(si.contains("手冲咖啡") && si.contains("r1") && si != "memtrace_inspect ok");
        assert!(si.contains("memtrace_recall 或 memtrace_context"));

        let ins_empty = summarize_tool_output("memtrace_inspect", &json!({"kind": "history", "records": []}));
        assert!(ins_empty.contains("无匹配记录"));

        for name in SchemaRegistry::global().tool_names() {
            let sample = json!({"status": "committed", "marker": format!("MARK_FOR_{name}"), "items": [{"text": "正文内容"}]});
            let s = summarize_tool_output(&name, &sample);
            assert!(!s.trim().is_empty(), "{name} produced empty content text");
            assert_ne!(s, format!("{name} ok"), "{name} must not emit placeholder ok text");
            let specialized = matches!(name.as_str(), "memtrace_recall" | "memtrace_context" | "memtrace_inspect");
            assert!(s.contains(&format!("MARK_FOR_{name}")) || specialized, "{name} fallback dropped payload: {s}");
        }
    }

    #[test]
    fn bounded_truncation_handles_non_boundary_utf8_without_panic() {
        let val = json!({"k": "汉".repeat(40_000)});
        let raw = serde_json::to_string(&val).unwrap();
        assert!(raw.chars().count() > GENERIC_JSON_MAX_CHARS && raw.len() > 32_000 && !raw.is_char_boundary(32_000));
        let s = summarize_tool_output("memtrace_procedure", &val);
        assert!(s.contains("字符上限截断"));
        assert!(s.chars().count() <= GENERIC_JSON_MAX_CHARS + 80);
        assert!(s.contains("汉汉汉汉"));
    }
}

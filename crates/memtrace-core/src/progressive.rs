//! Shared progressive-disclosure and logical `/memories` path rules for context blocks.
//! Pure functions shared by Server and Personal so directory index, topic view and
//! Anthropic `memory_20250818` handlers behave identically across both backends.

use serde_json::{json, Value};
use uuid::Uuid;

use crate::search_text::estimate_tokens;

pub const MEMORY_ROOT: &str = "/memories";
pub const MAX_PATH_DEPTH: usize = 8;
pub const MAX_REL_PATH_CHARS: usize = 240;

#[derive(Debug, Clone, PartialEq)]
pub struct BlockNavRecord {
    pub block_id: String,
    pub label: String,
    pub content: String,
    pub pinned: bool,
    pub scope: String,
    pub session_id: Option<String>,
    pub token_limit: i64,
    pub write_policy: String,
    pub version: i64,
}

/// Normalizes `/memories/...` or relative `foo/bar.md` to a safe relative label under `/memories`.
/// Root returns `""` only when `allow_root` is true. Rejects traversal, encoded traversal and control chars.
pub fn normalize_relative_label(raw: &str, allow_root: bool) -> Result<String, String> {
    let p = raw.trim();
    if p.is_empty() {
        return if allow_root { Ok(String::new()) } else { Err("path must not be empty".into()) };
    }
    if p.contains('\\') || p.contains('%') || p.chars().any(char::is_control) {
        return Err("path contains forbidden backslash, percent-encoding or control characters".into());
    }

    if p == MEMORY_ROOT || p == format!("{MEMORY_ROOT}/") {
        return if allow_root { Ok(String::new()) } else { Err("file path must name a block below /memories".into()) };
    }
    let trimmed = if let Some(rest) = p.strip_prefix("/memories/") {
        rest
    } else if p.starts_with('/') {
        return Err(format!("absolute path '{p}' must start with {MEMORY_ROOT}/"));
    } else {
        p
    };

    if trimmed.is_empty() {
        return if allow_root { Ok(String::new()) } else { Err("file path must name a block below /memories".into()) };
    }
    if trimmed.split('/').any(|s| s.is_empty()) {
        return Err("path contains an empty segment (double slash)".into());
    }

    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.len() > MAX_PATH_DEPTH {
        return Err(format!("path depth {} exceeds maximum {MAX_PATH_DEPTH}", segs.len()));
    }
    for seg in &segs {
        if *seg == "." || *seg == ".." {
            return Err("path traversal segments '.' and '..' are not allowed".into());
        }
        if seg.chars().count() > 100 {
            return Err("path segment longer than 100 characters".into());
        }
    }
    if trimmed.chars().count() > MAX_REL_PATH_CHARS {
        return Err(format!("path longer than {MAX_REL_PATH_CHARS} characters"));
    }
    Ok(trimmed.to_string())
}

pub fn memory_uri_for_path(label: &str) -> String {
    if label.is_empty() {
        MEMORY_ROOT.to_string()
    } else {
        format!("{MEMORY_ROOT}/{label}")
    }
}

pub fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn block_item_uri(space_id: Uuid, rec: &BlockNavRecord) -> String {
    format!(
        "memtrace://spaces/{}/context_blocks/{}?v={}&p={}&label={}",
        space_id,
        rec.block_id,
        rec.version,
        if rec.pinned { 1 } else { 0 },
        percent_encode_component(&rec.label)
    )
}

pub fn to_block_context_item_json(space_id: Uuid, rec: &BlockNavRecord) -> Value {
    json!({
        "uri": block_item_uri(space_id, rec),
        "space_id": space_id,
        "item_kind": "context_block",
        "text": rec.content,
        "score": 1.0,
        "status": "active",
    })
}

pub fn topic_path_matches(label: &str, rel_topic: &str) -> bool {
    if rel_topic.is_empty() {
        return true;
    }
    if label == rel_topic {
        return true;
    }
    label.strip_prefix(rel_topic).map(|rest| rest.starts_with('/')).unwrap_or(false)
}

pub fn extract_block_description(content: &str, label: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    if let Some(after_open) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = after_open.find("\n---") {
            let fm = &after_open[..end_idx];
            for line in fm.lines() {
                if let Some(rest) = line.trim().strip_prefix("description:") {
                    let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
                    if !val.is_empty() {
                        return val.chars().take(120).collect();
                    }
                }
            }
        }
    }
    for line in normalized.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("---") || t.starts_with('#') {
            continue;
        }
        let clean = t.trim_start_matches("- ").trim();
        if !clean.is_empty() {
            return clean.chars().take(80).collect();
        }
    }
    label.rsplit('/').next().unwrap_or(label).to_string()
}

pub fn compose_block_content(description: Option<&str>, content: &str) -> String {
    if content.replace("\r\n", "\n").starts_with("---\n") {
        return content.to_string();
    }
    if let Some(d) = description.map(str::trim).filter(|s| !s.is_empty()) {
        let one_line: String = d.chars().filter(|c| !c.is_control()).collect::<String>().replace('"', "'");
        let capped: String = one_line.chars().take(200).collect();
        return format!("---\ndescription: \"{capped}\"\n---\n\n{content}");
    }
    content.to_string()
}

pub fn build_index_markdown(records: &[BlockNavRecord], max_chars: usize) -> (String, bool) {
    let mut sorted: Vec<&BlockNavRecord> = records.iter().collect();
    sorted.sort_by(|a, b| a.label.cmp(&b.label));

    let pinned_lines: Vec<String> = sorted
        .iter()
        .filter(|r| r.pinned)
        .map(|r| format!("- {} — {}", memory_uri_for_path(&r.label), extract_block_description(&r.content, &r.label)))
        .collect();

    let mut out = format!(
        "记忆目录 {MEMORY_ROOT}（共 {} 个笔记块；每行 `<大小>\t路径  # 说明`；读取目录或文件用 memtrace_context 传 view=\"topic\" 与 topic_path，写入/局部修改用 memtrace_remember kind=\"block\"）：\n## 常驻 pinned 块（优先自动进入上下文）\n{}\n\n## 全部笔记目录（按路径排序）\n",
        sorted.len(),
        if pinned_lines.is_empty() { "（暂无 pinned 块）".to_string() } else { pinned_lines.join("\n") }
    );

    let mut emitted = 0usize;
    let mut truncated = false;
    for r in &sorted {
        let size = r.content.len();
        let desc = extract_block_description(&r.content, &r.label);
        let line = format!("{}\t{}  # {} [v{}]\n", size, memory_uri_for_path(&r.label), desc, r.version);
        if out.chars().count() + line.chars().count() + 120 > max_chars {
            truncated = true;
            break;
        }
        out.push_str(&line);
        emitted += 1;
    }
    if truncated {
        out.push_str(&format!("\n…[目录超长已截断：共 {} 个条目，已展示 {emitted} 个；请用更具体的 topic_path 子目录缩小范围]\n", sorted.len()));
    }
    (out, truncated)
}

pub fn build_topic_markdown(records: &[BlockNavRecord], rel_topic: &str, budget_tokens: usize) -> (String, bool) {
    let mut sorted: Vec<&BlockNavRecord> = records.iter().collect();
    sorted.sort_by(|a, b| a.label.cmp(&b.label));
    if sorted.is_empty() {
        return (
            format!("未找到与 topic_path=\"{}\" 匹配的笔记块；可先调用 memtrace_context view=\"index\" 查看 /memories 目录。", memory_uri_for_path(rel_topic)),
            false,
        );
    }
    let mut out = String::new();
    let mut used = 0usize;
    let mut partial = false;
    for (idx, r) in sorted.iter().enumerate() {
        let header = format!(
            "[block: {} | version={} | pinned={} | scope={} | token_limit={}]\n",
            memory_uri_for_path(&r.label),
            r.version,
            r.pinned,
            r.scope,
            r.token_limit
        );
        let sep = if idx == 0 { "" } else { "\n\n---\n\n" };
        let piece = format!("{sep}{header}{}", r.content);
        let cost = estimate_tokens(&piece) + 10;
        if used + cost > budget_tokens && idx > 0 {
            partial = true;
            break;
        }
        out.push_str(&piece);
        used += cost;
    }
    if partial {
        let remaining = sorted.len().saturating_sub(out.matches("[block: ").count());
        out.push_str(&format!("\n\n…[topic 视图按 token_budget 截断，另有 {remaining} 个匹配块未展开；请缩小 topic_path 或增大 token_budget]"));
    }
    (out, partial)
}

pub fn merge_bullets_incremental(existing: &[String], new_items: &[String]) -> Vec<String> {
    let key_of = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let mut seen: std::collections::HashSet<String> = existing.iter().map(|s| key_of(s)).collect();
    let mut out: Vec<String> = existing.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    for item in new_items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = key_of(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_path_rejects_traversal_and_encoded_variants() {
        for bad in [
            "/etc/passwd", "/memories/../../etc/passwd", "/memories/a/../b", "/memories/./a",
            "/memories_evil/a", "/memories/a\\b", "/memories/%2e%2e/secret", "/memories/a//b",
            "/memories/a\0b", "/memories//",
        ] {
            assert!(normalize_relative_label(bad, true).is_err(), "must reject {bad:?}");
        }
        assert!(normalize_relative_label("a/b/c/d/e/f/g/h/i", true).is_err(), "depth > 8 rejected");
        assert_eq!(normalize_relative_label("/memories", true).unwrap(), "");
        assert_eq!(normalize_relative_label("/memories/", true).unwrap(), "");
        assert_eq!(normalize_relative_label("/memories/prefs/food.md", true).unwrap(), "prefs/food.md");
        assert_eq!(normalize_relative_label("prefs/food.md", false).unwrap(), "prefs/food.md");
        assert!(normalize_relative_label("/memories", false).is_err());
    }

    #[test]
    fn topic_matching_respects_segment_boundaries() {
        assert!(topic_path_matches("prefs/a.md", ""));
        assert!(topic_path_matches("prefs/a.md", "prefs"));
        assert!(topic_path_matches("prefs/a.md", "prefs/a.md"));
        assert!(!topic_path_matches("prefs2/a.md", "prefs"));
        assert!(!topic_path_matches("prefs/a/b.md", "prefs/a.md"));
    }

    #[test]
    fn frontmatter_description_and_compose_are_safe_single_line() {
        let c = compose_block_content(Some("饮食偏好\n第二行注入"), "# 标题\n正文内容");
        assert!(c.starts_with("---\ndescription: \"饮食偏好第二行注入\"\n---\n\n"));
        assert_eq!(extract_block_description(&c, "prefs/food.md"), "饮食偏好第二行注入");
        assert_eq!(extract_block_description("普通第一行说明\n其余", "x/a"), "普通第一行说明");
    }

    #[test]
    fn bullet_merge_grows_without_truncating_details() {
        let existing = vec!["遇到支付超时先查幂等流水号再重试，不要盲目重复扣款".to_string()];
        let new_items = vec![
            "遇到支付超时先查幂等流水号  再重试，不要盲目重复扣款".to_string(),
            "数据库连接池耗尽时优先检查慢查询与未释放事务，而非直接调大 max_connections 到 10 倍".to_string(),
        ];
        let merged = merge_bullets_incremental(&existing, &new_items);
        assert_eq!(merged.len(), 2);
        assert!(merged[1].contains("10 倍"), "full detail string preserved verbatim");
    }

    #[test]
    fn index_and_topic_markdown_carry_version_and_paths() {
        let rec = BlockNavRecord {
            block_id: "b1".into(),
            label: "prefs/food.md".into(),
            content: "---\ndescription: 饮食偏好与过敏\n---\n\n喜欢手冲".into(),
            pinned: true,
            scope: "space".into(),
            session_id: None,
            token_limit: 2000,
            write_policy: "owner_only".into(),
            version: 4,
        };
        let (idx, trunc) = build_index_markdown(std::slice::from_ref(&rec), 10_000);
        assert!(!trunc && idx.contains("/memories/prefs/food.md") && idx.contains("饮食偏好与过敏"));
        let (topic, p2) = build_topic_markdown(&[rec], "prefs", 2000);
        assert!(!p2 && topic.contains("version=4") && topic.contains("喜欢手冲"));
    }
}

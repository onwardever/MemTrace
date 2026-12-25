use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::Value;

use crate::hash::{scope_hash, sha_tag};
use crate::temporal::{parse_dt, IntervalSpec};
use crate::workflow::{ast_depth, ast_nodes, validate_workflow_codes};

pub fn valid_member_path(p: &str) -> bool {
    if p.is_empty() || p.starts_with('/') || p.starts_with('\\') || p.contains('\\') || p.contains(':') {
        return false;
    }
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() < 2 || !["records", "vectors", "blobs", "SKILL_EXPORT"].contains(&parts[0]) {
        return false;
    }
    for part in &parts[1..] {
        if part.is_empty() || *part == "." || *part == ".." {
            return false;
        }
    }
    p.len() <= 1024
}

pub struct DomainContext {
    pub preds: HashMap<String, Value>,
    pub ents: HashMap<String, Value>,
    pub revs: HashMap<String, Value>,
    pub eps: HashMap<String, Value>,
    pub branches: HashMap<String, Value>,
    pub commits: HashMap<String, Value>,
    pub blobs: HashMap<String, Vec<u8>>,
}

impl DomainContext {
    pub fn from_records(records: &[Value]) -> Self {
        let mut ctx = Self {
            preds: HashMap::new(),
            ents: HashMap::new(),
            revs: HashMap::new(),
            eps: HashMap::new(),
            branches: HashMap::new(),
            commits: HashMap::new(),
            blobs: HashMap::new(),
        };
        for r in records {
            let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            match r.get("record_type").and_then(Value::as_str).unwrap_or("") {
                "predicate_def" => {
                    ctx.preds.insert(s("name"), r.clone());
                }
                "entity" => {
                    ctx.ents.insert(s("entity_id"), r.clone());
                }
                "assertion_revision" => {
                    ctx.revs.insert(s("revision_id"), r.clone());
                }
                "episode" => {
                    ctx.eps.insert(s("episode_id"), r.clone());
                }
                "branch" => {
                    ctx.branches.insert(s("branch_id"), r.clone());
                }
                "commit" => {
                    ctx.commits.insert(s("commit_id"), r.clone());
                }
                _ => {}
            }
        }
        ctx
    }
}

fn add(codes: &mut BTreeSet<String>, code: &str) {
    codes.insert(code.to_string());
}

fn interval_valid(obj: &Value, field: &str) -> bool {
    if let Some(v) = obj.get(field) {
        if let Ok(iv) = IntervalSpec::from_json(v) {
            return iv.is_valid();
        }
        return false;
    }
    true
}

pub fn validate_record_domain_codes(rec: &Value, ctx: &DomainContext) -> Vec<String> {
    let mut codes: BTreeSet<String> = BTreeSet::new();
    let rt = rec.get("record_type").and_then(Value::as_str).unwrap_or("");

    if rec.get("valid_during").is_some() && !interval_valid(rec, "valid_during") {
        add(&mut codes, "MT-DOM-INT-001");
    }
    if rec.get("occurred_during").is_some() && !interval_valid(rec, "occurred_during") {
        add(&mut codes, "MT-DOM-INT-001");
    }

    match rt {
        "assertion_revision" => {
            let sc = rec.get("scope").cloned().unwrap_or(Value::Object(Default::default()));
            let expected_hash = scope_hash(&sc).unwrap_or_default();
            if rec.get("scope_hash").and_then(Value::as_str) != Some(expected_hash.as_str()) {
                add(&mut codes, "MT-HASH-SCOPE-001");
            }
            let pid = rec.get("predicate_id").and_then(Value::as_str).unwrap_or("");
            if let Some(p) = ctx.preds.get(pid) {
                let has_slot = rec.get("slot_id").map(|s| !s.is_null()).unwrap_or(false);
                let one_per_scope = p.get("cardinality").and_then(Value::as_str) == Some("one_per_scope");
                if one_per_scope != has_slot {
                    add(&mut codes, "MT-SLOT-CONSISTENCY-001");
                }
                let vt = p.get("value_type").and_then(Value::as_str).unwrap_or("");
                let obj = rec.get("object").cloned().unwrap_or(Value::Null);
                let okind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
                let mut ok_obj = (vt == "entity" && okind == "entity") || (vt != "entity" && okind == "value");
                if ok_obj && vt != "entity" {
                    let val = obj.get("value").unwrap_or(&Value::Null);
                    match vt {
                        "string" => ok_obj = val.is_string(),
                        "boolean" => ok_obj = val.is_boolean(),
                        "number" => ok_obj = val.is_number(),
                        "json" => ok_obj = true,
                        _ => {}
                    }
                }
                if !ok_obj {
                    add(&mut codes, "MT-PRED-TYPE-001");
                }
            } else {
                add(&mut codes, "MT-PRED-TYPE-001");
            }
            if let Some(obj) = rec.get("object") {
                if obj.get("kind").and_then(Value::as_str) == Some("entity") {
                    let eid = obj.get("entity_id").and_then(Value::as_str).unwrap_or("");
                    if !ctx.ents.contains_key(eid) {
                        add(&mut codes, "MT-PRED-TYPE-001");
                    }
                }
            }
        }
        "episode" => {
            let erased = rec.get("erased_at").map(|v| !v.is_null()).unwrap_or(false);
            let content = rec.get("content").filter(|c| !c.is_null());
            if erased {
                if content.is_some() || rec.get("content_sha256").map(|v| !v.is_null()).unwrap_or(false) {
                    add(&mut codes, "MT-ERASE-001");
                }
            } else if content.is_none() || rec.get("content_sha256").map(|v| v.is_null()).unwrap_or(true) {
                add(&mut codes, "MT-ERASE-001");
            } else if let Some(c) = content {
                if let Some(text) = c.get("inline_text").and_then(Value::as_str) {
                    if sha_tag(text.as_bytes()) != rec.get("content_sha256").and_then(Value::as_str).unwrap_or("") {
                        add(&mut codes, "MT-HASH-EP-001");
                    }
                } else if let Some(bs) = c.get("blob_sha256").and_then(Value::as_str) {
                    let hex_part = bs.strip_prefix("sha256:").unwrap_or(bs);
                    let rel = format!("blobs/sha256/{hex_part}");
                    match ctx.blobs.get(&rel) {
                        Some(bytes) => {
                            let size = c.get("byte_size").and_then(Value::as_u64).unwrap_or(0) as usize;
                            if sha_tag(bytes) != bs || bytes.len() != size {
                                add(&mut codes, "MT-PKG-HASH-001");
                            }
                        }
                        None => add(&mut codes, "MT-PKG-HASH-001"),
                    }
                }
            }
        }
        "evidence_link" => {
            let s = rec.get("span_start").filter(|v| !v.is_null()).and_then(Value::as_i64);
            let e = rec.get("span_end").filter(|v| !v.is_null()).and_then(Value::as_i64);
            let q = rec.get("quote_sha256").and_then(Value::as_str);
            let all_none = s.is_none() && e.is_none() && q.is_none();
            let all_set = s.is_some() && e.is_some() && q.is_some();
            if !(all_none || all_set) {
                add(&mut codes, "MT-EVID-001");
            } else if all_set {
                let (s, e) = (s.unwrap_or(0), e.unwrap_or(0));
                let eid = rec.get("episode_id").and_then(Value::as_str).unwrap_or("");
                let ep = ctx.eps.get(eid);
                let bad = s < 0
                    || e <= s
                    || ep.is_none()
                    || ep.and_then(|x| x.get("erased_at")).map(|v| !v.is_null()).unwrap_or(false);
                if bad {
                    add(&mut codes, "MT-EVID-001");
                } else if let Some(ep) = ep {
                    if let Some(text) = ep.get("content").and_then(|c| c.get("inline_text")).and_then(Value::as_str) {
                        let raw = text.as_bytes();
                        if e as usize > raw.len() || e < s {
                            add(&mut codes, "MT-EVID-001");
                        } else {
                            let slice = &raw[s as usize..e as usize];
                            if sha_tag(slice) != q.unwrap_or("") {
                                add(&mut codes, "MT-EVID-001");
                            }
                        }
                    } else {
                        add(&mut codes, "MT-EVID-001");
                    }
                }
            }
        }
        "revision_link" => {
            let f = rec.get("from_revision_id").and_then(Value::as_str).unwrap_or("");
            let t = rec.get("to_revision_id").and_then(Value::as_str).unwrap_or("");
            if !ctx.revs.contains_key(f) || !ctx.revs.contains_key(t) {
                add(&mut codes, "MT-LINK-REF-001");
            }
        }
        "branch_history_entry" => {
            let lf = rec.get("local_seq_from").and_then(Value::as_i64).unwrap_or(0);
            let lt = rec.get("local_seq_to").and_then(Value::as_i64);
            if lt.map(|t| t <= lf).unwrap_or(false) {
                add(&mut codes, "MT-TX-INT-001");
            }
            if let Some(tt_str) = rec.get("tx_to").and_then(Value::as_str) {
                let tf_str = rec.get("tx_from").and_then(Value::as_str).unwrap_or("");
                match (parse_dt(tt_str), parse_dt(tf_str)) {
                    (Ok(tt), Ok(tf)) if tt > tf => {}
                    _ => add(&mut codes, "MT-TX-INT-001"),
                }
            }
            if let Some(rid) = rec.get("revision_id").and_then(Value::as_str) {
                match ctx.revs.get(rid) {
                    Some(r) => {
                        let ra = r.get("assertion_id").and_then(Value::as_str).unwrap_or("");
                        let ea = rec.get("assertion_id").and_then(Value::as_str).unwrap_or("");
                        if ra != ea {
                            add(&mut codes, "MT-HIST-ID-001");
                        }
                    }
                    None => add(&mut codes, "MT-HIST-ID-001"),
                }
            } else if rec.get("state").and_then(Value::as_str) == Some("retracted")
                && rec.get("assertion_id").and_then(Value::as_str).unwrap_or("").is_empty()
            {
                add(&mut codes, "MT-HIST-ID-001");
            }
        }
        "branch" => {
            let cid = rec.get("head_commit_id").and_then(Value::as_str).unwrap_or("");
            let c = ctx.commits.get(cid);
            let ok = match c {
                Some(c) => {
                    c.get("branch_id").and_then(Value::as_str) == rec.get("branch_id").and_then(Value::as_str)
                        && c.get("local_seq").and_then(Value::as_i64) == rec.get("head_local_seq").and_then(Value::as_i64)
                }
                None => false,
            };
            if !ok {
                add(&mut codes, "MT-BR-HEAD-001");
            }
        }
        "observation_revision" => {
            let roots: HashSet<&str> = rec
                .get("root_episode_ids")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if rec.get("root_proof_count").and_then(Value::as_i64).unwrap_or(-1) != roots.len() as i64 {
                add(&mut codes, "MT-OBS-001");
            }
            for k in ["supporting_revision_ids", "contradicting_revision_ids"] {
                for rid in rec.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    if !ctx.revs.contains_key(rid) {
                        add(&mut codes, "MT-OBS-001");
                    }
                }
            }
        }
        "procedure_version" => {
            if let Some(wf) = rec.get("workflow").filter(|v| !v.is_null()) {
                for c in validate_workflow_codes(wf) {
                    codes.insert(c);
                }
            }
            for sf in rec.get("skill_files").and_then(Value::as_array).into_iter().flatten() {
                let sha = sf.get("sha256").and_then(Value::as_str).unwrap_or("");
                let hex_part = sha.strip_prefix("sha256:").unwrap_or(sha);
                let rel = format!("blobs/sha256/{hex_part}");
                let size = sf.get("size_bytes").and_then(Value::as_u64).unwrap_or(0) as usize;
                match ctx.blobs.get(&rel) {
                    Some(bytes) if sha_tag(bytes) == sha && bytes.len() == size => {
                        let fpath = sf.get("path").and_then(Value::as_str).unwrap_or("");
                        if fpath == "SKILL.md" {
                            let ok = std::str::from_utf8(bytes)
                                .map(|text| skill_frontmatter_valid(text, rec.get("name").and_then(Value::as_str).unwrap_or("")))
                                .unwrap_or(false);
                            if !ok {
                                add(&mut codes, "MT-SKILL-FRONTMATTER-001");
                            }
                        }
                    }
                    _ => add(&mut codes, "MT-SKILL-DIGEST-001"),
                }
            }
        }
        _ => {}
    }
    codes.into_iter().collect()
}

pub fn skill_frontmatter_valid(text: &str, expected_name: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 3 || lines[0].trim_end_matches('\r') != "---" {
        return false;
    }
    let end_fm = lines[1..].iter().position(|l| l.trim_end_matches('\r') == "---").map(|i| i + 1);
    let Some(end) = end_fm else { return false };
    if end <= 1 {
        return false;
    }
    let mut names = Vec::new();
    let mut descs = Vec::new();
    for ln in &lines[1..end] {
        if let Some(rest) = ln.strip_prefix("name:") {
            names.push(rest.trim().to_string());
        }
        if let Some(rest) = ln.strip_prefix("description:") {
            descs.push(rest.trim().to_string());
        }
    }
    names == vec![expected_name.to_string()] && descs.len() == 1 && !descs[0].is_empty()
}

pub fn cross_record_slot_and_history_codes(records: &[Value]) -> Vec<String> {
    let mut codes: BTreeSet<String> = BTreeSet::new();
    let mut slot_meta: HashMap<String, HashSet<(String, String, String)>> = HashMap::new();
    for r in records {
        if r.get("record_type").and_then(Value::as_str) != Some("assertion_revision") {
            continue;
        }
        if let Some(slot) = r.get("slot_id").and_then(Value::as_str) {
            let meta = (
                r.get("subject_entity_id").and_then(Value::as_str).unwrap_or("").to_string(),
                r.get("predicate_id").and_then(Value::as_str).unwrap_or("").to_string(),
                r.get("scope_hash").and_then(Value::as_str).unwrap_or("").to_string(),
            );
            slot_meta.entry(slot.to_string()).or_default().insert(meta);
        }
    }
    if slot_meta.values().any(|s| s.len() != 1) {
        add(&mut codes, "MT-SLOT-CONSISTENCY-001");
    }

    let mut groups: HashMap<(String, String), Vec<(i64, i64)>> = HashMap::new();
    for h in records {
        if h.get("record_type").and_then(Value::as_str) != Some("branch_history_entry") {
            continue;
        }
        let key = (
            h.get("branch_id").and_then(Value::as_str).unwrap_or("").to_string(),
            h.get("assertion_id").and_then(Value::as_str).unwrap_or("").to_string(),
        );
        let lf = h.get("local_seq_from").and_then(Value::as_i64).unwrap_or(0);
        let lt = h.get("local_seq_to").and_then(Value::as_i64).unwrap_or(i64::MAX);
        groups.entry(key).or_default().push((lf, lt));
    }
    for items in groups.values_mut() {
        items.sort_by_key(|x| x.0);
        for pair in items.windows(2) {
            if pair[0].1 > pair[1].0 {
                add(&mut codes, "MT-TX-INT-001");
            }
        }
    }
    codes.into_iter().collect()
}

pub fn ast_limits_only_codes(ast: &Value) -> Vec<String> {
    if ast_depth(ast) > 16 || ast_nodes(ast) > 500 { vec!["MT-AST-LIMIT-001".into()] } else { Vec::new() }
}

use std::collections::BTreeMap;

use serde_json::{json, Value};

use memtrace_store::embed::EmbeddingProfile;
use memtrace_store::proc::ProcVersionSpec;

use crate::{MResult, StoreError};

pub fn memtrace_capability_matrix() -> Value {
    json!({
        "episodic_memory": true,
        "bitemporal_intervals": true,
        "branch_fork_overlay_merge": true,
        "provenance_span_sha256": true,
        "procedural_workflow_ast": true,
        "tool_binding_governance": true,
        "signed_bundle": true,
        "origin_identity_map_incremental": true,
    })
}

pub fn import_mem0_items(items: &[Value], target_space_hint: Option<String>) -> (Vec<Value>, Value) {
    let mut out = Vec::new();
    for m in items {
        let text = m.get("memory").and_then(Value::as_str).or_else(|| m.get("text").and_then(Value::as_str)).unwrap_or("").to_string();
        if text.is_empty() {
            continue;
        }
        let created = m.get("created_at").and_then(Value::as_str).map(str::to_string)
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        out.push(json!({
            "kind": "episode",
            "content": text,
            "session_id": m.get("run_id").and_then(Value::as_str),
            "reference_time": created,
            "source_kind": "external_doc",
            "subject_ids": m.get("user_id").and_then(Value::as_str).map(|u| vec![format!("external:{u}")]).unwrap_or_default(),
            "space_hint": target_space_hint,
            "origin_meta": {"mem0_id": m.get("id"), "user_id": m.get("user_id"), "agent_id": m.get("agent_id"), "run_id": m.get("run_id"), "metadata": m.get("metadata")},
        }));
    }
    let loss = json!({
        "adapter": "mem0",
        "direction": "import",
        "capability_matrix": {
            "text_facts_and_memories": "supported_as_episodes_and_assertion_candidates",
            "user_agent_run_association": "preserved_in_origin_meta_and_subject_ids",
            "timestamps": "created_at preserved as reference_time; no historical transaction axis in source API",
            "bitemporal_valid_intervals": "lossy_source_api_has_no_explicit_intervals",
            "branch_fork_overlay": "not_supported_by_mem0_public_model",
            "byte_span_evidence_hash": "reconstructed_against_imported_episode_text_only",
        },
        "loss_count": items.len(),
        "notes": ["Mem0 public API stores mutable facts; dual-time branch history cannot be reconstructed without Mem0 commit logs."],
    });
    (out, loss)
}

pub fn import_graphiti_payload(payload: &Value) -> (Vec<Value>, Value) {
    let nodes = payload.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
    let edges = payload.get("edges").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut facts = Vec::new();
    for e in &edges {
        let name = e.get("name").and_then(Value::as_str).unwrap_or("related_to");
        let pid: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let pid_clean = if pid.len() < 2 { "related_to".to_string() } else { pid };
        let va = e.get("valid_at").and_then(Value::as_str).map(str::to_string);
        let vto = e.get("invalid_at").and_then(Value::as_str).map(str::to_string);
        facts.push(json!({
            "predicate_id": pid_clean,
            "fact_text": e.get("fact").and_then(Value::as_str).unwrap_or(""),
            "source_node_uuid": e.get("source_node_uuid"),
            "target_node_uuid": e.get("target_node_uuid"),
            "valid_from": va,
            "valid_to": vto,
            "created_at_source": e.get("created_at"),
            "episodes": e.get("episodes"),
        }));
    }
    let loss = json!({
        "adapter": "graphiti",
        "direction": "import",
        "nodes_mapped": nodes.len(),
        "edges_mapped": edges.len(),
        "capability_matrix": {
            "episodic_nodes": "mapped_to_episodes",
            "entity_nodes": "mapped_to_entities",
            "entity_edge_valid_at_invalid_at": "mapped_to_valid_during_intervals",
            "created_expired_axis": "approximated_as_transaction_axis_because_graphiti_sets_expired_at_immediately_on_invalidation",
            "byte_span_evidence": "graphiti_episodes_reference_without_byte_spans",
        },
        "notes": ["Import from Graphiti requires an authenticated endpoint (official reference server has no auth; never connect to unauthenticated public endpoints)."],
    });
    (facts, loss)
}

pub fn import_letaview_blocks_or_memfs(blocks: &[Value], files: &[Value]) -> (Vec<Value>, Value) {
    let mut out = Vec::new();
    for b in blocks {
        let label = b.get("label").and_then(Value::as_str).unwrap_or("block").to_string();
        let content = b.get("value").and_then(Value::as_str).or_else(|| b.get("content").and_then(Value::as_str)).unwrap_or("").to_string();
        out.push(json!({"block_label": label, "content": content}));
    }
    for f in files {
        let path = f.get("path").and_then(Value::as_str).unwrap_or("memfs").to_string();
        let text = f.get("content").and_then(Value::as_str).unwrap_or("").to_string();
        if !text.is_empty() {
            out.push(json!({"kind": "episode", "content": text, "source_kind": "external_doc", "origin_meta": {"letta_path": path}}));
        }
    }
    let loss = json!({
        "adapter": "letta_memfs",
        "capability_matrix": {
            "blocks": "mapped_to_context_blocks",
            "files": "mapped_to_episodes_and_collections",
            "implicit_graph_in_plain_markdown": "preserved_as_text_without_hidden_llm_reextraction",
            "internal_git_commit_graph": "lossy_flattened_to_versions",
        },
    });
    (out, loss)
}

pub fn skill_frontmatter(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {}\n---\n\n", description.replace('\n', " "))
}

pub type SkillPackage = (Vec<u8>, Vec<(String, Vec<u8>)>, String);

pub fn build_skill_package_files(
    name: &str,
    description: &str,
    body_markdown: &str,
    workflow: Option<&Value>,
) -> SkillPackage {
    let mut skill_md = skill_frontmatter(name, description);
    skill_md.push_str(body_markdown);
    if !body_markdown.ends_with('\n') {
        skill_md.push('\n');
    }
    let skill_bytes = skill_md.into_bytes();
    let skill_digest = memtrace_core::hash::sha_tag(&skill_bytes);
    let mut entries = vec![("SKILL.md".to_string(), skill_bytes)];

    if let Some(wf) = workflow {
        let wf_bytes = serde_json::to_vec_pretty(wf).unwrap_or_default();
        entries.push(("references/memtrace-workflow.json".into(), wf_bytes));
    }

    let skill_files: Vec<Value> = entries.iter().map(|(p, b)| json!({
        "path": p, "sha256": memtrace_core::hash::sha_tag(b), "size_bytes": b.len() as u64,
    })).collect();
    let compatibility = Some("agent-skills-v1; memtrace-workflow-json-v1");
    let _ = compatibility;
    let _ = skill_digest;
    (serde_json::to_vec(&skill_files).unwrap_or_default(), entries, skill_digest)
}

pub fn skill_files_manifest_array(entries: &[(String, Vec<u8>)]) -> Vec<Value> {
    entries.iter().map(|(p, b)| json!({
        "path": p, "sha256": memtrace_core::hash::sha_tag(b), "size_bytes": b.len() as u64,
    })).collect()
}

pub fn skill_files_to_proc_spec(
    name: &str,
    description: &str,
    entries: &[(String, Vec<u8>)],
    origin_trust_tier: &str,
    default_status: &str,
) -> MResult<(ProcVersionSpec, BTreeMap<String, Vec<u8>>, String)> {
    let mut workflow = None;
    let mut skill_files_map = BTreeMap::new();
    for (rel, bytes) in entries {
        if rel == "references/memtrace-workflow.json" {
            let wf: Value = serde_json::from_slice(bytes).map_err(|e| StoreError::invalid_params(format!("memtrace-workflow.json invalid: {e}")))?;
            workflow = Some(wf);
        }
        skill_files_map.insert(format!("blobs/sha256/{}", memtrace_core::hash::sha256_hex(bytes)), bytes.clone());
    }
    let files_manifest = skill_files_manifest_array(entries);
    let kind = if workflow.is_some() { "workflow" } else { "skill_package" };
    let skill_manifest = json!({"files": files_manifest, "compatibility": "agent-skills-v1"});

    // Cross-trust domain rule: imported skills default to candidate even if source status active.
    let status = if default_status == "active" { "candidate" } else { default_status };
    let effective_kind = if workflow.is_some() { "workflow" } else { kind };
    let spec = ProcVersionSpec {
        procedure_id: uuid::Uuid::now_v7(),
        name: name.to_string(),
        display_description: description.to_string(),
        kind: effective_kind.into(),
        status: status.into(),
        risk_tier: "read_only".into(),
        origin_trust_tier: origin_trust_tier.to_string(),
        target_role: "any".into(),
        scope: json!({}),
        rule: None,
        workflow: workflow.clone(),
        skill_manifest: Some(skill_manifest),
        derived_from_revision_ids: Vec::new(),
        derived_from_episode_ids: Vec::new(),
        activation: None,
        valid_from: chrono::Utc::now(),
        valid_to: None,
    };
    Ok((spec, skill_files_map, kind.into()))
}

pub fn parse_skill_md_frontmatter(text: &str) -> MResult<(String, String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() || lines[0].trim_end_matches('\r') != "---" {
        return Err(StoreError::invalid_params("SKILL.md missing opening frontmatter ---"));
    }
    let end = lines[1..].iter().position(|l| l.trim_end_matches('\r') == "---")
        .ok_or_else(|| StoreError::invalid_params("SKILL.md missing closing frontmatter ---"))? + 1;
    let fm_yaml = lines[1..end].join("\n");
    let v: serde_yaml::Value = serde_yaml::from_str(&fm_yaml).map_err(|e| StoreError::invalid_params(format!("SKILL.md frontmatter YAML invalid: {e}")))?;
    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let description = v.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if name.is_empty() || description.is_empty() {
        return Err(StoreError::invalid_params("SKILL.md frontmatter requires name and description"));
    }
    let body: String = lines[end + 1..].join("\n");
    Ok((name, description, body))
}

pub fn model_profile_json_for_target(dim: u32) -> Value {
    let mut p = EmbeddingProfile::local_default();
    p.dim = dim;
    p.fingerprint_sha256 = p.computed_fingerprint().unwrap_or_default();
    p.to_manifest_json()
}

/// Guard external system endpoints: refuse plain-HTTP public hosts, cloud metadata IPs and unauthenticated external Graphiti endpoints.
pub fn validate_external_endpoint(url: &str, auth_header_configured: bool, require_auth: bool) -> MResult<()> {
    let u = reqwest::Url::parse(url).map_err(|e| StoreError::invalid_params(format!("invalid external endpoint URL: {e}")))?;
    let host = u.host_str().unwrap_or("");
    let is_local = host == "localhost" || host == "127.0.0.1" || host == "::1" || host.ends_with(".internal") || host.starts_with("10.") || host.starts_with("192.168.");
    if u.scheme() != "https" && !(u.scheme() == "http" && is_local) {
        return Err(StoreError::business("MTX-ADAPTER-ENDPOINT-INSECURE", "external adapter endpoint must use HTTPS (HTTP allowed only on local/private loopback)"));
    }
    if host.starts_with("169.254.") || host == "metadata.google.internal" {
        return Err(StoreError::business("MTX-SSRF-BLOCKED", "cloud metadata endpoint is blocked"));
    }
    if require_auth && !auth_header_configured {
        return Err(StoreError::business("MTX-ADAPTER-AUTH-REQUIRED", "refusing to connect to unauthenticated external API endpoint (especially Graphiti reference server)"));
    }
    Ok(())
}

/// Convert local `.mtrace` bundle files into an OCI manifest+layers pair description without side effects (for adapter tests).
pub fn markdown_projection_for_records(records: &[Value]) -> String {
    let mut out = String::from("# MemTrace Memory Projection (Read-Only View)\n\nGenerated by MemTrace. Canonical truth remains the database.\n\n");
    for r in records {
        if r.get("record_type").and_then(Value::as_str) == Some("assertion_revision") {
            out.push_str(&format!("- `{}` ({})\n", r.get("predicate_id").and_then(Value::as_str).unwrap_or("fact"), r.get("revision_id").and_then(Value::as_str).unwrap_or("")));
        }
    }
    out
}

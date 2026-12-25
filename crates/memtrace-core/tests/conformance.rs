use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use memtrace_core::conflict::{conflict_relation, resolve_conflict};
use memtrace_core::domain::{
    ast_limits_only_codes, cross_record_slot_and_history_codes, validate_record_domain_codes,
    valid_member_path, DomainContext,
};
use memtrace_core::hash::{
    check_safe_numbers, embedding_fingerprint, jcs_bytes, sha256_hex, sha_tag,
};
use memtrace_core::policy::{
    import_trust_gate, merge3, procedure_context_decision, render_identity_json, sanitize_text,
};
use memtrace_core::schemas::{record_type_to_def, SchemaRegistry};
use memtrace_core::signing::{key_id_from_public_pem, verify_manifest_signature};
use memtrace_core::temporal::query_wire_visible_revs;
use memtrace_core::types::ScopeName;
use serde_json::{json, Value};

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/examples")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn read_bundle() -> (Value, Vec<Value>, HashMap<String, Vec<u8>>) {
    let dir = examples_dir().join("bundle-valid");
    let manifest = read_json(&dir.join("mtrace-manifest.json"));
    let mut records = Vec::new();
    let files = manifest.get("files").and_then(Value::as_array).expect("files");
    for f in files {
        let rel = f.get("path").and_then(Value::as_str).unwrap_or("");
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let raw = fs::read_to_string(dir.join(rel)).expect("read jsonl");
            for ln in raw.lines() {
                if !ln.trim().is_empty() {
                    records.push(serde_json::from_str::<Value>(ln).expect("jsonl line"));
                }
            }
        }
    }
    let mut blobs = HashMap::new();
    let blobs_dir = dir.join("blobs/sha256");
    for entry in fs::read_dir(&blobs_dir).expect("blobs dir") {
        let entry = entry.expect("entry");
        if entry.path().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            blobs.insert(format!("blobs/sha256/{name}"), fs::read(entry.path()).expect("blob bytes"));
        }
    }
    (manifest, records, blobs)
}

fn ptr_tokens(pointer: &str) -> Vec<String> {
    if pointer.is_empty() {
        return Vec::new();
    }
    assert!(pointer.starts_with('/'));
    pointer[1..]
        .split('/')
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        .collect()
}

fn nav_mut<'a>(node: &'a mut Value, toks: &[String]) -> &'a mut Value {
    if toks.is_empty() {
        return node;
    }
    match node {
        Value::Array(arr) => {
            let idx: usize = toks[0].parse().unwrap();
            nav_mut(&mut arr[idx], &toks[1..])
        }
        Value::Object(_) => {
            let key = toks[0].clone();
            let child = node.get_mut(&key).expect("patch path key exists");
            nav_mut(child, &toks[1..])
        }
        _ => panic!("patch path traverses non-container"),
    }
}

fn apply_patch(doc: &Value, ops: &[Value]) -> Value {
    let mut cur = doc.clone();
    for op in ops {
        let kind = op["op"].as_str().unwrap();
        let toks = ptr_tokens(op["path"].as_str().unwrap());
        if toks.is_empty() {
            if kind == "replace" || kind == "add" {
                cur = op["value"].clone();
                continue;
            }
            panic!("root remove not supported");
        }
        let parent = nav_mut(&mut cur, &toks[..toks.len() - 1]);
        let last = toks.last().unwrap().as_str();
        match parent {
            Value::Array(arr) => match kind {
                "add" => {
                    if last == "-" {
                        arr.push(op["value"].clone());
                    } else {
                        arr.insert(last.parse().unwrap(), op["value"].clone());
                    }
                }
                "replace" => {
                    let i: usize = last.parse().unwrap();
                    arr[i] = op["value"].clone();
                }
                "remove" => {
                    arr.remove(last.parse::<usize>().unwrap());
                }
                _ => panic!("bad op {kind}"),
            },
            Value::Object(map) => match kind {
                "add" | "replace" => {
                    map.insert(last.to_string(), op["value"].clone());
                }
                "remove" => {
                    map.remove(last);
                }
                _ => panic!("bad op {kind}"),
            },
            _ => panic!("patch target not container"),
        }
    }
    cur
}

#[test]
fn jcs_canonical_vectors_match_python_and_node() {
    let vs = read_json(&examples_dir().join("canonical-vectors.json"));
    let arr = vs.as_array().unwrap();
    assert!(arr.len() >= 6);
    let mut surrogate_checked = false;
    for v in arr {
        let b = jcs_bytes(&v["input"]).unwrap();
        assert_eq!(b.as_slice(), v["canonical_utf8"].as_str().unwrap().as_bytes(), "{}", v["name"]);
        assert_eq!(b.len() as u64, v["byte_length"].as_u64().unwrap());
        assert_eq!(sha256_hex(&b), v["sha256_hex"].as_str().unwrap());
        if let Some(obj) = v["input"].as_object() {
            if obj.contains_key("😀") && obj.contains_key("\u{e000}") {
                assert!(obj.keys().find(|k| k.as_str() == "😀").is_some());
                let s = String::from_utf8(b.clone()).unwrap();
                assert!(s.find("😀").unwrap() < s.find('\u{e000}').unwrap());
                surrogate_checked = true;
            }
        }
    }
    assert!(surrogate_checked, "surrogate ordering vector exercised");
}

#[test]
fn manifest_checksums_files_and_ed25519_signatures() {
    let (manifest, _, _) = read_bundle();
    let reg = SchemaRegistry::global();
    assert!(reg.validate_manifest(&manifest).unwrap().is_empty());
    check_safe_numbers(&manifest, true).unwrap();

    for m in manifest["embedding_models"].as_array().unwrap() {
        let arr = serde_json::json!([
            m["provider"], m["model_name"], m["model_revision_digest"],
            m["dim"], m["distance_metric"], m["normalization"], m["text_preprocessing_id"]
        ]);
        let fields = arr.as_array().unwrap();
        assert_eq!(embedding_fingerprint(fields).unwrap(), m["fingerprint_sha256"].as_str().unwrap());
    }

    let dir = examples_dir().join("bundle-valid");
    let mut manifest_paths = BTreeSet::new();
    for f in manifest["files"].as_array().unwrap() {
        let rel = f["path"].as_str().unwrap();
        assert!(valid_member_path(rel), "{rel}");
        assert!(manifest_paths.insert(rel.to_string()), "duplicate path {rel}");
        let raw = fs::read(dir.join(rel)).expect("file exists");
        assert_eq!(raw.len() as u64, f["uncompressed_bytes"].as_u64().unwrap());
        assert_eq!(sha_tag(&raw), f["sha256"].as_str().unwrap());
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = String::from_utf8(raw).unwrap();
            let lines = text.lines().filter(|l| !l.trim().is_empty()).count() as u64;
            assert_eq!(lines, f["row_count"].as_u64().unwrap());
        }
    }

    let checksums = fs::read_to_string(dir.join("checksums.sha256")).unwrap();
    let mut cmap = HashMap::new();
    for ln in checksums.lines() {
        let (h, rel) = ln.split_once("  ").expect("checksum format");
        assert_eq!(h.len(), 64);
        cmap.insert(rel.to_string(), h.to_string());
    }
    let mut expected_cpaths = manifest_paths.clone();
    expected_cpaths.insert("mtrace-manifest.json".into());
    assert_eq!(cmap.keys().cloned().collect::<BTreeSet<_>>(), expected_cpaths);
    for (rel, h) in &cmap {
        assert_eq!(&sha256_hex(&fs::read(dir.join(rel)).unwrap()), h);
    }

    let sig_info = &manifest["integrity"]["signature"];
    let pub_pem = sig_info["public_key_pem"].as_str().unwrap();
    assert_eq!(key_id_from_public_pem(pub_pem).unwrap(), sig_info["key_id"].as_str().unwrap());
    let sig_bytes = fs::read(dir.join(sig_info["detached_signature_path"].as_str().unwrap())).unwrap();

    let mut tampered_m = manifest.clone();
    tampered_m["producer"]["version"] = json!("9.9.9");
    let mut tampered_s = sig_bytes.clone();
    let last = tampered_s.len() - 1;
    tampered_s[last] ^= 0x01;

    let results = [
        verify_manifest_signature(pub_pem, &manifest, &sig_bytes),
        verify_manifest_signature(pub_pem, &tampered_m, &sig_bytes),
        verify_manifest_signature(pub_pem, &manifest, &tampered_s),
    ];
    assert_eq!(results, [true, false, false]);

    let domain = read_json(&examples_dir().join("domain-scenarios.json"));
    let pinned: Vec<String> = domain["trust_policy"]["pinned_signer_key_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(import_trust_gate("none", None, &pinned, false), (false, "POLICY_UNSIGNED_REJECTED"));
    assert_eq!(import_trust_gate("none", None, &pinned, true), (true, "ACCEPT_UNSIGNED"));
    assert_eq!(
        import_trust_gate("ed25519", Some(sig_info["key_id"].as_str().unwrap()), &["sha256:".to_string() + &"1".repeat(64)], false),
        (false, "POLICY_SIGNER_NOT_TRUSTED")
    );
    assert_eq!(
        import_trust_gate("ed25519", Some(sig_info["key_id"].as_str().unwrap()), &pinned, false),
        (true, "ACCEPT_TRUSTED_SIGNATURE")
    );
}

#[test]
fn all_68_records_schema_and_domain_and_12_mcp_tools() {
    let reg = SchemaRegistry::global();
    let (_, records, blobs) = read_bundle();
    let ctx = DomainContext::from_records(&records);
    let ctx_with_blobs = DomainContext { blobs, ..ctx };

    let mut covered = BTreeSet::new();
    assert_eq!(records.len(), 68);
    for rec in &records {
        let rt = rec["record_type"].as_str().unwrap();
        let def = record_type_to_def(rt).unwrap();
        covered.insert(def.to_string());
        let se = reg.validate_record_by_type(rec).unwrap();
        assert!(se.is_empty(), "schema errors on {rt}: {se:?}");
        let de = validate_record_domain_codes(rec, &ctx_with_blobs);
        assert!(de.is_empty(), "domain errors on {rt}: {de:?}");
    }
    assert_eq!(covered.len(), 14);
    assert!(cross_record_slot_and_history_codes(&records).is_empty());

    let mcp_valid = read_json(&examples_dir().join("mcp-tools-valid.json"));
    let names = reg.tool_names();
    assert_eq!(names.len(), 12);
    let mut seen_defs = BTreeSet::new();
    let items = mcp_valid.as_array().unwrap();
    assert_eq!(items.len(), 12);
    for item in items {
        let tool = item["tool"].as_str().unwrap();
        assert!(names.contains(&tool.to_string()));
        let ei = reg.validate_tool_input(tool, &item["input"]).unwrap();
        assert!(ei.is_empty(), "{tool} input errors: {ei:?}");
        let eo = reg.validate_tool_output(tool, &item["output"]).unwrap();
        assert!(eo.is_empty(), "{tool} output errors: {eo:?}");
        let (i, o) = reg.tool_input_output_defs(tool).unwrap();
        seen_defs.insert(i);
        seen_defs.insert(o);
    }
    assert_eq!(seen_defs.len(), 24);
}

#[test]
fn schema_negative_cases_base_passes_patch_fails() {
    let reg = SchemaRegistry::global();
    let neg = read_json(&examples_dir().join("schema-invalid-cases.json"));
    let cases = neg.as_array().unwrap();
    assert_eq!(cases.len(), 14);
    for c in cases {
        let sf = c["schema_file"].as_str().unwrap();
        let ptr = c["schema_ptr"].as_str().unwrap();
        let b_errs = reg.validate_schema_file_ptr(sf, ptr, &c["base"]).unwrap();
        assert!(b_errs.is_empty(), "base should pass {}: {b_errs:?}", c["name"]);
        let patched = apply_patch(&c["base"], c["patch"].as_array().unwrap());
        let p_errs = reg.validate_schema_file_ptr(sf, ptr, &patched).unwrap();
        assert!(!p_errs.is_empty(), "patched should fail {}", c["name"]);
    }
}

#[test]
fn domain_boundary_cases_pass_schema_but_fail_domain_with_single_code() {
    let reg = SchemaRegistry::global();
    let (_, records, _) = read_bundle();
    let ctx = DomainContext::from_records(&records);
    let domain = read_json(&examples_dir().join("domain-scenarios.json"));
    let cases = domain["domain_boundary_negative_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 9);
    for c in cases {
        let base = &c["base"];
        let patched = apply_patch(base, c["patch"].as_array().unwrap());
        if c.get("manifest_file_item").and_then(Value::as_bool) == Some(true) {
            assert!(reg.validate_manifest_file_item(base).unwrap().is_empty());
            assert!(reg.validate_manifest_file_item(&patched).unwrap().is_empty());
            let codes: Vec<String> = if valid_member_path(patched["path"].as_str().unwrap()) {
                vec![]
            } else {
                vec!["MT-PKG-PATH-001".into()]
            };
            assert_eq!(codes, vec![c["expected_code"].as_str().unwrap()]);
            continue;
        }
        let def = c["schema_def"].as_str().unwrap();
        assert!(reg.validate_record(def, base).unwrap().is_empty(), "{} base schema", c["name"]);
        assert!(reg.validate_record(def, &patched).unwrap().is_empty(), "{} patched schema must pass", c["name"]);

        let codes = if c.get("workflow_only").and_then(Value::as_bool) == Some(true) {
            memtrace_core::workflow::validate_workflow_codes(&patched)
        } else if def == "conditionAst" {
            ast_limits_only_codes(&patched)
        } else {
            validate_record_domain_codes(&patched, &ctx)
        };
        assert_eq!(codes, vec![c["expected_code"].as_str().unwrap()], "case {}", c["name"]);
    }
}

#[test]
fn positive_domain_scenarios_all_match_expectations() {
    let (manifest, records, _) = read_bundle();
    let ctx = DomainContext::from_records(&records);
    let domain = read_json(&examples_dir().join("domain-scenarios.json"));

    let branches: Vec<Value> = ctx.branches.values().cloned().collect();
    let history: Vec<Value> = records.iter().filter(|r| r["record_type"] == "branch_history_entry").cloned().collect();
    let revisions: Vec<Value> = ctx.revs.values().cloned().collect();

    for q in domain["bitemporal_and_branch_queries"].as_array().unwrap() {
        let pf = if q["mode"] == "all_lives_in" { "lives_in" } else { "preferred_editor" };
        let got = query_wire_visible_revs(
            &branches, &history, &revisions,
            q["branch_id"].as_str().unwrap(),
            q["local_seq"].as_i64().unwrap(),
            q["valid_at"].as_str().unwrap(),
            Some(pf),
            false,
        )
        .unwrap();
        let mut expected: Vec<String> = q["expected_revision_ids"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        expected.sort();
        assert_eq!(got, expected, "{}", q["name"]);
    }

    for cp in domain["predicate_conflict_pairs"].as_array().unwrap() {
        let ra = &ctx.revs[cp["left_revision_id"].as_str().unwrap()];
        let rb = &ctx.revs[cp["right_revision_id"].as_str().unwrap()];
        let pred = &ctx.preds[ra["predicate_id"].as_str().unwrap()];
        assert_eq!(conflict_relation(ra, rb, pred).as_wire(), cp["expected_relation"].as_str().unwrap());
    }

    for rc in domain["persona_and_provenance_render"].as_array().unwrap() {
        assert_eq!(render_identity_json(rc), rc["expected"], "{}", rc["name"]);
    }

    let base_emb = &manifest["embedding_models"][0];
    for vc in domain["vector_restore_cases"].as_array().unwrap() {
        let mut td = base_emb.clone();
        for (k, v) in vc["target_descriptor_overrides"].as_object().unwrap() {
            td[k] = v.clone();
        }
        let arr = serde_json::json!([
            td["provider"], td["model_name"], td["model_revision_digest"],
            td["dim"], td["distance_metric"], td["normalization"], td["text_preprocessing_id"]
        ]);
        let fp = embedding_fingerprint(arr.as_array().unwrap()).unwrap();
        let same_fp = fp == base_emb["fingerprint_sha256"].as_str().unwrap();
        let vectors_present = vc["vectors_present"].as_bool().unwrap();
        let got = if same_fp && vectors_present {
            json!({"mode": "reuse_vectors", "reembed_items": 0, "llm_extract_calls": 0})
        } else {
            json!({"mode": "reembed_only", "reembed_items": 1, "llm_extract_calls": 0})
        };
        assert_eq!(got, vc["expected"], "{}", vc["name"]);
    }

    let fb = &domain["feedback_root_dedup_case"];
    let mut helpful_roots = HashSet::new();
    for e in fb["events"].as_array().unwrap() {
        if e["verdict"] == "helpful" {
            helpful_roots.insert(e["task_run_id"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(helpful_roots.len() as u64, fb["expected_unique_helpful_root_count"].as_u64().unwrap());

    for m in domain["merge_three_way_cases"].as_array().unwrap() {
        assert_eq!(merge3(&m["base"], &m["ours"], &m["theirs"]), m["expected_decision"].as_str().unwrap(), "{}", m["name"]);
    }

    let sc = &domain["sanitizer_case"];
    let ep = &ctx.eps[sc["episode_id"].as_str().unwrap()];
    let cleaned = sanitize_text(ep["content"]["inline_text"].as_str().unwrap());
    for s in sc["expected_contains_strings"].as_array().unwrap() {
        assert!(cleaned.contains(s.as_str().unwrap()), "{s} missing in {cleaned}");
    }
    for cp in sc["expected_forbids_codepoints"].as_array().unwrap() {
        let target = char::from_u32(cp.as_u64().unwrap() as u32).unwrap();
        assert!(!cleaned.chars().any(|c| c == target));
    }

    let procs: HashMap<&str, &Value> = records
        .iter()
        .filter(|r| r["record_type"] == "procedure_version")
        .map(|r| (r["name"].as_str().unwrap(), r))
        .collect();
    let rw: HashSet<ScopeName> = [ScopeName::Read, ScopeName::Write].into_iter().collect();
    let r_only: HashSet<ScopeName> = [ScopeName::Read].into_iter().collect();
    assert!(!procedure_context_decision(procs["quarantined-send-files"], &rw).include);
    assert!(procedure_context_decision(procs["verify-before-answer"], &r_only).include);
    assert!(procedure_context_decision(procs["safe-repo-summary"], &r_only).include);

    // Incremental import mapping persistence simulation.
    let imp = &domain["incremental_import"];
    let ns = imp["origin_namespace"].as_str().unwrap();
    let ssid = imp["source_space_id"].as_str().unwrap();
    let mut mapping: HashMap<(String, String, String), String> = HashMap::new();
    for rec in records.iter().filter(|r| r["record_type"] == "origin_identity_map_entry") {
        mapping.insert(
            (rec["origin_namespace"].as_str().unwrap().into(), rec["source_space_id"].as_str().unwrap().into(), rec["source_id"].as_str().unwrap().into()),
            rec["target_id"].as_str().unwrap().into(),
        );
    }
    let mut run_sim = |ids: &[&str]| -> Vec<String> {
        ids.iter().map(|sid| {
            let key = (ns.to_string(), ssid.to_string(), sid.to_string());
            if let Some(t) = mapping.get(&key) {
                t.clone()
            } else {
                let t = uuid::Uuid::new_v4().to_string();
                mapping.insert(key, t.clone());
                t
            }
        }).collect()
    };
    let b1: Vec<&str> = imp["batch1_source_ids"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let b2: Vec<&str> = imp["batch2_source_ids"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let b1_first = run_sim(&b1);
    let b1_replay = run_sim(&b1);
    let b2_out = run_sim(&b2);
    assert_eq!(b1_first, b1_replay);
    assert_eq!(b2_out[0], b1_first[1]);
    let all: BTreeSet<&String> = b1_first.iter().chain(b2_out.iter()).collect();
    assert_eq!(all.len() as u64, imp["expected_distinct_logical_target_ids"].as_u64().unwrap());
}

#[test]
fn interval_and_conflict_resolution_invariants() {
    let mut pred = json!({"cardinality": "one_per_scope", "conflict_scope_dims": []});
    let incoming = json!({"assertion_id": "a-new", "object": {"kind":"value","value":"shanghai"}, "valid_during": {"from": "2025-06-15T00:00:00Z", "to": null}});
    let high_auth_existing = json!({"assertion_id": "a-old", "object": {"kind":"value","value":"beijing"}, "trust_tier": "authoritative_system", "valid_during": {"from": "2025-01-01T00:00:00Z", "to": null}});
    let low_auth_in = serde_json::json!({"assertion_id": "a-new", "trust_tier": "external_untrusted", "source_kind": "web_untrusted", "object": {"kind":"value","value":"shanghai"}, "valid_during": {"from": "2025-06-15T00:00:00Z", "to": null}});
    let res = resolve_conflict(&low_auth_in, &[high_auth_existing], &pred);
    assert_eq!(res.action, memtrace_core::conflict::ConflictAction::HoldHighAuthority);
    assert!(res.supersede_assertion_ids.is_empty());

    pred["cardinality"] = json!("many");
    let r_multi = resolve_conflict(&incoming, &[], &pred);
    assert_eq!(r_multi.action, memtrace_core::conflict::ConflictAction::CoexistMulti);
}

#[test]
fn explicit_time_anchor_gates_peer_temporal_cutover() {
    use memtrace_core::conflict::{resolve_conflict, ConflictAction};
    use serde_json::json;
    let pred = json!({
        "predicate_id": "lives_in_city", "cardinality": "one_per_scope", "value_type": "string",
        "authority_policy": "prefer_subject_statement", "conflict_scope_dims": []
    });
    let ex_arr = vec![json!({
        "assertion_id": "11111111-1111-4111-8111-111111111111",
        "object": {"kind": "value", "value": "南京"},
        "scope": {}, "valid_during": {"from": "2026-03-01T00:00:00Z", "to": null},
        "trust_tier": "peer_agent", "state": "active", "reference_time": "2026-03-01T00:00:00Z"
    })];
    let mut inc = json!({
        "assertion_id": "22222222-2222-4222-8222-222222222222",
        "object": {"kind": "value", "value": "武汉"},
        "scope": {}, "valid_during": {"from": "2026-03-01T00:00:00.050Z", "to": null},
        "trust_tier": "peer_agent", "modality": "actual", "epistemic_origin": "stated",
        "reference_time": "2026-03-01T00:00:00.050Z", "explicit_time_anchor": false
    });
    let r_no_anchor = resolve_conflict(&inc, &ex_arr, &pred);
    assert_eq!(r_no_anchor.action, ConflictAction::PeerConflictDisputed, "ingest jitter without explicit time anchor must produce disputed conflict, not silent cutover");

    inc["explicit_time_anchor"] = json!(true);
    let r_with_anchor = resolve_conflict(&inc, &ex_arr, &pred);
    assert_eq!(r_with_anchor.action, ConflictAction::TemporalSuccessor, "explicit time anchor enables clean temporal cutover");
}

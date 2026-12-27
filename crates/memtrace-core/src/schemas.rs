use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use jsonschema::Validator;
use serde_json::{json, Map, Value};

use crate::error::CoreError;

const COMMON_RAW: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../spec/jsonschema/common.schema.json"));
const MANIFEST_RAW: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../spec/jsonschema/mtrace-manifest.schema.json"));
const RECORDS_RAW: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../spec/jsonschema/mtrace-records.schema.json"));
const MCP_RAW: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../spec/jsonschema/mcp-tools.schema.json"));

pub const RECORD_TYPE_TO_DEF: &[(&str, &str)] = &[
    ("space", "spaceRecord"),
    ("branch", "branchRecord"),
    ("commit", "commitRecord"),
    ("predicate_def", "predicateDef"),
    ("entity", "entityRecord"),
    ("episode", "episodeRecord"),
    ("assertion_revision", "assertionRevision"),
    ("evidence_link", "evidenceLink"),
    ("revision_link", "revisionLink"),
    ("branch_history_entry", "branchHistoryEntry"),
    ("observation_revision", "observationRevision"),
    ("procedure_version", "procedureVersion"),
    ("context_block", "contextBlock"),
    ("origin_identity_map_entry", "originIdentityMapEntry"),
];

pub fn record_type_to_def(rt: &str) -> Option<&'static str> {
    RECORD_TYPE_TO_DEF.iter().find(|(k, _)| *k == rt).map(|(_, v)| *v)
}

fn file_prefix(file_name: &str) -> Option<&'static str> {
    match file_name {
        "common.schema.json" => Some("common"),
        "mtrace-manifest.schema.json" => Some("manifest"),
        "mtrace-records.schema.json" => Some("records"),
        "mcp-tools.schema.json" => Some("mcp"),
        _ => None,
    }
}

fn rewrite_refs(node: &mut Value, own_prefix: &str, id_to_prefix: &HashMap<String, String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref") {
                if let Some(name) = r.strip_prefix("#/$defs/") {
                    *r = format!("#/$defs/{own_prefix}__{name}");
                } else if let Some((base_id, frag)) = r.split_once('#') {
                    if let Some(target_prefix) = id_to_prefix.get(base_id) {
                        if let Some(name) = frag.strip_prefix("/$defs/") {
                            *r = format!("#/$defs/{target_prefix}__{name}");
                        }
                    }
                }
            }
            for v in map.values_mut() {
                rewrite_refs(v, own_prefix, id_to_prefix);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                rewrite_refs(item, own_prefix, id_to_prefix);
            }
        }
        _ => {}
    }
}

pub struct SchemaRegistry {
    unified_doc: Value,
    mcp_tool_map: Map<String, Value>,
    record_defs: HashMap<String, String>,
    cache: Mutex<HashMap<String, Arc<Validator>>>,
}

static REGISTRY: LazyLock<SchemaRegistry> = LazyLock::new(SchemaRegistry::new);

impl Default for SchemaRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SchemaRegistry {
    pub fn global() -> &'static SchemaRegistry {
        &REGISTRY
    }

    pub fn new() -> Self {
        let common: Value = serde_json::from_str(COMMON_RAW).expect("embedded common schema valid JSON");
        let manifest: Value = serde_json::from_str(MANIFEST_RAW).expect("embedded manifest schema valid JSON");
        let records: Value = serde_json::from_str(RECORDS_RAW).expect("embedded records schema valid JSON");
        let mcp: Value = serde_json::from_str(MCP_RAW).expect("embedded mcp schema valid JSON");

        let id_to_prefix: HashMap<String, String> = [
            &common, &manifest, &records, &mcp,
        ]
        .into_iter()
        .filter_map(|d| {
            let id = d.get("$id")?.as_str()?.to_string();
            let fname = id.rsplit('/').next()?.to_string();
            Some((id, file_prefix(&fname)?.to_string()))
        })
        .collect();

        let mut unified_defs = Map::new();
        for (doc, prefix) in [
            (&common, "common"),
            (&records, "records"),
            (&mcp, "mcp"),
        ] {
            if let Some(defs) = doc.get("$defs").and_then(Value::as_object) {
                for (name, val) in defs {
                    let mut v = val.clone();
                    rewrite_refs(&mut v, prefix, &id_to_prefix);
                    unified_defs.insert(format!("{prefix}__{name}"), v);
                }
            }
        }
        let mut mroot = manifest.clone();
        if let Some(obj) = mroot.as_object_mut() {
            obj.remove("$id");
        }
        rewrite_refs(&mut mroot, "manifest", &id_to_prefix);
        unified_defs.insert("manifest__root".into(), mroot);

        let unified_doc = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": Value::Object(unified_defs),
        });

        let record_defs = RECORD_TYPE_TO_DEF.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();

        Self {
            unified_doc,
            mcp_tool_map: mcp.get("x-memtrace-tools").and_then(Value::as_object).cloned().unwrap_or_default(),
            record_defs,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn pointer_for(&self, schema_file: &str, schema_ptr: &str) -> Result<String, CoreError> {
        let prefix = file_prefix(schema_file).ok_or_else(|| CoreError::Schema(format!("unknown schema file '{schema_file}'")))?;
        if schema_ptr.is_empty() {
            Ok(format!("#/$defs/{prefix}__root"))
        } else if let Some(rest) = schema_ptr.strip_prefix("/$defs/") {
            Ok(format!("#/$defs/{prefix}__{rest}"))
        } else if schema_ptr.starts_with('/') {
            Ok(format!("#/$defs/{prefix}__root{schema_ptr}"))
        } else {
            Err(CoreError::Schema(format!("unsupported schema_ptr '{schema_ptr}'")))
        }
    }

    fn get_validator(&self, key: &str, pointer: &str) -> Result<Arc<Validator>, CoreError> {
        if let Ok(cache) = self.cache.lock() {
            if let Some(v) = cache.get(key) {
                return Ok(v.clone());
            }
        }
        let mut doc = self.unified_doc.clone();
        doc.as_object_mut()
            .ok_or_else(|| CoreError::Schema("unified doc not object".into()))?
            .insert("$ref".into(), Value::String(pointer.to_string()));
        let validator = build_validator(&doc)?;
        let arc = Arc::new(validator);
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(key.to_string(), arc.clone());
        }
        Ok(arc)
    }

    pub fn validate_schema_file_ptr(&self, schema_file: &str, schema_ptr: &str, instance: &Value) -> Result<Vec<String>, CoreError> {
        let ptr = self.pointer_for(schema_file, schema_ptr)?;
        let key = format!("{schema_file}#{ptr}");
        let v = self.get_validator(&key, &ptr)?;
        Ok(collect_errors(&v, instance))
    }

    pub fn validate_record(&self, def_name: &str, instance: &Value) -> Result<Vec<String>, CoreError> {
        self.validate_schema_file_ptr("mtrace-records.schema.json", &format!("/$defs/{def_name}"), instance)
    }

    pub fn validate_record_by_type(&self, rec: &Value) -> Result<Vec<String>, CoreError> {
        let rt = rec.get("record_type").and_then(Value::as_str).unwrap_or("");
        let def = record_type_to_def(rt).ok_or_else(|| CoreError::Schema(format!("unknown record_type '{rt}'")))?;
        self.validate_record(def, rec)
    }

    pub fn validate_manifest(&self, manifest: &Value) -> Result<Vec<String>, CoreError> {
        self.validate_schema_file_ptr("mtrace-manifest.schema.json", "", manifest)
    }

    pub fn validate_manifest_file_item(&self, item: &Value) -> Result<Vec<String>, CoreError> {
        self.validate_schema_file_ptr("mtrace-manifest.schema.json", "/properties/files/items", item)
    }

    pub fn validate_common_def(&self, def: &str, instance: &Value) -> Result<Vec<String>, CoreError> {
        self.validate_schema_file_ptr("common.schema.json", &format!("/$defs/{def}"), instance)
    }

    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.mcp_tool_map.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn tool_input_output_defs(&self, tool: &str) -> Option<(String, String)> {
        let m = self.mcp_tool_map.get(tool)?.as_object()?;
        let inp = m.get("input")?.as_str()?.rsplit('/').next()?.to_string();
        let out = m.get("output")?.as_str()?.rsplit('/').next()?.to_string();
        Some((inp, out))
    }

    pub fn tool_input_schema_for_mcp(&self, tool: &str) -> Option<Value> {
        let (inp, _) = self.tool_input_output_defs(tool)?;
        self.unified_doc.get("$defs")?.get(format!("mcp__{inp}")).cloned()
    }

    pub fn tool_output_schema_for_mcp(&self, tool: &str) -> Option<Value> {
        let (_, out) = self.tool_input_output_defs(tool)?;
        self.unified_doc.get("$defs")?.get(format!("mcp__{out}")).cloned()
    }

    pub fn validate_tool_input(&self, tool: &str, instance: &Value) -> Result<Vec<String>, CoreError> {
        let (inp, _) = self.tool_input_output_defs(tool).ok_or_else(|| CoreError::Schema(format!("unknown tool '{tool}'")))?;
        self.validate_schema_file_ptr("mcp-tools.schema.json", &format!("/$defs/{inp}"), instance)
    }

    pub fn validate_tool_output(&self, tool: &str, instance: &Value) -> Result<Vec<String>, CoreError> {
        let (_, out) = self.tool_input_output_defs(tool).ok_or_else(|| CoreError::Schema(format!("unknown tool '{tool}'")))?;
        self.validate_schema_file_ptr("mcp-tools.schema.json", &format!("/$defs/{out}"), instance)
    }

    pub fn record_def_count(&self) -> usize {
        self.record_defs.len()
    }

    pub fn standalone_def_schema(&self, unified_key: &str) -> Option<Value> {
        let defs = self.unified_doc.get("$defs")?.as_object()?;
        let root = defs.get(unified_key)?.clone();
        let mut needed = std::collections::BTreeSet::new();
        let mut queue = vec![root.clone()];
        while let Some(v) = queue.pop() {
            match v {
                Value::Object(map) => {
                    for (k, val) in &map {
                        if k == "$ref" {
                            if let Some(key) = val.as_str().and_then(|s| s.strip_prefix("#/$defs/")) {
                                if needed.insert(key.to_string()) {
                                    if let Some(target) = defs.get(key) {
                                        queue.push(target.clone());
                                    }
                                }
                            }
                        } else {
                            queue.push(val.clone());
                        }
                    }
                }
                Value::Array(arr) => {
                    for item in arr {
                        queue.push(item.clone());
                    }
                }
                _ => {}
            }
        }
        needed.remove(unified_key);
        let mut out = root;
        if let Some(obj) = out.as_object_mut() {
            let sub: serde_json::Map<String, Value> = needed
                .into_iter()
                .filter_map(|k| defs.get(&k).map(|v| (k, v.clone())))
                .collect();
            if !sub.is_empty() {
                obj.insert("$defs".into(), Value::Object(sub));
            }
        }
        Some(out)
    }

    pub fn tool_standalone_input_schema(&self, tool: &str) -> Option<Value> {
        let (inp, _) = self.tool_input_output_defs(tool)?;
        self.standalone_def_schema(&format!("mcp__{inp}"))
    }

    pub fn tool_standalone_output_schema(&self, tool: &str) -> Option<Value> {
        let (_, out) = self.tool_input_output_defs(tool)?;
        self.standalone_def_schema(&format!("mcp__{out}"))
    }
}

fn collect_errors(v: &Validator, instance: &Value) -> Vec<String> {
    let mut errs: Vec<String> = v.iter_errors(instance).map(|e| {
        let path = e.instance_path().to_string();
        let kind = format!("{:?}", e.kind());
        let kind_trunc: String = kind.chars().take(120).collect();
        format!("{path}: {kind_trunc}")
    }).collect();
    errs.sort();
    errs
}

fn build_validator(doc: &Value) -> Result<Validator, CoreError> {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(doc)
        .map_err(|e| CoreError::Schema(format!("schema compile error: {e}")))
}

#[cfg(test)]
mod utf8_error_collect_tests {
    #[test]
    fn long_cjk_validation_error_debug_does_not_panic_on_byte_120() {
        let mut row: serde_json::Value = serde_json::from_str(
            r#"{"record_type":"branch","record_version":1,"branch_id":"00000000-0000-0000-0000-000000000001","space_id":"00000000-0000-0000-0000-000000000002","name":"测试","parent_branch_id":null,"fork_parent_local_seq":null,"head_local_seq":1,"head_commit_id":"00000000-0000-0000-0000-000000000003","status":"非法状态枚举值-前后有较长中文上下文用来触发错误信息超过一百二十字节边界"}"#,
        ).unwrap();
        row["name"] = serde_json::Value::String("前".repeat(200));
        let errs = super::SchemaRegistry::global().validate_record_by_type(&row).unwrap();
        assert!(!errs.is_empty(), "invalid Chinese enum/string must produce schema errors without UTF-8 slicing panic");
    }
}

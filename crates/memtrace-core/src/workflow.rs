use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value;

use crate::error::{CoreError, DomainIssue};
use crate::types::BindingStatus;

pub fn ast_depth(n: &Value) -> usize {
    if !n.is_object() {
        return 0;
    }
    let mut best = 1usize;
    for k in ["left", "right", "arg"] {
        if let Some(child) = n.get(k) {
            best = best.max(1 + ast_depth(child));
        }
    }
    if let Some(args) = n.get("args").and_then(Value::as_array) {
        for a in args {
            best = best.max(1 + ast_depth(a));
        }
    }
    best
}

pub fn ast_nodes(n: &Value) -> usize {
    if !n.is_object() {
        return 0;
    }
    let mut c = 1usize;
    for k in ["left", "right", "arg"] {
        if let Some(child) = n.get(k) {
            c += ast_nodes(child);
        }
    }
    if let Some(args) = n.get("args").and_then(Value::as_array) {
        for a in args {
            c += ast_nodes(a);
        }
    }
    c
}

pub fn ast_within_budget(n: &Value) -> bool {
    ast_depth(n) <= 16 && ast_nodes(n) <= 500
}

fn json_scalar_eq(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if a.is_number() && b.is_number() => (x - y).abs() < 1e-12,
        _ => a == b,
    }
}

pub fn eval_ast(ast: &Value, vars: &Value, budget: &mut usize) -> Result<Value, CoreError> {
    if *budget == 0 {
        return Err(CoreError::InvalidInput("AST evaluation budget exceeded".into()));
    }
    *budget -= 1;
    let op = ast
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::InvalidInput("AST node missing op".into()))?;
    match op {
        "lit" => Ok(ast.get("value").cloned().unwrap_or(Value::Null)),
        "var" => {
            let path = ast
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidInput("var node missing path".into()))?;
            let mut cur = vars;
            for seg in path.split('.') {
                cur = cur.get(seg).unwrap_or(&Value::Null);
            }
            Ok(cur.clone())
        }
        "eq" | "neq" | "lt" | "lte" | "gt" | "gte" => {
            let l = eval_ast(&ast["left"], vars, budget)?;
            let r = eval_ast(&ast["right"], vars, budget)?;
            let out = match op {
                "eq" => json_scalar_eq(&l, &r),
                "neq" => !json_scalar_eq(&l, &r),
                "lt" | "lte" | "gt" | "gte" => {
                    let ord = if let (Some(x), Some(y)) = (l.as_f64(), r.as_f64()) {
                        x.partial_cmp(&y)
                    } else if let (Some(x), Some(y)) = (l.as_str(), r.as_str()) {
                        Some(x.cmp(y))
                    } else {
                        None
                    };
                    matches!(
                        (op, ord),
                        ("lt", Some(std::cmp::Ordering::Less))
                            | ("lte", Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal))
                            | ("gt", Some(std::cmp::Ordering::Greater))
                            | ("gte", Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal))
                    )
                }
                _ => false,
            };
            Ok(Value::Bool(out))
        }
        "in" => {
            let l = eval_ast(&ast["left"], vars, budget)?;
            let values = ast.get("values").and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(Value::Bool(values.iter().any(|v| json_scalar_eq(&l, v))))
        }
        "not" => {
            let a = eval_ast(&ast["arg"], vars, budget)?;
            let b = a.as_bool().ok_or_else(|| CoreError::InvalidInput("not expects boolean".into()))?;
            Ok(Value::Bool(!b))
        }
        "all" | "any" => {
            let args = ast.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut vals = Vec::with_capacity(args.len());
            for item in &args {
                let v = eval_ast(item, vars, budget)?;
                vals.push(v.as_bool().ok_or_else(|| CoreError::InvalidInput("all/any expects booleans".into()))?);
            }
            if op == "all" {
                Ok(Value::Bool(vals.iter().all(|b| *b)))
            } else {
                Ok(Value::Bool(vals.iter().any(|b| *b)))
            }
        }
        _ => Err(CoreError::InvalidInput(format!("unsupported AST op '{op}'"))),
    }
}

struct Tarjan<'a> {
    index: usize,
    indices: HashMap<&'a str, usize>,
    low: HashMap<&'a str, usize>,
    stack: Vec<&'a str>,
    onstack: HashSet<&'a str>,
    sccs: Vec<Vec<&'a str>>,
}

impl<'a> Tarjan<'a> {
    fn new() -> Self {
        Self { index: 0, indices: HashMap::new(), low: HashMap::new(), stack: Vec::new(), onstack: HashSet::new(), sccs: Vec::new() }
    }

    fn strongconnect(&mut self, v: &'a str, adj: &HashMap<&'a str, Vec<&'a str>>) {
        self.indices.insert(v, self.index);
        self.low.insert(v, self.index);
        self.index += 1;
        self.stack.push(v);
        self.onstack.insert(v);
        if let Some(neighbors) = adj.get(v) {
            for &w in neighbors {
                if !self.indices.contains_key(w) {
                    self.strongconnect(w, adj);
                    let lw = self.low[w];
                    let lv = self.low[v];
                    self.low.insert(v, lv.min(lw));
                } else if self.onstack.contains(w) {
                    let lw = self.indices[w];
                    let lv = self.low[v];
                    self.low.insert(v, lv.min(lw));
                }
            }
        }
        if self.low[v] == self.indices[v] {
            let mut comp = Vec::new();
            while let Some(w) = self.stack.pop() {
                self.onstack.remove(w);
                comp.push(w);
                if w == v {
                    break;
                }
            }
            self.sccs.push(comp);
        }
    }
}

pub fn validate_workflow_codes(wf: &Value) -> Vec<String> {
    let mut codes = BTreeSet::new();
    let empty = Vec::new();
    let steps = wf.get("steps").and_then(Value::as_array).unwrap_or(&empty);
    let mut smap: HashMap<&str, &Value> = HashMap::new();
    let mut step_keys: Vec<&str> = Vec::new();

    for s in steps {
        if let Some(sid) = s.get("step_id").and_then(Value::as_str) {
            if smap.contains_key(sid) {
                codes.insert("MT-WF-REF-001");
            }
            smap.insert(sid, s);
            step_keys.push(sid);
        }
    }
    let entry = wf.get("entry_step").and_then(Value::as_str).unwrap_or("");
    if !smap.contains_key(entry) {
        codes.insert("MT-WF-REF-001");
    }

    let cap_empty = Vec::new();
    let caps: HashSet<&str> = wf
        .get("required_capabilities")
        .and_then(Value::as_array)
        .unwrap_or(&cap_empty)
        .iter()
        .filter_map(|c| c.get("capability").and_then(Value::as_str))
        .collect();

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for s in steps {
        let stype = s.get("type").and_then(Value::as_str).unwrap_or("");
        let sid = s.get("step_id").and_then(Value::as_str).unwrap_or("");
        let mut targets: Vec<&str> = Vec::new();
        match stype {
            "tool_call" | "human_approval" => {
                if stype == "tool_call" {
                    let cap = s.get("capability").and_then(Value::as_str).unwrap_or("");
                    if !caps.contains(cap) {
                        codes.insert("MT-WF-CAP-001");
                    }
                }
                if let Some(next) = s.get("next").and_then(Value::as_array) {
                    for n in next {
                        if let Some(ns) = n.as_str() {
                            targets.push(ns);
                        }
                    }
                }
            }
            "verify" => {
                if let Some(next) = s.get("next").and_then(Value::as_array) {
                    for n in next {
                        if let Some(ns) = n.as_str() {
                            targets.push(ns);
                        }
                    }
                }
            }
            "branch" => {
                if let Some(t) = s.get("on_true").and_then(Value::as_str) {
                    targets.push(t);
                }
                if let Some(f) = s.get("on_false").and_then(Value::as_str) {
                    targets.push(f);
                }
            }
            "bounded_loop" => {
                let max_it = s.get("max_iterations").and_then(Value::as_i64).unwrap_or(0);
                if !(1..=20).contains(&max_it) {
                    codes.insert("MT-WF-LOOP-001");
                }
                if let Some(t) = s.get("body_start").and_then(Value::as_str) {
                    targets.push(t);
                }
                if let Some(t) = s.get("loop_exit").and_then(Value::as_str) {
                    targets.push(t);
                }
            }
            _ => {}
        }
        for t in &targets {
            if !smap.contains_key(t) {
                codes.insert("MT-WF-REF-001");
            }
        }
        adj.insert(sid, targets.into_iter().filter(|t| smap.contains_key(t)).collect());
    }

    let pre_post: Vec<&Value> = wf
        .get("preconditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(wf.get("postconditions").and_then(Value::as_array).into_iter().flatten())
        .collect();
    for a in pre_post {
        if !ast_within_budget(a) {
            codes.insert("MT-AST-LIMIT-001");
        }
    }
    for s in steps {
        let a = match s.get("condition") {
            Some(val) => Some(val),
            None => s.get("assertion"),
        };
        if let Some(ast) = a.filter(|x| !x.is_null()) {
            if !ast_within_budget(ast) {
                codes.insert("MT-AST-LIMIT-001");
            }
        }
    }

    let mut tarjan = Tarjan::new();
    for &sid in &step_keys {
        if !tarjan.indices.contains_key(sid) {
            tarjan.strongconnect(sid, &adj);
        }
    }
    for comp in &tarjan.sccs {
        let has_cycle = comp.len() > 1 || adj.get(comp[0]).map(|es| es.contains(&comp[0])).unwrap_or(false);
        if has_cycle {
            let has_loop = comp.iter().any(|x| {
                smap.get(x).and_then(|s| s.get("type")).and_then(Value::as_str) == Some("bounded_loop")
            });
            if !has_loop {
                codes.insert("MT-WF-CYCLE-001");
            }
        }
    }

    let mut reached: HashSet<&str> = HashSet::new();
    let mut q: Vec<&str> = Vec::new();
    if smap.contains_key(entry) {
        q.push(entry);
    }
    while let Some(cur) = q.pop() {
        if reached.contains(cur) {
            continue;
        }
        reached.insert(cur);
        if let Some(es) = adj.get(cur) {
            for &e in es {
                if !reached.contains(e) {
                    q.push(e);
                }
            }
        }
    }
    let has_end = reached.iter().any(|r| {
        smap.get(r).and_then(|s| s.get("type")).and_then(Value::as_str) == Some("end")
    });
    if !has_end {
        codes.insert("MT-WF-END-001");
    }

    codes.into_iter().map(str::to_string).collect()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolInfo {
    pub name: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub operation: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StepBinding {
    pub step_id: String,
    pub capability: String,
    pub bound_tool: Option<String>,
    pub enabled: bool,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct WorkflowBindingSummary {
    pub status: BindingStatus,
    pub mapped_tools: Vec<(String, String)>,
    pub missing_capabilities: Vec<String>,
    pub notes: Vec<String>,
    pub steps: Vec<StepBinding>,
}

pub fn check_workflow_binding(
    wf: &Value,
    tool_manifest: Option<&[ToolInfo]>,
    required_scopes_missing: bool,
) -> WorkflowBindingSummary {
    let empty_steps = Vec::new();
    let steps_arr = wf.get("steps").and_then(Value::as_array).unwrap_or(&empty_steps);

    let Some(tools) = tool_manifest else {
        return WorkflowBindingSummary {
            status: BindingStatus::Unverified,
            mapped_tools: Vec::new(),
            missing_capabilities: Vec::new(),
            notes: vec!["tool_manifest not provided; tool-dependent steps disabled until verified".into()],
            steps: steps_arr
                .iter()
                .filter(|s| s.get("type").and_then(Value::as_str) == Some("tool_call"))
                .filter_map(|s| {
                    Some(StepBinding {
                        step_id: s.get("step_id")?.as_str()?.to_string(),
                        capability: s.get("capability")?.as_str()?.to_string(),
                        bound_tool: None,
                        enabled: false,
                        note: "unverified: tool_manifest missing".into(),
                    })
                })
                .collect(),
        };
    };

    let mut mapped = BTreeMap::new();
    let mut missing = BTreeSet::new();
    let mut notes = Vec::new();
    let mut step_bindings = Vec::new();

    for s in steps_arr {
        if s.get("type").and_then(Value::as_str) != Some("tool_call") {
            continue;
        }
        let sid = s.get("step_id").and_then(Value::as_str).unwrap_or("").to_string();
        let cap = s.get("capability").and_then(Value::as_str).unwrap_or("").to_string();
        let explicit_binding = s.get("tool_binding").and_then(Value::as_str).filter(|b| !b.is_empty());

        let candidate: Option<&ToolInfo> = if let Some(bname) = explicit_binding {
            tools.iter().find(|t| t.name == bname)
        } else {
            tools.iter().find(|t| t.capabilities.iter().any(|c| c == &cap)).or_else(|| tools.iter().find(|t| t.name == cap))
        };

        match candidate {
            Some(tool) => {
                let cap_declared = tool.capabilities.iter().any(|c| c == &cap) || explicit_binding.is_some() || tool.name == cap;
                if !cap_declared {
                    missing.insert(cap.clone());
                    step_bindings.push(StepBinding {
                        step_id: sid,
                        capability: cap,
                        bound_tool: Some(tool.name.clone()),
                        enabled: false,
                        note: "tool does not declare required capability".into(),
                    });
                    continue;
                }
                if required_scopes_missing && tool.operation.as_deref() != Some("read") {
                    notes.push(format!("step {sid}: caller lacks memory:policy or required write scope"));
                    step_bindings.push(StepBinding {
                        step_id: sid,
                        capability: cap,
                        bound_tool: Some(tool.name.clone()),
                        enabled: false,
                        note: "disabled: scope insufficient for state-changing step".into(),
                    });
                    continue;
                }
                mapped.entry(cap.clone()).or_insert_with(|| tool.name.clone());
                step_bindings.push(StepBinding {
                    step_id: sid,
                    capability: cap,
                    bound_tool: Some(tool.name.clone()),
                    enabled: true,
                    note: "bound".into(),
                });
            }
            None => {
                missing.insert(cap.clone());
                step_bindings.push(StepBinding {
                    step_id: sid,
                    capability: cap,
                    bound_tool: None,
                    enabled: false,
                    note: if explicit_binding.is_some() { "explicit tool_binding not found in tool_manifest".into() } else { "no matching tool in tool_manifest".into() },
                });
            }
        }
    }

    let status = if missing.is_empty() {
        BindingStatus::Compatible
    } else if mapped.is_empty() {
        BindingStatus::Incompatible
    } else {
        BindingStatus::NeedsBinding
    };

    WorkflowBindingSummary {
        status,
        mapped_tools: mapped.into_iter().collect(),
        missing_capabilities: missing.into_iter().collect(),
        notes,
        steps: step_bindings,
    }
}

pub fn issues_from_codes(codes: &[String], path: &str) -> Vec<DomainIssue> {
    codes.iter().map(|c| DomainIssue::new(c, path, format!("domain rule {c} violated"))).collect()
}

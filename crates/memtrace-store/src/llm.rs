use std::pin::Pin;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::error::{StoreError, SResult};

pub trait LlmExtractor: Send + Sync {
    fn model_snapshot(&self) -> String;
    fn extract<'a>(&'a self, text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>>;
}

static RESIDENCE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(住在|居住在|现居|搬到|搬到了|迁至|lives in|moved to)\s*([\p{Han}A-Za-z]{2,20})").expect("static regex"));
static EDITOR_INTENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(编辑器|editor)").expect("static regex"));
static EDITOR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)(VS Code|Cursor|Neovim|Vim|Emacs|IntelliJ|WebStorm|Zed)").expect("static regex"));
static ALLERGY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"对([\p{Han}A-Za-z]{1,16})过敏").expect("static regex"));

pub fn canonical_editor(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "vs code" | "visual studio code" => "VS Code".into(),
        "cursor" => "Cursor".into(),
        "neovim" => "Neovim".into(),
        "vim" => "Vim".into(),
        "emacs" => "Emacs".into(),
        "intellij" => "IntelliJ".into(),
        "webstorm" => "WebStorm".into(),
        "zed" => "Zed".into(),
        other => other.to_string(),
    }
}

/// Deterministic offline fallback extractor for development, tests and
/// data-residency spaces. Quotes are exact byte slices of the cleaned input text.
pub struct OfflineHeuristicExtractor;

impl OfflineHeuristicExtractor {
    pub fn extract_sync(&self, text: &str) -> Vec<Value> {
        let mut out = Vec::new();
        let clean = memtrace_core::policy::sanitize_text(text);
        let scope_env = if clean.contains("工作") || clean.to_lowercase().contains("work") {
            Some("work")
        } else if clean.contains("个人") || clean.to_lowercase().contains("personal") {
            Some("personal")
        } else {
            None
        };
        let modality = if clean.contains("计划") || clean.contains("打算") || clean.to_lowercase().contains("plan to") { "planned" } else { "actual" };
        let polarity = if clean.contains("不住") || clean.contains("不再") { "negative" } else { "positive" };

        for caps in RESIDENCE_RE.captures_iter(&clean) {
            if let Some(m) = caps.get(2) {
                let full = caps.get(0).expect("group 0 exists");
                out.push(json!({
                    "predicate_id": "lives_in",
                    "object_text": m.as_str(),
                    "quote": full.as_str(),
                    "span_start": full.start(),
                    "span_end": full.end(),
                    "modality": modality,
                    "polarity": polarity,
                    "scope": {},
                    "confidence": 0.8
                }));
            }
        }

        if EDITOR_INTENT_RE.is_match(&clean) {
            if let Some(m) = EDITOR_RE.find(&clean) {
                let mut scope = serde_json::Map::new();
                if let Some(env) = scope_env {
                    scope.insert("environment".into(), Value::String(env.to_string()));
                }
                out.push(json!({
                    "predicate_id": "preferred_editor",
                    "object_text": canonical_editor(m.as_str()),
                    "quote": m.as_str(),
                    "span_start": m.start(),
                    "span_end": m.end(),
                    "modality": modality,
                    "polarity": polarity,
                    "scope": Value::Object(scope),
                    "confidence": 0.75
                }));
            }
        }

        for caps in ALLERGY_RE.captures_iter(&clean) {
            if let (Some(m), Some(full)) = (caps.get(1), caps.get(0)) {
                out.push(json!({
                    "predicate_id": "allergic_to",
                    "object_value": m.as_str(),
                    "quote": full.as_str(),
                    "span_start": full.start(),
                    "span_end": full.end(),
                    "modality": modality,
                    "polarity": "positive",
                    "scope": {},
                    "confidence": 0.85
                }));
            }
        }
        out
    }
}

impl LlmExtractor for OfflineHeuristicExtractor {
    fn model_snapshot(&self) -> String {
        "offline-heuristic-v1".into()
    }

    fn extract<'a>(&'a self, text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.extract_sync(text)) })
    }
}

pub struct OpenAiCompatibleExtractor {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    model: String,
}

impl OpenAiCompatibleExtractor {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>, model: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            model: model.into(),
        }
    }
}

fn salvage_complete_fact_objects(s: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut in_str = false;
    let mut escape = false;
    let mut depth: i32 = 0;
    let mut start_idx: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    start_idx = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                let closed_start = if depth == 0 { start_idx.take() } else { None };
                if let Some(v) = closed_start.and_then(|st| serde_json::from_str::<Value>(&s[st..=idx]).ok()).filter(|v| v.is_object()) {
                    out.push(v);
                }
            }
            _ => {}
        }
    }
    out
}

pub fn parse_facts_from_llm_content(content: &str) -> SResult<Vec<Value>> {
    let s = content.trim();
    let direct = serde_json::from_str::<Value>(s).ok();
    let parsed = if let Some(v) = direct {
        Some(v)
    } else {
        match (s.find('{'), s.rfind('}')) {
            (Some(start), Some(end)) if end > start => serde_json::from_str::<Value>(&s[start..=end]).ok(),
            _ => None,
        }
        .or_else(|| {
            match (s.find('['), s.rfind(']')) {
                (Some(start), Some(end)) if end > start => serde_json::from_str::<Value>(&s[start..=end]).ok(),
                _ => None,
            }
        })
    };
    if let Some(v) = parsed {
        if let Some(arr) = v.as_array() {
            return Ok(arr.clone());
        }
        if let Some(arr) = v.get("facts").and_then(Value::as_array) {
            return Ok(arr.clone());
        }
        if v.is_object() && v.get("predicate_id").is_some() {
            return Ok(vec![v.clone()]);
        }
        if v.is_object() {
            return Ok(Vec::new());
        }
    }
    let scope = s.find("\"facts\"").map(|i| &s[i..]).unwrap_or(s);
    let salvaged = salvage_complete_fact_objects(scope);
    if !salvaged.is_empty() {
        return Ok(salvaged);
    }
    Err(StoreError::business("MTX-LLM-JSON", "LLM response did not contain valid JSON facts payload"))
}

impl LlmExtractor for OpenAiCompatibleExtractor {
    fn model_snapshot(&self) -> String {
        format!("openai:{}-prompt-v3", self.model)
    }

    fn extract<'a>(&'a self, text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move {
            let prompt = format!(
                "You extract durable long-term memory facts from Chinese or English text.\n\
                 Return ONLY a JSON object {{\"facts\":[...]}} with 0 to 10 atomic facts. Each fact object has:\n\
                 - \"predicate_id\": lowercase snake_case identifier matching ^[a-z][a-z0-9_]{{1,63}}$. Prefer these canonical predicates when applicable: lives_in_city, works_at, job_title, preferred_editor, uses_language, likes, dislikes, allergic_to, nickname, lives_in; otherwise a concise English noun-phrase snake_case predicate (e.g. release_window, favorite_food, preferred_language, planned_exercise).\n\
                 - \"object_text\": concise string value of the fact (e.g. city name \"合肥\", product, version, activity). Use \"object_value\" instead only for numeric/boolean values. Optional \"subject_text\": entity name of an explicitly named third-party subject (e.g. \"系统B\", \"Alice\") when the fact is about that entity rather than the speaker; omit when subject is the speaker or unspecified.\n\
                 - \"quote\": exact contiguous substring copied verbatim from the input supporting this fact (never invent or translate the quote).\n\
                 - \"scope\": object (use {{\"environment\":\"work\"}} or {{\"environment\":\"personal\"}} only when context clearly states environment).\n\
                 - \"modality\": \"actual\" | \"planned\" | \"hypothetical\" | \"reported\" (plans use \"planned\", rumors/hearsay use \"reported\").\n\
                 - \"polarity\": \"positive\" | \"negative\" (negated facts like \"no longer uses\" or \"not allergic\" use \"negative\").\n\
                 - \"confidence\": number 0.5..0.95.\n\
                 - Optional \"valid_from\" / \"valid_to\" RFC3339 strings only if an explicit date/time is stated in the text.\n\
                 Rules: For \"moved to X\" emit ONLY the current city once (do NOT also emit the old city as positive lives_in). For \"like drinking / allergic to / fear / hobby\", map to canonical likes/allergic_to/dislikes where natural and put the noun in object_text (e.g. running/exercise value). Keep at most 8 concise facts, close all JSON brackets promptly.\n\
                 Do NOT extract secrets/passwords/API keys, one-off tool commands, greetings, weather small talk, stickers/wallpapers, or ephemeral chit-chat. Never put non-snake_case text in predicate_id.\n\
                 Input text:\n{text}"
            );
            let mut req = self.client.post(format!("{}/chat/completions", self.base_url)).json(&json!({
                "model": self.model,
                "messages": [{"role": "user", "content": prompt}],
                "response_format": {"type": "json_object"},
                "temperature": 0,
                "frequency_penalty": 0.2,
                "presence_penalty": 0.1,
                "max_tokens": 1024,
                "stream": false
            }));
            if let Some(k) = &self.api_key {
                req = req.bearer_auth(k);
            }
            let resp = req.send().await.map_err(|e| StoreError::business("MTX-LLM-UPSTREAM", e.to_string()))?;
            if !resp.status().is_success() {
                return Err(StoreError::business("MTX-LLM-UPSTREAM", format!("LLM HTTP {}", resp.status())));
            }
            let body: Value = resp.json().await.map_err(|e| StoreError::business("MTX-LLM-UPSTREAM", e.to_string()))?;
            let content = body
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .ok_or_else(|| StoreError::business("MTX-LLM-UPSTREAM", "missing chat content"))?;
            parse_facts_from_llm_content(content)
        })
    }
}

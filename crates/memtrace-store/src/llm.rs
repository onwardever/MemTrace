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
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            model: model.into(),
        }
    }
}

impl LlmExtractor for OpenAiCompatibleExtractor {
    fn model_snapshot(&self) -> String {
        format!("openai:{}", self.model)
    }

    fn extract<'a>(&'a self, text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move {
            let prompt = format!(
                "Extract durable semantic facts from the memory text. Return JSON {{\"facts\":[{{\"predicate_id\":\"lives_in|preferred_editor|works_at|likes|...\",\"object_text\":\"...\",\"object_value\":...,\"quote\":\"exact contiguous substring copied verbatim from input\",\"scope\":{{}},\"modality\":\"actual|planned|hypothetical|reported\",\"polarity\":\"positive|negative\",\"confidence\":0.8}}]}}. Never invent quotes. Input:\n{text}"
            );
            let mut req = self.client.post(format!("{}/chat/completions", self.base_url)).json(&json!({
                "model": self.model,
                "messages": [{"role": "user", "content": prompt}],
                "response_format": {"type": "json_object"},
                "temperature": 0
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
            let parsed: Value = serde_json::from_str(content).map_err(|e| StoreError::business("MTX-LLM-JSON", e.to_string()))?;
            Ok(parsed.get("facts").and_then(Value::as_array).cloned().unwrap_or_default())
        })
    }
}

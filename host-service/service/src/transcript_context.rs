//! 從對話紀錄的回覆算 context 用量(raychiutw/purrdr.host#143,ADR-0023),不依賴 status line。

use serde_json::{Map, Value};

use crate::model_catalog;
use crate::protocol::TranscriptContext;

/// 能算 context 的 Agent 種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextDialect {
    Claude,
    Codex,
    Antigravity,
}

impl ContextDialect {
    /// herdr 的 agent 名稱;不支援的回 `None`。
    pub fn of_agent(agent: &str) -> Option<ContextDialect> {
        match agent {
            "claude" => Some(ContextDialect::Claude),
            "codex" => Some(ContextDialect::Codex),
            "agy" => Some(ContextDialect::Antigravity),
            _ => None,
        }
    }

    /// 這些行裡最後一則帶 token 數的回覆的 context;沒有時回 `None`。
    pub fn latest<'a>(self, lines: impl IntoIterator<Item = &'a str>) -> Option<TranscriptContext> {
        lines.into_iter().filter_map(|line| self.context(line)).last()
    }

    fn context(self, line: &str) -> Option<TranscriptContext> {
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            return None;
        };
        match self {
            ContextDialect::Claude => claude(&object),
            ContextDialect::Codex => codex(&object),
            ContextDialect::Antigravity => antigravity(&object),
        }
    }
}

fn claude(object: &Map<String, Value>) -> Option<TranscriptContext> {
    let is_reply = object.get("type").and_then(Value::as_str) == Some("assistant")
        && object.get("isSidechain").and_then(Value::as_bool) != Some(true)
        && object.get("isApiErrorMessage").and_then(Value::as_bool) != Some(true);
    if !is_reply {
        return None;
    }
    let message = object.get("message")?;
    let model = message.get("model").and_then(Value::as_str);
    if model == Some("<synthetic>") {
        return None;
    }
    let tokens = summed(
        message.get("usage")?.as_object()?,
        &["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"],
    )?;
    Some(with_catalog_limit(tokens, model))
}

fn codex(object: &Map<String, Value>) -> Option<TranscriptContext> {
    let payload = object.get("payload")?;
    if object.get("type").and_then(Value::as_str) != Some("event_msg") || payload.get("type").and_then(Value::as_str) != Some("token_count") {
        return None;
    }
    let info = payload.get("info")?;
    let tokens = info.get("last_token_usage")?.get("total_tokens")?.as_i64().filter(|tokens| *tokens >= 0)?;
    let limit = info.get("model_context_window").and_then(Value::as_i64).filter(|limit| *limit > 0);
    Some(TranscriptContext { tokens, limit })
}

fn antigravity(object: &Map<String, Value>) -> Option<TranscriptContext> {
    if object.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
        return None;
    }
    let tokens = summed(object, &["input_tokens", "cache_read_tokens", "output_tokens"]).filter(|tokens| *tokens > 0)?;
    Some(with_catalog_limit(tokens, object.get("model").and_then(Value::as_str)))
}

/// 欄位的和;一個數字都沒有時是 `None`(不是 0)。
fn summed(counts: &Map<String, Value>, fields: &[&str]) -> Option<i64> {
    let present: Vec<i64> = fields
        .iter()
        .filter_map(|field| counts.get(*field)?.as_i64())
        .filter(|count| *count >= 0)
        .collect();
    (!present.is_empty()).then(|| present.iter().sum())
}

fn with_catalog_limit(tokens: i64, model: Option<&str>) -> TranscriptContext {
    TranscriptContext {
        tokens,
        limit: model.and_then(|model| model_catalog::limit(model, tokens)),
    }
}

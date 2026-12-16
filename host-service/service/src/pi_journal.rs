//! Pi 與 OMP 共用的 session journal 逐行解析成訊息(行為規格 §4.5,raychiutw/purrdr.host#137)。
//!
//! 規則與 app 的 `PiJournalParser` 相同，兩端共用 `protocol/agent-transcript-cases.json`。依檔案順序讀，不重建分支。
//! 認不得的內容區塊保留原文(`Unrecognized`,只適用主機服務，purrdr.ios#ADR-0018)。

use serde_json::{Map, Value};

use crate::claude_transcript::{Role, TranscriptMessage, TranscriptPart, file_path, input_preview, is_blank, tool_result_excerpt, unrecognized};
use crate::transcript_json::{date_from_unix_milliseconds, normalized_date, object_array, stable_id, string};

/// 解析一行。看不懂的行回空陣列。
pub fn messages(line: &str) -> Vec<TranscriptMessage> {
    let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(kind) = string(&entry, "type") else {
        return Vec::new();
    };
    let id = string(&entry, "id")
        .filter(|id| !id.is_empty())
        .map_or_else(|| stable_id(line), |id| format!("omp:{id}"));
    let entry_date = string(&entry, "timestamp").and_then(normalized_date);
    let message = |role, date, parts| {
        vec![TranscriptMessage {
            id: id.clone(),
            role,
            date,
            is_sidechain: false,
            parts,
        }]
    };
    let note = |text: String| message(Role::System, entry_date.clone(), vec![TranscriptPart::Note { text }]);
    match kind {
        "message" => {
            let Some(body) = entry.get("message").and_then(Value::as_object) else {
                return Vec::new();
            };
            let date = body
                .get("timestamp")
                .and_then(Value::as_f64)
                .and_then(date_from_unix_milliseconds)
                .or_else(|| entry_date.clone());
            let (role, parts) = match string(body, "role") {
                Some("user") => (Role::User, user_parts(body.get("content"))),
                Some("assistant") => (Role::Assistant, assistant_parts(body.get("content"))),
                Some("toolResult") => {
                    let result = TranscriptPart::ToolResult {
                        call_id: string(body, "toolCallId").map(str::to_owned),
                        text: tool_result_excerpt(&texts(body.get("content")).join("\n")),
                        is_error: body.get("isError").and_then(Value::as_bool).unwrap_or(false),
                        answers: None,
                        outcome: None,
                        delegation: None,
                    };
                    (Role::User, std::iter::once(result).chain(unknown_blocks(body.get("content"))).collect())
                }
                // system(prompt 與工具宣告)、bashExecution、custom…:不顯示。
                _ => return Vec::new(),
            };
            if parts.is_empty() { Vec::new() } else { message(role, date, parts) }
        }
        "branch_summary" => match string(&entry, "summary").filter(|summary| !is_blank(summary)) {
            Some(summary) => note(format!("Branch summary: {}", summary.trim())),
            None => Vec::new(),
        },
        "compaction" => note("Context compacted".to_owned()),
        "reset_boundary" => note("Context reset".to_owned()),
        _ => Vec::new(),
    }
}

fn user_parts(content: Option<&Value>) -> Vec<TranscriptPart> {
    if let Some(Value::String(text)) = content {
        let trimmed = text.trim();
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptPart::Text { text: trimmed.to_owned() }]
        };
    }
    let blocks = object_array(content);
    let mut parts = Vec::new();
    let text = block_texts(&blocks).join("\n");
    let text = text.trim();
    if !text.is_empty() {
        parts.push(TranscriptPart::Text { text: text.to_owned() });
    }
    parts.extend(unknown_blocks(content));
    let images = blocks.iter().filter(|block| string(block, "type") == Some("image")).count();
    if images > 0 {
        parts.push(TranscriptPart::Images { count: images });
    }
    parts
}

fn assistant_parts(content: Option<&Value>) -> Vec<TranscriptPart> {
    if let Some(Value::String(text)) = content {
        return if is_blank(text) {
            Vec::new()
        } else {
            vec![TranscriptPart::Text { text: text.clone() }]
        };
    }
    let mut parts = Vec::new();
    let mut images = 0;
    for block in object_array(content) {
        match string(block, "type") {
            Some("text") => {
                if let Some(text) = string(block, "text").filter(|text| !is_blank(text)) {
                    parts.push(TranscriptPart::Text { text: text.to_owned() });
                }
            }
            Some("thinking") => {
                let is_redacted = block.get("redacted") == Some(&Value::Bool(true));
                if let Some(text) = string(block, "thinking").filter(|text| !is_redacted && !is_blank(text)) {
                    parts.push(TranscriptPart::Thinking { text: text.to_owned() });
                }
            }
            Some("toolCall") => {
                let empty = Map::new();
                let input = block.get("arguments").and_then(Value::as_object).unwrap_or(&empty);
                parts.push(TranscriptPart::ToolCall {
                    id: string(block, "id").map(str::to_owned),
                    name: string(block, "name").unwrap_or_default().to_owned(),
                    input: input_preview(input),
                    path: file_path(input),
                });
            }
            Some("image") => images += 1,
            Some("redactedThinking") => {}
            _ => parts.push(unrecognized(block)),
        }
    }
    if images > 0 {
        parts.push(TranscriptPart::Images { count: images });
    }
    parts
}

/// 使用者訊息與工具結果中不是文字或圖片的區塊，保留原文。
fn unknown_blocks(content: Option<&Value>) -> impl Iterator<Item = TranscriptPart> {
    object_array(content)
        .into_iter()
        .filter(|block| !matches!(string(block, "type"), Some("text" | "image")))
        .map(unrecognized)
}

fn texts(content: Option<&Value>) -> Vec<&str> {
    if let Some(Value::String(text)) = content {
        return vec![text];
    }
    block_texts(&object_array(content))
}

fn block_texts<'a>(blocks: &[&'a Map<String, Value>]) -> Vec<&'a str> {
    blocks
        .iter()
        .filter(|block| string(block, "type") == Some("text"))
        .filter_map(|block| string(block, "text"))
        .collect()
}

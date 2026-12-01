//! Grok 對話紀錄(ACP `session/update` 通知的 JSONL)逐行解析成訊息(行為規格 §4.3,raychiutw/purrdr.host#137)。
//!
//! 規則與 app 的 `GrokTranscriptParser` 相同，兩端共用 `protocol/agent-transcript-cases.json`。

use serde_json::{Map, Value};

use crate::claude_transcript::{
    Role, TOOL_RESULT_LIMIT, TranscriptMessage, TranscriptPart, date_from_unix_milliseconds, file_path, input_preview, is_blank, object_array, stable_id,
    string, truncated,
};

/// 解析一行。看不懂的行回空陣列。
pub fn messages(line: &str) -> Vec<TranscriptMessage> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    if !matches!(string(&object, "method"), Some("session/update" | "_x.ai/session/update")) {
        return Vec::new();
    }
    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(update) = params.get("update").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(kind) = string(update, "sessionUpdate") else {
        return Vec::new();
    };
    let meta = params.get("_meta").and_then(Value::as_object);
    let id = meta
        .and_then(|meta| string(meta, "eventId"))
        .filter(|event| !event.is_empty())
        .map_or_else(|| stable_id(line), |event| format!("acp:{event}"));
    let date = meta
        .and_then(|meta| meta.get("agentTimestampMs"))
        .and_then(Value::as_f64)
        .and_then(date_from_unix_milliseconds)
        .or_else(|| {
            object
                .get("timestamp")
                .and_then(Value::as_f64)
                .and_then(|seconds| date_from_unix_milliseconds(seconds * 1_000.0))
        });
    let message = |role, parts: Vec<TranscriptPart>| {
        if parts.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptMessage {
                id: id.clone(),
                role,
                date: date.clone(),
                is_sidechain: false,
                parts,
            }]
        }
    };
    let update_meta = update.get("_meta").and_then(Value::as_object);
    match kind {
        "user_message_chunk" => {
            // Grok 自己寫的 prompt(記憶、提醒)不是使用者打的。
            let is_flagged = |key| update_meta.and_then(|meta| meta.get(key)) == Some(&Value::Bool(true));
            if is_flagged("syntheticPrompt") || is_flagged("hideFromScrollback") {
                return Vec::new();
            }
            message(Role::User, user_parts(update.get("content")))
        }
        "agent_message_chunk" => message(
            Role::Assistant,
            text(update.get("content"))
                .map(|text| TranscriptPart::Text { text: text.to_owned() })
                .into_iter()
                .collect(),
        ),
        "agent_thought_chunk" => message(
            Role::Assistant,
            text(update.get("content"))
                .map(|text| TranscriptPart::Thinking { text: text.to_owned() })
                .into_iter()
                .collect(),
        ),
        "tool_call" => {
            let tool_name = update_meta
                .and_then(|meta| meta.get("x.ai/tool"))
                .and_then(Value::as_object)
                .and_then(|tool| string(tool, "name"))
                .filter(|name| !name.is_empty());
            let name = tool_name.or_else(|| string(update, "title")).unwrap_or_default();
            let empty = Map::new();
            let input = update.get("rawInput").and_then(Value::as_object).unwrap_or(&empty);
            message(
                Role::Assistant,
                vec![TranscriptPart::ToolCall {
                    id: string(update, "toolCallId").map(str::to_owned),
                    name: name.to_owned(),
                    input: input_preview(input),
                    path: file_path(input),
                }],
            )
        }
        // 只有完成或失敗的那一筆是結果;之前的更新是進度。
        "tool_call_update" => {
            let status = string(update, "status");
            if !matches!(status, Some("completed" | "failed")) {
                return Vec::new();
            }
            message(
                Role::User,
                vec![TranscriptPart::ToolResult {
                    call_id: string(update, "toolCallId").map(str::to_owned),
                    text: truncated(&result_text(update.get("content")), TOOL_RESULT_LIMIT),
                    is_error: status == Some("failed"),
                }],
            )
        }
        _ => Vec::new(),
    }
}

/// content block 只有 `type:"text"` 帶文字;空白不算。
fn text(content: Option<&Value>) -> Option<&str> {
    let block = content?.as_object()?;
    if string(block, "type") != Some("text") {
        return None;
    }
    string(block, "text").filter(|text| !is_blank(text))
}

fn user_parts(content: Option<&Value>) -> Vec<TranscriptPart> {
    if content.and_then(Value::as_object).is_some_and(|block| string(block, "type") == Some("image")) {
        return vec![TranscriptPart::Images { count: 1 }];
    }
    text(content)
        .map(|text| TranscriptPart::Text { text: text.trim().to_owned() })
        .into_iter()
        .collect()
}

/// 每個 `{type:"content"}` 的文字;`{type:"diff", path}` 顯示「Edited <path>」。
fn result_text(content: Option<&Value>) -> String {
    object_array(content)
        .into_iter()
        .filter_map(|item| match string(item, "type") {
            Some("content") => text(item.get("content")).map(str::to_owned),
            Some("diff") => string(item, "path").map(|path| format!("Edited {path}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

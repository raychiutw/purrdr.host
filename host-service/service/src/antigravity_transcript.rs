//! Antigravity(`agy`)的 step JSONL 逐行解析成訊息(行為規格 §4.4,raychiutw/purrdr.host#137)。
//!
//! 規則與 app 的 `AntigravityTranscriptParser` 相同，兩端共用 `protocol/agent-transcript-cases.json`。
//! 認不得的 step 種類保留原文(`Unrecognized`,只適用主機服務，purrdr.ios#ADR-0018)。

use serde_json::{Map, Value};

use crate::claude_transcript::{Role, TranscriptMessage, TranscriptPart, file_path, input_preview, is_blank, tool_result_excerpt, unrecognized};
use crate::transcript_json::{normalized_date, object_array, string};

/// 解析一行。看不懂的行回空陣列。
pub fn messages(line: &str) -> Vec<TranscriptMessage> {
    let Ok(Value::Object(step)) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(index) = step.get("step_index").and_then(Value::as_i64) else {
        return Vec::new();
    };
    let (Some(kind), Some(source)) = (string(&step, "type"), string(&step, "source")) else {
        return Vec::new();
    };
    let created_at = string(&step, "created_at");
    let message = |role, parts| {
        vec![TranscriptMessage {
            id: format!("agy:{}:{index}", created_at.unwrap_or_default()),
            role,
            date: created_at.and_then(normalized_date),
            is_sidechain: false,
            parts,
        }]
    };
    match kind {
        // 只有 USER_EXPLICIT 是人打的;其他(設定變更等)不顯示。
        "USER_INPUT" => {
            if source != "USER_EXPLICIT" {
                return Vec::new();
            }
            match user_request(string(&step, "content").unwrap_or_default()) {
                Some(text) if !text.is_empty() => message(Role::User, vec![TranscriptPart::Text { text: text.to_owned() }]),
                _ => Vec::new(),
            }
        }
        "PLANNER_RESPONSE" => {
            let mut parts = Vec::new();
            if let Some(thinking) = string(&step, "thinking").filter(|text| !is_blank(text)) {
                parts.push(TranscriptPart::Thinking { text: thinking.to_owned() });
            }
            if let Some(text) = string(&step, "content").filter(|text| !is_blank(text)) {
                parts.push(TranscriptPart::Text { text: text.to_owned() });
            }
            for (position, call) in object_array(step.get("tool_calls")).into_iter().enumerate() {
                let input = arguments(call);
                parts.push(TranscriptPart::ToolCall {
                    id: Some(format!("agy-{index}:{position}")),
                    name: string(call, "name").unwrap_or_default().to_owned(),
                    input: input_preview(&input),
                    path: file_path(&input),
                });
            }
            if parts.is_empty() { Vec::new() } else { message(Role::Assistant, parts) }
        }
        // 輸出配給前一個 step 的第一個呼叫;ERROR 時真正的原因在 `error` 欄位。
        "GENERIC" => {
            let failed = string(&step, "status") == Some("ERROR");
            let error = string(&step, "error").map(str::trim).filter(|error| !error.is_empty());
            let text = match error {
                Some(error) if failed => error.to_owned(),
                _ => output(string(&step, "content").unwrap_or_default()),
            };
            message(
                Role::User,
                vec![TranscriptPart::ToolResult {
                    call_id: Some(format!("agy-{}:0", index - 1)),
                    text: tool_result_excerpt(&text),
                    is_error: failed,
                    answers: None,
                    outcome: None,
                    delegation: None,
                }],
            )
        }
        // 認得但刻意不顯示的種類。
        "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" => Vec::new(),
        // 認不得的 step 種類保留原文。
        _ => message(Role::System, vec![unrecognized(&step)]),
    }
}

/// `<USER_REQUEST>` 與 `</USER_REQUEST>` 之間的文字(修剪);沒有標籤就是整段，沒閉合是 `None`。
fn user_request(content: &str) -> Option<&str> {
    const OPEN: &str = "<USER_REQUEST>";
    let Some(start) = content.find(OPEN) else {
        return Some(content.trim());
    };
    let body = &content[start + OPEN.len()..];
    body.find("</USER_REQUEST>").map(|close| body[..close].trim())
}

/// 參數值是 JSON 字串時各自解析;去掉 `toolAction`;鍵改成共通的名稱。
fn arguments(call: &Map<String, Value>) -> Map<String, Value> {
    let raw = call.get("args").or_else(|| call.get("arguments"));
    let parsed;
    let raw = match raw {
        Some(Value::String(text)) => {
            parsed = serde_json::from_str::<Value>(text).ok();
            parsed.as_ref()
        }
        other => other,
    };
    let Some(Value::Object(raw)) = raw else {
        return Map::new();
    };
    raw.iter()
        .filter(|(key, _)| key.as_str() != "toolAction")
        .map(|(key, value)| {
            let decoded = match value {
                Value::String(text) => serde_json::from_str::<Value>(text).unwrap_or_else(|_| value.clone()),
                other => other.clone(),
            };
            let renamed = match key.as_str() {
                "CommandLine" => "command",
                "Cwd" => "cwd",
                "AbsolutePath" | "Path" => "file_path",
                "toolSummary" => "description",
                other => other,
            };
            (renamed.to_owned(), decoded)
        })
        .collect()
}

/// 去掉開頭的結果標頭:`Created At: …`／`Completed At: …`,以及緊接其後的 `Duration: …`(1.6.1 起才有)行;CRLF 換成 LF,再修剪。
/// `Duration:` 只在標頭區塊內才算標頭,工具輸出本身第一行剛好是 `Duration: …` 時要保留。
fn output(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    let mut in_header = false;
    let mut duration_seen = false;
    let lines: Vec<&str> = normalized
        .split('\n')
        .skip_while(|line| {
            let timestamp = line.starts_with("Created At: ") || line.starts_with("Completed At: ");
            let duration = in_header && !duration_seen && line.starts_with("Duration: ");
            in_header = in_header || timestamp;
            duration_seen = duration_seen || duration;
            timestamp || duration
        })
        .collect();
    lines.join("\n").trim().to_owned()
}

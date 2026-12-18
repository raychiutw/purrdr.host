//! 對話訊息送出前的處理(raychiutw/purrdr.host#138、#161):工具輸出只留摘錄、已知機密樣式換成 `[REDACTED]`。

use serde_json::Value;

use crate::claude_transcript::TranscriptMessage;

/// 訊息裡工具結果、`!` 指令輸出與檔案快照內容的上限(字)。
const TOOL_OUTPUT_LIMIT: usize = 4_000;
const REDACTED: &str = "[REDACTED]";

/// 前綴與其後至少要有幾個 token 字元才算機密(太短的如 `sk-learn` 不算)。
const TOKEN_PATTERNS: &[(&str, usize)] = &[
    ("sk-ant-", 20),
    ("sk-proj-", 20),
    ("sk-", 20),
    ("github_pat_", 20),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghu_", 30),
    ("ghs_", 30),
    ("ghr_", 30),
    ("glpat-", 20),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxa-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 35),
    ("npm_", 36),
    ("Bearer ", 20),
];
const PRIVATE_KEY_BEGIN: &str = "-----BEGIN ";
const PRIVATE_KEY_END: &str = "-----END ";
const PEM_DASHES: &str = "-----";

/// 訊息送給 app 的 JSON 文字。`first_result_ordinal` 是這則訊息第一個工具結果在它那一行裡的序號,`source_of` 依序號給來源位置
/// (截斷的工具結果才會帶 `truncated` 與 `source`,raychiutw/purrdr.host#200)。
pub(crate) fn message_text(message: &TranscriptMessage, first_result_ordinal: usize, source_of: &dyn Fn(usize) -> Option<String>) -> String {
    let mut value = with_display_fields(message);
    if let Some(parts) = value.get_mut("parts").and_then(Value::as_array_mut) {
        let mut ordinal = first_result_ordinal;
        for part in parts.iter_mut() {
            if part["type"] == "toolResult" {
                trim_tool_result(part, source_of(ordinal));
                ordinal += 1;
            } else {
                trim_tool_output(part);
            }
        }
    }
    redact_strings(&mut value);
    serde_json::to_string(&value).expect("訊息可序列化")
}

/// 訊息的 JSON,多帶主機判讀的顯示欄位(#349、#362):`toolCall.displayName`(app 不拆 mcp__ 前綴)與使用者訊息的 `uploads`
/// (app 不比對 [Image #N] 與上傳路徑行);委派片段的 `modelDisplay` 在解析時就帶。共用案例測試比對這一層。
pub fn with_display_fields(message: &TranscriptMessage) -> Value {
    let mut value = serde_json::to_value(message).expect("訊息可序列化");
    if let Some(parts) = value.get_mut("parts").and_then(Value::as_array_mut) {
        for part in parts.iter_mut() {
            if part["type"] == "toolCall"
                && let Some(name) = part["name"].as_str()
            {
                part["displayName"] = Value::String(crate::tool_display::display_name(name));
            }
        }
    }
    if let Some(reading) = crate::upload_list::of_message(message) {
        value["uploads"] = serde_json::to_value(reading).expect("判讀可序列化");
    }
    value
}

/// 工具結果:先遮蔽全文再截摘錄(機密不會被摘錄的切點切成沒遮到的前綴);被截斷時帶 `truncated` 與來源位置。
fn trim_tool_result(part: &mut Value, source: Option<String>) {
    if trim_field(part, "text") {
        part["truncated"] = Value::Bool(true);
        if let Some(source) = source {
            part["source"] = Value::String(source);
        }
    }
}

fn trim_tool_output(part: &mut Value) {
    match part["type"].as_str() {
        Some("shellOutput") => {
            let stdout_trimmed = trim_field(part, "stdout");
            let stderr_trimmed = trim_field(part, "stderr");
            if stdout_trimmed || stderr_trimmed {
                part["isTruncated"] = Value::Bool(true);
            }
        }
        Some("agentFile") => {
            if let Some(snapshot) = part.get_mut("snapshot").filter(|snapshot| snapshot["kind"] == "content")
                && trim_field(snapshot, "text")
            {
                snapshot["isTruncated"] = Value::Bool(true);
            }
        }
        _ => {}
    }
}

/// 先遮蔽、再在超過上限時截斷,回傳有沒有截。
fn trim_field(object: &mut Value, key: &str) -> bool {
    let Some(Value::String(text)) = object.get_mut(key) else {
        return false;
    };
    let masked = redacted(text);
    let source = masked.as_deref().unwrap_or(text);
    let trimmed = crate::transcript_json::truncated(source, TOOL_OUTPUT_LIMIT);
    let changed = trimmed != source;
    *text = trimmed;
    changed
}

/// 遮蔽機密樣式後的全文(沒有機密時原樣)。
pub(crate) fn redact(text: &str) -> String {
    redacted(text).unwrap_or_else(|| text.to_owned())
}

fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(redacted) = redacted(text) {
                *text = redacted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_strings),
        Value::Object(fields) => fields.values_mut().for_each(redact_strings),
        _ => {}
    }
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn is_bearer_byte(byte: u8) -> bool {
    is_token_byte(byte) || matches!(byte, b'.' | b'~' | b'+' | b'/' | b'=')
}

/// 換掉機密樣式後的文字;沒有機密時 `None`。
fn redacted(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    let mut found = false;
    while index < text.len() {
        let rest = &text[index..];
        let secret_length = private_key_length(rest).or_else(|| {
            let at_boundary = index == 0 || !is_token_byte(bytes[index - 1]);
            at_boundary.then(|| token_length(rest)).flatten()
        });
        if let Some(length) = secret_length {
            output.push_str(REDACTED);
            index += length;
            found = true;
            continue;
        }
        let character = rest.chars().next().expect("index 在字元邊界");
        output.push(character);
        index += character.len_utf8();
    }
    found.then_some(output)
}

fn token_length(rest: &str) -> Option<usize> {
    let (prefix, minimum) = TOKEN_PATTERNS.iter().find(|(prefix, _)| rest.starts_with(prefix))?;
    let accepts: fn(u8) -> bool = if *prefix == "Bearer " { is_bearer_byte } else { is_token_byte };
    let body = rest.as_bytes()[prefix.len()..].iter().take_while(|byte| accepts(**byte)).count();
    (body >= *minimum).then_some(prefix.len() + body)
}

/// `-----BEGIN … PRIVATE KEY-----` 到對應的 END 行(沒有 END 時到結尾)的長度。
fn private_key_length(rest: &str) -> Option<usize> {
    let label_start = PRIVATE_KEY_BEGIN.len();
    let label_length = rest.strip_prefix(PRIVATE_KEY_BEGIN)?.find(PEM_DASHES)?;
    if !rest[label_start..label_start + label_length].ends_with("PRIVATE KEY") {
        return None;
    }
    let body_start = label_start + label_length + PEM_DASHES.len();
    let end = rest[body_start..]
        .find(PRIVATE_KEY_END)
        .and_then(|end_line| {
            let end_label = body_start + end_line + PRIVATE_KEY_END.len();
            rest[end_label..].find(PEM_DASHES).map(|dashes| end_label + dashes + PEM_DASHES.len())
        })
        .unwrap_or(rest.len());
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 送給 app 的訊息文字(`message_text`)一定帶 `uploads`、`toolCall.displayName`、`modelDisplay`,
    /// 不繞過 `with_display_fields`(#362)。
    #[test]
    fn the_wire_text_carries_the_display_fields() {
        let lines = [
            json!({"type": "user", "uuid": "u1", "message": {"role": "user", "content": [
                {"type": "text", "text": "看圖\n\n/tmp/purrdr-uploads-501/a-1.png"}]}}),
            json!({"type": "assistant", "uuid": "a1", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "mcp__github__create_issue", "input": {"title": "x"}},
                {"type": "tool_use", "id": "d1", "name": "Agent", "input": {"description": "d", "model": "claude-opus-4-1-20250805", "prompt": "p"}}]}}),
        ]
        .map(|line| line.to_string());
        let messages = crate::claude_transcript::parse_lines(lines.iter().map(String::as_str));
        let wire: Vec<Value> = messages
            .iter()
            .map(|(_, message)| serde_json::from_str(&message_text(message, 0, &|_| None)).unwrap())
            .collect();

        assert_eq!(wire[0]["uploads"]["items"][0]["path"], "/tmp/purrdr-uploads-501/a-1.png");
        assert_eq!(wire[0]["uploads"]["text"], "看圖");
        assert_eq!(wire[1]["parts"][0]["displayName"], "github create_issue");
        assert_eq!(wire[1]["parts"][1]["modelDisplay"], "Opus 4.1");
    }
}

//! Claude Code 對話紀錄(JSONL)逐行解析成訊息(行為規格 §4.1,raychiutw/purrdr.host#122)。
//!
//! 規則與 app 的 `ClaudeTranscriptParser` 相同，兩端共用 `protocol/claude-transcript-cases.json` 的案例。
//! 只有 `user`、`assistant` 行與排隊中 prompt 的 `queued_command` attachment 產生訊息;字數以字素(grapheme)計，與 Swift 一致。
//! 認不得的內容區塊保留原文(`Unrecognized`);看不懂的行回空陣列，不影響其他行。

use serde::Serialize;
use serde_json::{Map, Value};
use unicode_segmentation::UnicodeSegmentation;

/// 工具輸入預覽的上限(字)。
pub(crate) const INPUT_PREVIEW_LIMIT: usize = 2_000;
/// 工具結果與認不得區塊原文的上限(字)。
pub(crate) const TOOL_RESULT_LIMIT: usize = 4_000;
/// 本地指令輸出註記的上限(字)。
const NOTE_LIMIT: usize = 600;
/// `!` 指令每個輸出串流的上限(字)。
const SHELL_OUTPUT_LIMIT: usize = 20_000;
/// 檔案快照的上限(字)。
const SNAPSHOT_LIMIT: usize = 20_000;

/// 一則訊息(行為規格 §4.0 的共同訊息模型)。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptMessage {
    /// 穩定 id:`uuid`,沒有時是整行內容的 FNV-1a 雜湊。
    pub id: String,
    pub role: Role,
    /// UTC、精確到毫秒的 RFC 3339。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub is_sidechain: bool,
    pub parts: Vec<TranscriptPart>,
}

/// 訊息的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    User,
    Assistant,
    System,
}

/// 訊息中的一個片段。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TranscriptPart {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        name: String,
        input: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    ToolResult {
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        text: String,
        is_error: bool,
    },
    Skill {
        name: String,
    },
    Note {
        text: String,
    },
    Images {
        count: usize,
    },
    Delegation(DelegationCall),
    TaskNotification(TaskNotification),
    HandBack {
        from: String,
        report: String,
    },
    ShellInput {
        command: String,
    },
    ShellOutput {
        stdout: String,
        stderr: String,
        is_truncated: bool,
    },
    AgentFile(AgentFileReference),
    /// 認不得的內容區塊：保留原文(JSON),超過上限截斷。
    Unrecognized {
        raw: String,
    },
}

/// `Agent`／`Task`／`Workflow` 工具呼叫。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationCall {
    pub kind: DelegationKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub is_background: bool,
}

/// 委派的種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DelegationKind {
    Subagent,
    Workflow,
}

/// Harness 寫的背景任務通知(`<task-notification>`)。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotification {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// Agent 碰到的主機檔案(寫檔、改檔、讀圖片、工具帶圖)。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFileReference {
    pub origin: AgentFileOrigin,
    /// 主機上的絕對路徑;讀圖片的結果沒有路徑，是空字串。
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<AgentFileSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pixel_size: Option<PixelSize>,
}

/// Agent 對檔案做了什麼。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentFileOrigin {
    Created,
    Overwritten,
    Edited,
    ReadImage,
    ToolImage,
    /// Codex 圖片生成存下的檔案。
    GeneratedImage,
}

/// 圖片的原始寬高。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PixelSize {
    pub width: i64,
    pub height: i64,
}

/// 對話紀錄當時記下的檔案狀態。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AgentFileSnapshot {
    Content {
        text: String,
        is_truncated: bool,
    },
    Edit {
        hunks: Vec<AgentFileHunk>,
        added_lines: usize,
        removed_lines: usize,
        is_truncated: bool,
    },
}

/// unified diff 的一段。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFileHunk {
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub lines: Vec<String>,
}

/// 解析一行。看不懂的行(通常是被截斷的尾行)回空陣列。
pub fn messages(line: &str) -> Vec<TranscriptMessage> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let id = string(&object, "uuid")
        .filter(|uuid| !uuid.is_empty())
        .map_or_else(|| stable_id(line), str::to_owned);
    let is_sidechain = object.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
    let date = string(&object, "timestamp").and_then(normalized_date);
    let message = |role, parts| TranscriptMessage {
        id: id.clone(),
        role,
        date: date.clone(),
        is_sidechain,
        parts,
    };
    match string(&object, "type") {
        Some("assistant") => {
            let parts = assistant_parts(&object);
            if parts.is_empty() {
                Vec::new()
            } else {
                vec![message(Role::Assistant, parts)]
            }
        }
        Some("user") => {
            let parts = if is_harness(&object) { harness_parts(&object) } else { user_parts(&object) };
            if parts.is_empty() {
                return Vec::new();
            }
            let role = if parts.iter().all(is_note_or_skill) { Role::System } else { Role::User };
            vec![message(role, parts)]
        }
        Some("attachment") => queued_prompt(&object, &id, date.as_deref(), is_sidechain).into_iter().collect(),
        _ => Vec::new(),
    }
}

// MARK: - assistant

fn assistant_parts(object: &Map<String, Value>) -> Vec<TranscriptPart> {
    let content = object.get("message").and_then(Value::as_object).and_then(|message| message.get("content"));
    if let Some(Value::String(text)) = content {
        return if has_no_visible_text(text) {
            Vec::new()
        } else {
            vec![TranscriptPart::Text { text: text.clone() }]
        };
    }
    object_array(content).into_iter().filter_map(assistant_block).collect()
}

fn assistant_block(block: &Map<String, Value>) -> Option<TranscriptPart> {
    match string(block, "type") {
        Some("text") => {
            let text = string(block, "text").filter(|text| !has_no_visible_text(text))?;
            Some(TranscriptPart::Text { text: text.to_owned() })
        }
        // 新版 Claude Code 的 thinking 只留簽章、內容是空字串:隱藏。
        Some("thinking") => {
            let text = string(block, "thinking").filter(|text| !is_blank(text))?;
            Some(TranscriptPart::Thinking { text: text.to_owned() })
        }
        Some("redacted_thinking") => None,
        Some("tool_use") => {
            let name = string(block, "name").unwrap_or_default();
            let empty = Map::new();
            let input = block.get("input").and_then(Value::as_object).unwrap_or(&empty);
            let call_id = string(block, "id").map(str::to_owned);
            if name == "Skill"
                && let Some(skill) = string(input, "skill").filter(|skill| !skill.is_empty())
            {
                return Some(TranscriptPart::Skill { name: skill.to_owned() });
            }
            if let Some(delegation) = delegation_call(name, call_id.clone(), input) {
                return Some(TranscriptPart::Delegation(delegation));
            }
            Some(TranscriptPart::ToolCall {
                id: call_id,
                name: name.to_owned(),
                input: input_preview(input),
                path: file_path(input),
            })
        }
        _ => Some(unrecognized(block)),
    }
}

pub(crate) fn unrecognized(block: &Map<String, Value>) -> TranscriptPart {
    let raw = serde_json::to_string(&sorted_keys(&Value::Object(block.clone()))).unwrap_or_default();
    TranscriptPart::Unrecognized {
        raw: truncated(&raw, TOOL_RESULT_LIMIT),
    }
}

/// 工具輸入的扁平化預覽：常見欄位直接取值，其他依鍵排序列成 `key: value`。
pub(crate) fn input_preview(input: &Map<String, Value>) -> String {
    for key in [
        "command",
        "file_path",
        "notebook_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ] {
        if let Some(value) = string(input, key).filter(|value| !value.is_empty()) {
            return truncated(value, INPUT_PREVIEW_LIMIT);
        }
    }
    let mut keys: Vec<&String> = input.keys().collect();
    keys.sort();
    let lines: Vec<String> = keys.into_iter().map(|key| format!("{key}: {}", flatten(&input[key.as_str()]))).collect();
    truncated(&lines.join("\n"), INPUT_PREVIEW_LIMIT)
}

/// 與 Foundation 相同：數字取字面、布林是 1／0,其他序列化成 JSON(鍵排序、`/` 跳脫)。
fn flatten(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => if *flag { "1" } else { "0" }.to_owned(),
        other => serde_json::to_string(&sorted_keys(other)).unwrap_or_default().replace('/', "\\/"),
    }
}

/// 物件的鍵逐層排序;workspace 其他 crate 開了 serde_json 的 `preserve_order`,不能靠 `Map` 本身的順序。
fn sorted_keys(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by_key(|&(key, _)| key);
            Value::Object(entries.into_iter().map(|(key, item)| (key.clone(), sorted_keys(item))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

pub(crate) fn file_path(input: &Map<String, Value>) -> Option<String> {
    ["file_path", "notebook_path", "path"]
        .into_iter()
        .find_map(|key| string(input, key).filter(|value| !value.is_empty()).map(str::to_owned))
}

// MARK: - user

/// Harness 行(使用者沒打的):`isMeta`、`isCompactSummary`、`promptSource:"system"`、`origin.kind` 不是 `human`。
fn is_harness(object: &Map<String, Value>) -> bool {
    if object.get("isMeta") == Some(&Value::Bool(true)) || object.get("isCompactSummary") == Some(&Value::Bool(true)) {
        return true;
    }
    if string(object, "promptSource") == Some("system") {
        return true;
    }
    object
        .get("origin")
        .and_then(Value::as_object)
        .is_some_and(|origin| string(origin, "kind") != Some("human"))
}

/// Harness 行只可能產生任務通知、hand-back,或 slash 指令載入的 skill(沒有 `sourceToolUseID`)。
fn harness_parts(object: &Map<String, Value>) -> Vec<TranscriptPart> {
    let reports = delegation_reports(object);
    if !reports.is_empty() {
        return reports;
    }
    if object.get("isMeta") != Some(&Value::Bool(true)) || object.contains_key("sourceToolUseID") {
        return Vec::new();
    }
    let Some(path) = texts(object).first().and_then(|text| text.strip_prefix("Base directory for this skill: ")) else {
        return Vec::new();
    };
    let path = path.split('\n').next().unwrap_or_default();
    match last_component(path) {
        Some(name) if !name.is_empty() => vec![TranscriptPart::Skill { name: name.to_owned() }],
        _ => Vec::new(),
    }
}

fn user_parts(object: &Map<String, Value>) -> Vec<TranscriptPart> {
    let content = object.get("message").and_then(Value::as_object).and_then(|message| message.get("content"));
    if let Some(Value::String(text)) = content {
        return user_text_parts(text);
    }
    let mut parts = Vec::new();
    let mut images = 0;
    for block in object_array(content) {
        match string(block, "type") {
            Some("text") => parts.extend(user_text_parts(string(block, "text").unwrap_or_default())),
            Some("image") => images += 1,
            Some("tool_result") => parts.push(TranscriptPart::ToolResult {
                call_id: string(block, "tool_use_id").map(str::to_owned),
                text: truncated(&tool_result_text(block.get("content")), TOOL_RESULT_LIMIT),
                is_error: block.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            }),
            _ => parts.push(unrecognized(block)),
        }
    }
    if images > 0 {
        parts.push(TranscriptPart::Images { count: images });
    }
    parts.extend(tool_result_files(object.get("toolUseResult")).into_iter().map(TranscriptPart::AgentFile));
    parts
}

fn tool_result_text(content: Option<&Value>) -> String {
    if let Some(Value::String(text)) = content {
        return text.clone();
    }
    object_array(content)
        .into_iter()
        .filter_map(|block| string(block, "text"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn texts(object: &Map<String, Value>) -> Vec<&str> {
    let content = object.get("message").and_then(Value::as_object).and_then(|message| message.get("content"));
    if let Some(Value::String(text)) = content {
        return vec![text];
    }
    object_array(content)
        .into_iter()
        .filter(|block| string(block, "type") == Some("text"))
        .filter_map(|block| string(block, "text"))
        .collect()
}

/// 使用者文字 → 片段:本地指令輸出成為系統註記,`!` 指令成為輸入／輸出，其餘清理後成為文字。
fn user_text_parts(raw: &str) -> Vec<TranscriptPart> {
    let trimmed = raw.trim();
    for tag in ["local-command-stdout", "local-command-stderr"] {
        if let Some(inner) = whole_element(tag, trimmed) {
            let note = truncated(strip_ansi(inner).replace('`', "").trim(), NOTE_LIMIT);
            return if note.is_empty() {
                Vec::new()
            } else {
                vec![TranscriptPart::Note { text: note }]
            };
        }
    }
    if trimmed.starts_with("<bash-stdout>") || trimmed.starts_with("<bash-stderr>") {
        return vec![shell_output(trimmed)];
    }
    if let Some(command) = first_element("bash-input", raw) {
        let command = command.trim();
        return if command.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptPart::ShellInput { command: command.to_owned() }]
        };
    }
    let text = clean_user_text(raw);
    if text.is_empty() { Vec::new() } else { vec![TranscriptPart::Text { text }] }
}

/// `<bash-stdout>…</bash-stdout><bash-stderr>…</bash-stderr>` → 輸出。
fn shell_output(text: &str) -> TranscriptPart {
    let (stdout, stdout_truncated) = shell_stream(first_element("bash-stdout", text).unwrap_or_default());
    let (stderr, stderr_truncated) = shell_stream(first_element("bash-stderr", text).unwrap_or_default());
    TranscriptPart::ShellOutput {
        stdout,
        stderr,
        is_truncated: stdout_truncated || stderr_truncated,
    }
}

/// 「(Bash completed with no output)」視為空;HTML 跳脫只解一次,`<persisted-output>` 內不解;去 ANSI 與前後換行。
fn shell_stream(raw: &str) -> (String, bool) {
    if raw.trim() == "(Bash completed with no output)" {
        return (String::new(), false);
    }
    let mut decoded = String::new();
    let mut rest = raw;
    while let Some(open) = rest.find("<persisted-output>") {
        let body_start = open + "<persisted-output>".len();
        let Some(close) = rest[body_start..].find("</persisted-output>") else {
            break;
        };
        decoded += &unescape_html(&rest[..open]);
        decoded += &rest[body_start..body_start + close];
        rest = &rest[body_start + close + "</persisted-output>".len()..];
    }
    decoded += &unescape_html(rest);
    let text = strip_ansi(&decoded).trim_matches(['\r', '\n']).to_owned();
    if grapheme_count(&text) <= SHELL_OUTPUT_LIMIT {
        return (text, false);
    }
    (grapheme_prefix(&text, SHELL_OUTPUT_LIMIT).to_owned(), true)
}

fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// 使用者文字清理(行為規格 §4.1):解開長貼上、slash 指令、剝掉開頭的 harness 元素。
fn clean_user_text(raw: &str) -> String {
    let mut text = if raw.contains("<pasted_content") {
        unwrap_pasted_content(raw)
    } else {
        raw.to_owned()
    };
    if let Some(command) = first_element("command-name", &text) {
        let command = command.trim();
        let arguments = first_element("command-args", &text).unwrap_or_default().trim();
        return if arguments.is_empty() {
            command.to_owned()
        } else {
            format!("{command} {arguments}")
        };
    }
    if let Some(command) = first_element("bash-input", &text) {
        return format!("! {}", command.trim());
    }
    // 標籤名含 `_`、`-`,或 heartbeat、image 的是 harness 元素;人打的 task-notification、agent-message 保留。
    loop {
        let head = text.trim_start();
        let Some(name) = leading_tag_name(head) else {
            break;
        };
        let is_harness_element =
            (name.contains('_') || name.contains('-') || name == "heartbeat" || name == "image") && name != "task-notification" && name != "agent-message";
        if !is_harness_element {
            break;
        }
        let closing = format!("</{name}>");
        let Some(close) = head.find(&closing) else {
            break;
        };
        text = head[close + closing.len()..].to_owned();
    }
    text.trim().to_owned()
}

/// 開頭的 `<name>` 或 `<name 屬性…>` 的標籤名。
fn leading_tag_name(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('<')?;
    let name_length = rest
        .char_indices()
        .find(|&(index, character)| !(character.is_ascii_alphabetic() || (index > 0 && (character.is_ascii_digit() || character == '_' || character == '-'))))
        .map_or(rest.len(), |(index, _)| index);
    if name_length == 0 {
        return None;
    }
    let after = &rest[name_length..];
    let closes = after.starts_with('>') || (after.starts_with(char::is_whitespace) && after.contains('>'));
    closes.then(|| &rest[..name_length])
}

/// `<pasted_content id="N">…</pasted_content id="N">` 換成內容。
fn unwrap_pasted_content(raw: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    let mut result = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find(OPEN) {
        let after_open = &rest[start + OPEN.len()..];
        let digits = after_open.bytes().take_while(u8::is_ascii_digit).count();
        let replaced = (digits > 0 && after_open[digits..].starts_with("\">")).then(|| {
            let id = &after_open[..digits];
            let body = &after_open[digits + 2..];
            let closing = format!("</pasted_content id=\"{id}\">");
            body.find(&closing).map(|close| (&body[..close], &body[close + closing.len()..]))
        });
        match replaced.flatten() {
            Some((body, remainder)) => {
                result += &rest[..start];
                result += body;
                rest = remainder;
            }
            None => {
                result += &rest[..start + 1];
                rest = &rest[start + 1..];
            }
        }
    }
    result + rest
}

// MARK: - 排隊中的 prompt

/// Claude 忙碌時送進來的 prompt 只以 `queued_command` attachment 記錄。
fn queued_prompt(object: &Map<String, Value>, id: &str, date: Option<&str>, is_sidechain: bool) -> Option<TranscriptMessage> {
    let attachment = object.get("attachment").and_then(Value::as_object)?;
    if string(attachment, "type") != Some("queued_command") {
        return None;
    }
    let prompt = string(attachment, "prompt");
    let origin_kind = attachment.get("origin").and_then(Value::as_object).map(|origin| string(origin, "kind"));
    let when = string(attachment, "timestamp").and_then(normalized_date).or_else(|| date.map(str::to_owned));
    let message = |role, parts| {
        Some(TranscriptMessage {
            id: id.to_owned(),
            role,
            date: when.clone(),
            is_sidechain,
            parts,
        })
    };
    match string(attachment, "commandMode") {
        // 只有 harness 寫的才算;人打的是 prompt 模式。
        Some("task-notification") if prompt.is_some() && origin_kind.flatten() != Some("human") => {
            let parts: Vec<TranscriptPart> = task_notifications(prompt.unwrap_or_default())
                .into_iter()
                .map(TranscriptPart::TaskNotification)
                .collect();
            if parts.is_empty() { None } else { message(Role::System, parts) }
        }
        Some("prompt") => {
            if origin_kind.is_some_and(|kind| kind != Some("human")) {
                return None;
            }
            let text = clean_user_text(prompt?);
            if text.is_empty() {
                None
            } else {
                message(Role::User, vec![TranscriptPart::Text { text }])
            }
        }
        _ => None,
    }
}

// MARK: - 委派

fn delegation_call(name: &str, call_id: Option<String>, input: &Map<String, Value>) -> Option<DelegationCall> {
    let non_empty = |key| string(input, key).filter(|value| !value.is_empty()).map(str::to_owned);
    match name {
        "Agent" | "Task" => {
            let is_background = match input.get("run_in_background") {
                Some(Value::Bool(flag)) => *flag,
                Some(Value::String(text)) => text.to_lowercase() == "true",
                _ => false,
            };
            Some(DelegationCall {
                kind: DelegationKind::Subagent,
                call_id,
                title: string(input, "description").filter(|text| !is_blank(text)).map(str::to_owned),
                detail: None,
                agent_type: non_empty("subagent_type"),
                model: non_empty("model"),
                is_background,
            })
        }
        "Workflow" => {
            let meta = string(input, "script").and_then(workflow_meta);
            let path_name = string(input, "scriptPath").or_else(|| string(input, "script_path")).and_then(workflow_name);
            let (meta_name, meta_description) = meta.unwrap_or_default();
            Some(DelegationCall {
                kind: DelegationKind::Workflow,
                call_id,
                title: meta_name.or(path_name),
                detail: meta_description,
                agent_type: None,
                model: None,
                is_background: true,
            })
        }
        _ => None,
    }
}

/// 腳本中的 `meta = { name: '…', description: '…' }`(單雙反引號都接受)。
fn workflow_meta(script: &str) -> Option<(Option<String>, Option<String>)> {
    let block = script.match_indices("meta").find_map(|(start, _)| {
        let after = script[start + 4..].trim_start().strip_prefix('=')?.trim_start().strip_prefix('{')?;
        after.find('}').map(|close| &after[..close])
    })?;
    let field = |key: &str| {
        let value = block.match_indices(key).find_map(|(start, _)| {
            let after = block[start + key.len()..].trim_start().strip_prefix(':')?.trim_start();
            let quote = after.chars().next().filter(|character| ['\'', '"', '`'].contains(character))?;
            let body = &after[1..];
            body.find(quote).map(|close| &body[..close])
        })?;
        (!is_blank(value)).then(|| value.to_owned())
    };
    let name = field("name");
    let description = field("description");
    if name.is_none() && description.is_none() {
        None
    } else {
        Some((name, description))
    }
}

/// `…/<name>-wf_<run>.js` → `<name>`。
fn workflow_name(path: &str) -> Option<String> {
    let file = last_component(path)?;
    let stem = file.strip_suffix(".js")?;
    stem.rmatch_indices("-wf_").find_map(|(start, _)| {
        let name = &stem[..start];
        let run = &stem[start + 4..];
        let is_run = !run.is_empty() && run.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        (!name.is_empty() && !name.contains('\n') && is_run).then(|| name.to_owned())
    })
}

/// Harness 行中的任務通知與 hand-back。
fn delegation_reports(object: &Map<String, Value>) -> Vec<TranscriptPart> {
    if let Some(origin) = object.get("origin").and_then(Value::as_object)
        && string(origin, "kind") == Some("peer")
        && origin.get("handback") == Some(&Value::Bool(true))
        && let (Some(from), Some(body)) = (string(origin, "from"), string(origin, "body"))
        && let Some(report) = hand_back_report(body)
    {
        return vec![TranscriptPart::HandBack { from: from.to_owned(), report }];
    }
    let mut parts = Vec::new();
    for text in texts(object) {
        parts.extend(task_notifications(text).into_iter().map(TranscriptPart::TaskNotification));
        for (from, body) in agent_messages(text) {
            if let Some(report) = hand_back_report(body) {
                parts.push(TranscriptPart::HandBack { from: from.to_owned(), report });
            }
        }
    }
    parts
}

/// `<agent-message from="…">…</agent-message>` 的寄件者與內容。
fn agent_messages(text: &str) -> Vec<(&str, &str)> {
    const OPEN: &str = "<agent-message from=\"";
    const CLOSE: &str = "</agent-message>";
    let mut found = Vec::new();
    let mut position = 0;
    while let Some(offset) = text[position..].find(OPEN) {
        let start = position + offset;
        let after_open = &text[start + OPEN.len()..];
        let parsed = after_open.find('"').filter(|&quote| quote > 0).and_then(|quote| {
            let body = after_open[quote + 1..].strip_prefix('>')?;
            body.find(CLOSE)
                .map(|close| (&after_open[..quote], &body[..close], body.len() - close - CLOSE.len()))
        });
        match parsed {
            Some((from, body, remaining)) => {
                found.push((from, body));
                position = text.len() - remaining;
            }
            None => position = start + 1,
        }
    }
    found
}

/// 文字中的每個 `<task-notification>` 區塊;要有 `status`,以及 `tool-use-id` 或 `task-id`。
fn task_notifications(text: &str) -> Vec<TaskNotification> {
    const OPEN: &str = "<task-notification>";
    const CLOSE: &str = "</task-notification>";
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after_open = &rest[start + OPEN.len()..];
        let Some(close) = after_open.find(CLOSE) else {
            break;
        };
        found.extend(task_notification(&after_open[..close]));
        rest = &after_open[close + CLOSE.len()..];
    }
    found
}

fn task_notification(block: &str) -> Option<TaskNotification> {
    let element = |tag: &str| first_element(tag, block).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned);
    let number = |tag: &str| element(tag).and_then(|value| value.parse::<i64>().ok());
    let status = element("status")?;
    let call_id = element("tool-use-id");
    let task_id = element("task-id");
    if call_id.is_none() && task_id.is_none() {
        return None;
    }
    Some(TaskNotification {
        task_id,
        call_id,
        status,
        summary: element("summary"),
        result: element("result"),
        tokens: number("subagent_tokens").or_else(|| number("total_tokens")),
        tool_uses: number("tool_uses"),
        duration_ms: number("duration_ms"),
    })
}

/// 「The report follows:」之後、每行去掉兩格縮排的文字;遇到沒有縮排的行停止。
fn hand_back_report(text: &str) -> Option<String> {
    let marker = text.find("The report follows:")?;
    let mut lines: Vec<&str> = Vec::new();
    for line in text[marker..].split('\n').skip(1) {
        if let Some(indented) = line.strip_prefix("  ") {
            lines.push(indented);
        } else if is_blank(line) {
            lines.push("");
        } else {
            break;
        }
    }
    while lines.last().is_some_and(|line| is_blank(line)) {
        lines.pop();
    }
    let first_visible = lines.iter().position(|line| !is_blank(line))?;
    Some(lines[first_visible..].join("\n"))
}

// MARK: - Agent 檔案參照

/// 工具結果行頂層的 `toolUseResult` → 檔案參照。
fn tool_result_files(value: Option<&Value>) -> Vec<AgentFileReference> {
    match value {
        Some(Value::Array(_)) => object_array(value)
            .into_iter()
            .filter(|block| string(block, "type") == Some("text"))
            .filter_map(|block| image_source(string(block, "text")?))
            .map(|path| AgentFileReference {
                origin: AgentFileOrigin::ToolImage,
                path,
                snapshot: None,
                byte_count: None,
                media_type: None,
                pixel_size: None,
            })
            .collect(),
        Some(Value::Object(result)) if string(result, "type") == Some("image") => {
            let file = result.get("file").and_then(Value::as_object);
            let dimensions = file.and_then(|file| file.get("dimensions")).and_then(Value::as_object);
            let dimension = |key| dimensions.and_then(|dimensions| integer(dimensions, key));
            let pixel_size = dimension("originalWidth")
                .zip(dimension("originalHeight"))
                .filter(|&(width, height)| width > 0 && height > 0)
                .map(|(width, height)| PixelSize { width, height });
            vec![AgentFileReference {
                origin: AgentFileOrigin::ReadImage,
                path: String::new(),
                snapshot: None,
                byte_count: file.and_then(|file| integer(file, "originalSize")),
                media_type: file.and_then(|file| string(file, "type")).map(str::to_owned),
                pixel_size,
            }]
        }
        Some(Value::Object(result)) => written_file(result).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// `[Image: source: <絕對路徑>]` 的路徑。
fn image_source(text: &str) -> Option<String> {
    let path = text.trim().strip_prefix("[Image: source: ")?.strip_suffix(']')?;
    is_absolute(path).then(|| path.to_owned())
}

/// `Write`(`type: create／update` 與 `content`)或 `Edit`(沒有 `type`,帶 `structuredPatch`)。
fn written_file(result: &Map<String, Value>) -> Option<AgentFileReference> {
    let path = string(result, "filePath").filter(|path| !path.is_empty())?.to_owned();
    let (origin, snapshot, byte_count) = match result.get("type") {
        Some(Value::String(kind)) if kind == "create" || kind == "update" => {
            let content = string(result, "content")?;
            let origin = if kind == "create" {
                AgentFileOrigin::Created
            } else {
                AgentFileOrigin::Overwritten
            };
            let snapshot = AgentFileSnapshot::Content {
                text: grapheme_prefix(content, SNAPSHOT_LIMIT).to_owned(),
                is_truncated: grapheme_count(content) > SNAPSHOT_LIMIT,
            };
            (origin, snapshot, Some(content.len() as i64))
        }
        Some(Value::String(_)) => return None,
        _ => {
            let patch = result
                .get("structuredPatch")
                .filter(|patch| patch.as_array().is_some_and(|items| items.iter().all(Value::is_object)))?;
            (AgentFileOrigin::Edited, edit_snapshot(&object_array(Some(patch))), None)
        }
    };
    Some(AgentFileReference {
        origin,
        path,
        snapshot: Some(snapshot),
        byte_count,
        media_type: None,
        pixel_size: None,
    })
}

/// hunk 依序保留到總字數達上限;增刪行數照完整的 patch 算。
fn edit_snapshot(patch: &[&Map<String, Value>]) -> AgentFileSnapshot {
    let hunks: Vec<AgentFileHunk> = patch
        .iter()
        .map(|hunk| AgentFileHunk {
            old_start: integer(hunk, "oldStart").unwrap_or(0),
            old_lines: integer(hunk, "oldLines").unwrap_or(0),
            new_start: integer(hunk, "newStart").unwrap_or(0),
            new_lines: integer(hunk, "newLines").unwrap_or(0),
            lines: string_array(hunk.get("lines")),
        })
        .collect();
    let all_lines = hunks.iter().flat_map(|hunk| &hunk.lines);
    let added_lines = all_lines.clone().filter(|line| line.starts_with('+')).count();
    let removed_lines = all_lines.filter(|line| line.starts_with('-')).count();
    let mut kept = Vec::new();
    let mut budget = SNAPSHOT_LIMIT as i64;
    for hunk in &hunks {
        let fitting = hunk
            .lines
            .iter()
            .take_while(|line| {
                budget -= grapheme_count(line) as i64 + 1;
                budget >= 0
            })
            .count();
        if fitting != hunk.lines.len() {
            if fitting > 0 {
                kept.push(AgentFileHunk {
                    lines: hunk.lines[..fitting].to_vec(),
                    ..hunk.clone()
                });
            }
            break;
        }
        kept.push(hunk.clone());
    }
    let is_truncated = kept != hunks;
    AgentFileSnapshot::Edit {
        hunks: kept,
        added_lines,
        removed_lines,
        is_truncated,
    }
}

// MARK: - 工具

pub(crate) fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

pub(crate) fn integer(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(Value::as_i64)
}

/// 每個元素都是物件的陣列;有任一個不是物件時整個視為沒有(與 Swift 的 `as? [[String: Any]]` 相同)。
pub(crate) fn object_array(value: Option<&Value>) -> Vec<&Map<String, Value>> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items.iter().map(Value::as_object).collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// 每個元素都是字串的陣列;否則是空的。
fn string_array(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// 沒有 `uuid` 的行：整行的 FNV-1a 64 位元雜湊(十六進位、不補零)。
pub(crate) fn stable_id(line: &str) -> String {
    let hash = line
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("line-{hash:x}")
}

/// `<tag>…</tag>` 剛好是整段文字(中間沒有再開同一個標籤)時的內容。
fn whole_element<'a>(tag: &str, text: &'a str) -> Option<&'a str> {
    let inner = text.strip_prefix(&format!("<{tag}>"))?.strip_suffix(&format!("</{tag}>"))?;
    (!inner.contains(&format!("<{tag}>"))).then_some(inner)
}

/// 第一個 `<tag>` 與其後第一個 `</tag>` 之間的文字。
fn first_element<'a>(tag: &str, text: &'a str) -> Option<&'a str> {
    let opening = format!("<{tag}>");
    let start = text.find(&opening)? + opening.len();
    let close = text[start..].find(&format!("</{tag}>"))?;
    Some(&text[start..start + close])
}

/// 最後一段路徑：Windows 磁碟機路徑以 `/`、`\` 分段，其他以 `/`。
fn last_component(path: &str) -> Option<&str> {
    if is_windows_drive_path(path) {
        path.split(['/', '\\']).rfind(|part| !part.is_empty())
    } else {
        path.split('/').rfind(|part| !part.is_empty())
    }
}

pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || is_windows_drive_path(path)
}

/// `C:\…` 或 `C:/…`。
fn is_windows_drive_path(path: &str) -> bool {
    let mut characters = path.chars();
    matches!(
        (characters.next(), characters.next(), characters.next()),
        (Some(drive), Some(':'), Some('\\' | '/')) if drive.is_ascii_alphabetic()
    )
}

/// 去掉 ANSI 跳脫序列:OSC(以 BEL 或 ST 結尾)、CSI、其他 `ESC` 序列。不動 `\r` 與換行。
fn strip_ansi(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_owned();
    }
    let without_osc = remove_escapes(text, |rest| {
        let body = rest.strip_prefix("\u{1b}]")?;
        let end = body.find(['\u{07}', '\u{1b}'])?;
        match body[end..].chars().next() {
            Some('\u{07}') => Some(2 + end + 1),
            _ => body[end..].starts_with("\u{1b}\\").then_some(2 + end + 2),
        }
    });
    let without_csi = remove_escapes(&without_osc, |rest| {
        let body = rest.strip_prefix("\u{1b}[")?;
        let parameters = body.bytes().take_while(|byte| (0x30..=0x3f).contains(byte)).count();
        let intermediates = body[parameters..].bytes().take_while(|byte| (0x20..=0x2f).contains(byte)).count();
        let last = body.as_bytes().get(parameters + intermediates)?;
        (0x40..=0x7e).contains(last).then_some(2 + parameters + intermediates + 1)
    });
    remove_escapes(&without_csi, |rest| {
        let body = rest.strip_prefix('\u{1b}')?;
        let intermediates = body.bytes().take_while(|byte| (0x20..=0x2f).contains(byte)).count();
        let last = *body.as_bytes().get(intermediates)?;
        ((0x30..=0x5a).contains(&last) || (0x5c..=0x7e).contains(&last)).then_some(1 + intermediates + 1)
    })
}

/// 由左而右，每遇到 ESC 就試著比對一段序列(回傳長度),比對到就刪掉。
fn remove_escapes(text: &str, matcher: impl Fn(&str) -> Option<usize>) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(escape) = rest.find('\u{1b}') {
        result += &rest[..escape];
        match matcher(&rest[escape..]) {
            Some(length) => rest = &rest[escape + length..],
            None => {
                result.push('\u{1b}');
                rest = &rest[escape + 1..];
            }
        }
    }
    result + rest
}

/// RFC 3339／ISO 8601(含或不含小數秒，`Z` 或 `±hh:mm`)→ UTC、精確到毫秒;看不懂回 `None`。
pub(crate) fn normalized_date(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        slice
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| slice.iter().fold(0, |value, digit| value * 10 + i64::from(digit - b'0')))
    };
    let separators_match = bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && bytes.get(10) == Some(&b'T')
        && bytes.get(13) == Some(&b':')
        && bytes.get(16) == Some(&b':');
    if !separators_match {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut position = 19;
    let mut milliseconds = 0;
    if bytes.get(position) == Some(&b'.') {
        let fraction = bytes[position + 1..].iter().take_while(|byte| byte.is_ascii_digit()).count();
        if fraction == 0 {
            return None;
        }
        milliseconds = bytes[position + 1..position + 1 + fraction.min(3)]
            .iter()
            .fold(0, |value, digit| value * 10 + i64::from(digit - b'0'));
        milliseconds *= 10_i64.pow(3 - fraction.min(3) as u32);
        position += 1 + fraction;
    }
    let offset_minutes = match &bytes[position..] {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (offset_hours, offset_minutes) = (digits(position + 1..position + 3)?, digits(position + 4..position + 6)?);
            let magnitude = offset_hours * 60 + offset_minutes;
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    let time = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(u64::try_from(seconds * 1_000 + milliseconds).ok()?))?;
    Some(humantime::format_rfc3339_millis(time).to_string())
}

/// 1970 起的毫秒(可有小數)→ UTC、精確到毫秒的 RFC 3339;不是有限的非負數時回 `None`。
pub(crate) fn date_from_unix_milliseconds(milliseconds: f64) -> Option<String> {
    if !milliseconds.is_finite() || milliseconds < 0.0 {
        return None;
    }
    let milliseconds = milliseconds.round();
    let time = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(milliseconds as u64))?;
    Some(humantime::format_rfc3339_millis(time).to_string())
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 西元日期 → 1970-01-01 起的天數(Howard Hinnant 的演算法)。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

// MARK: - 文字

fn is_note_or_skill(part: &TranscriptPart) -> bool {
    matches!(
        part,
        TranscriptPart::Note { .. }
            | TranscriptPart::Skill { .. }
            | TranscriptPart::TaskNotification(_)
            | TranscriptPart::HandBack { .. }
            | TranscriptPart::ShellOutput { .. }
    )
}

pub(crate) fn is_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// 畫出來沒有任何可見文字:只有空白、格式字元(例如 U+200B),或只有內容看不見的 code fence。
fn has_no_visible_text(text: &str) -> bool {
    if is_invisible(text) {
        return true;
    }
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut index = 0;
    while index < lines.len() {
        if is_blank(lines[index]) {
            index += 1;
            continue;
        }
        let Some((fence_character, fence_length)) = code_fence(lines[index]) else {
            return false;
        };
        index += 1;
        let mut body = Vec::new();
        while index < lines.len() {
            let candidate = lines[index].trim_matches(is_horizontal_whitespace);
            index += 1;
            if candidate.chars().count() >= fence_length && candidate.chars().all(|character| character == fence_character) {
                break;
            }
            body.push(lines[index - 1]);
        }
        if !is_invisible(&body.join("\n")) {
            return false;
        }
    }
    true
}

/// 3 個以上反引號或波浪號開頭、縮排不超過 3 格的圍欄;反引號圍欄的資訊字串不能含反引號。
fn code_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.chars().count() - trimmed.chars().count() > 3 {
        return None;
    }
    let first = trimmed.chars().next().filter(|character| *character == '`' || *character == '~')?;
    let length = trimmed.chars().take_while(|character| *character == first).count();
    if length < 3 {
        return None;
    }
    let info = trimmed[length * first.len_utf8()..].trim_matches(is_horizontal_whitespace);
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, length))
}

/// Foundation 的 `CharacterSet.whitespaces`:Unicode Zs 與 tab。
fn is_horizontal_whitespace(character: char) -> bool {
    matches!(
        character,
        '\t' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

fn is_invisible(text: &str) -> bool {
    text.chars().all(|character| character.is_whitespace() || is_format_character(character))
}

/// Unicode 一般類別 Cf(格式字元)。
fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

fn grapheme_count(text: &str) -> usize {
    text.graphemes(true).count()
}

fn grapheme_prefix(text: &str, limit: usize) -> &str {
    text.grapheme_indices(true).nth(limit).map_or(text, |(end, _)| &text[..end])
}

/// 超過 `limit` 個字時截斷並加上「…」。
pub(crate) fn truncated(text: &str, limit: usize) -> String {
    if grapheme_count(text) > limit {
        format!("{}…", grapheme_prefix(text, limit))
    } else {
        text.to_owned()
    }
}

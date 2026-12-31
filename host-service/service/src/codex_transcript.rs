//! Codex rollout(`rollout-<時間>-<session id>.jsonl`)逐行解析成訊息(行為規格 §4.2,raychiutw/purrdr.host#137)。
//!
//! 規則與 app 的 `CodexTranscriptParser` 相同，兩端共用 `protocol/agent-transcript-cases.json`。
//! 只有 `response_item` 成為訊息;`event_msg` 是同一輪的重複，只取圖片生成結束的存檔路徑與使用者以 `!` 執行的指令。
//! 訊息中認不得的內容區塊保留原文(`Unrecognized`,只適用主機服務，purrdr.ios#ADR-0018)。

use serde_json::{Map, Value};

use crate::claude_transcript::{
    AgentFileOrigin, AgentFileReference, INPUT_PREVIEW_LIMIT, Role, TranscriptMessage, TranscriptPart, file_path, input_preview, is_absolute, shell_text,
    tool_result_excerpt, unrecognized,
};
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::question_result::{QuestionAnswer, QuestionOutcome};
use crate::transcript_json::{normalized_date, object_array, stable_id, string, truncated};

/// 解析一行。看不懂的行回空陣列。
pub fn messages(line: &str) -> Vec<TranscriptMessage> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(payload) = object.get("payload").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(kind) = string(payload, "type") else {
        return Vec::new();
    };
    let timestamp = string(&object, "timestamp").unwrap_or_default();
    // 跨視窗穩定，也區分稍後重複的相同 prompt(時間不同)。
    let line_hash = stable_id(line);
    let id = format!("codex:{timestamp}:{}", line_hash.trim_start_matches("line-"));
    let message = |role, is_sidechain, parts: Vec<TranscriptPart>| {
        if parts.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptMessage {
                id: id.clone(),
                role,
                date: normalized_date(timestamp),
                is_sidechain,
                parts,
            }]
        }
    };
    let call_id = || string(payload, "call_id").map(str::to_owned);
    match (string(&object, "type"), kind) {
        (Some("event_msg"), "image_generation_end") => message(Role::Assistant, false, generated_image(payload).into_iter().collect()),
        (Some("event_msg"), "item_completed") => {
            let Some((input, output)) = user_shell(payload.get("item")) else {
                return Vec::new();
            };
            let mut messages = message(Role::User, false, vec![input]);
            messages.extend(message(Role::System, false, vec![output]).into_iter().map(|output| TranscriptMessage {
                id: format!("{}:output", output.id),
                ..output
            }));
            messages
        }
        (Some("response_item"), "message") => {
            if string(payload, "channel") == Some("analysis") {
                return Vec::new();
            }
            match string(payload, "role") {
                Some("user") => match question_reply_parts(payload.get("content")) {
                    Some(parts) => message(Role::User, false, parts),
                    None => message(Role::User, false, user_parts(payload)),
                },
                Some("assistant") => message(Role::Assistant, false, assistant_parts(payload.get("content"))),
                _ => Vec::new(),
            }
        }
        (Some("response_item"), "agent_message") => {
            let text = texts(payload.get("content")).join("\n").trim().to_owned();
            if text.is_empty() {
                return Vec::new();
            }
            let author = string(payload, "author").unwrap_or("agent");
            let recipient = string(payload, "recipient").unwrap_or("agent");
            message(
                Role::Assistant,
                true,
                vec![TranscriptPart::Text {
                    text: format!("{author} → {recipient}: {text}"),
                }],
            )
        }
        (Some("response_item"), "function_call" | "custom_tool_call") => {
            let (input, path) = tool_input(payload.get("arguments").or_else(|| payload.get("input")));
            message(
                Role::Assistant,
                false,
                vec![tool_call(call_id(), string(payload, "name").unwrap_or_default(), input, path)],
            )
        }
        (Some("response_item"), "local_shell_call") => {
            let command = payload
                .get("action")
                .and_then(Value::as_object)
                .and_then(|action| strings(action.get("command")))
                .map(|argv| argv.join(" "))
                .unwrap_or_default();
            message(
                Role::Assistant,
                false,
                vec![tool_call(call_id(), "local_shell", truncated(&command, INPUT_PREVIEW_LIMIT), None)],
            )
        }
        (Some("response_item"), "web_search_call") => {
            let query = payload
                .get("action")
                .and_then(Value::as_object)
                .and_then(|action| string(action, "query"))
                .unwrap_or_default();
            let id = call_id().or_else(|| string(payload, "id").map(str::to_owned));
            message(
                Role::Assistant,
                false,
                vec![tool_call(id, "web_search", truncated(query, INPUT_PREVIEW_LIMIT), None)],
            )
        }
        (Some("response_item"), "tool_search_call") => {
            let (input, _) = tool_input(payload.get("arguments").or_else(|| payload.get("query")));
            message(Role::Assistant, false, vec![tool_call(call_id(), "tool_search", input, None)])
        }
        (Some("response_item"), "tool_search_output") => {
            let count = payload.get("tools").and_then(Value::as_array).map_or(0, Vec::len);
            let failed = string(payload, "status") == Some("failed");
            let text = if failed {
                "Tool search failed".to_owned()
            } else {
                format!("Found {count} tools")
            };
            message(
                Role::User,
                false,
                vec![TranscriptPart::ToolResult {
                    call_id: call_id(),
                    text,
                    is_error: failed,
                    answers: None,
                    outcome: None,
                    delegation: None,
                }],
            )
        }
        (Some("response_item"), "image_generation_call") => {
            let prompt = string(payload, "revised_prompt").unwrap_or_default();
            let call = tool_call(
                string(payload, "id").map(str::to_owned),
                "image_generation",
                truncated(prompt, INPUT_PREVIEW_LIMIT),
                None,
            );
            message(Role::Assistant, false, std::iter::once(call).chain(generated_image(payload)).collect())
        }
        (Some("response_item"), "function_call_output" | "custom_tool_call_output") => {
            let text = output_text(payload.get("output"));
            if is_accepted_ack(&text) {
                return Vec::new();
            }
            message(
                Role::User,
                false,
                vec![TranscriptPart::ToolResult {
                    call_id: call_id(),
                    text: tool_result_excerpt(&text),
                    is_error: is_error(&text),
                    answers: None,
                    outcome: None,
                    delegation: None,
                }],
            )
        }
        // 只取摘要;加密內容永不還原。
        (Some("response_item"), "reasoning") => {
            let summary = object_array(payload.get("summary"))
                .into_iter()
                .filter_map(|block| string(block, "text"))
                .collect::<Vec<_>>()
                .join("\n\n");
            let summary = summary.trim();
            if summary.is_empty() {
                Vec::new()
            } else {
                message(Role::Assistant, false, vec![TranscriptPart::Thinking { text: summary.to_owned() }])
            }
        }
        _ => Vec::new(),
    }
}

fn tool_call(id: Option<String>, name: &str, input: String, path: Option<String>) -> TranscriptPart {
    TranscriptPart::ToolCall {
        id,
        name: name.to_owned(),
        input,
        path,
    }
}

/// `saved_path`(或 `savedPath`)的絕對路徑 → 產生的圖片。
fn generated_image(payload: &Map<String, Value>) -> Option<TranscriptPart> {
    let path = payload.get("saved_path").or_else(|| payload.get("savedPath"))?.as_str()?;
    is_absolute(path).then(|| {
        TranscriptPart::AgentFile(AgentFileReference {
            origin: AgentFileOrigin::GeneratedImage,
            path: path.to_owned(),
            snapshot: None,
            byte_count: None,
            media_type: None,
            pixel_size: None,
        })
    })
}

/// content block 的文字:`input_text`、`output_text`、`text`、`summary_text`;字串就是整段。
fn texts(content: Option<&Value>) -> Vec<&str> {
    if let Some(Value::String(text)) = content {
        return vec![text];
    }
    object_array(content)
        .into_iter()
        .filter(|block| is_text_kind(string(block, "type")))
        .filter_map(|block| string(block, "text"))
        .collect()
}

/// assistant 訊息：依原順序，文字區塊各成一段，認不得的區塊保留原文。
fn assistant_parts(content: Option<&Value>) -> Vec<TranscriptPart> {
    if let Some(Value::String(text)) = content {
        return assistant_text(text).map(|text| TranscriptPart::Text { text }).into_iter().collect();
    }
    object_array(content)
        .into_iter()
        .filter_map(|block| {
            if !is_text_kind(string(block, "type")) {
                return Some(unrecognized(block));
            }
            assistant_text(string(block, "text")?).map(|text| TranscriptPart::Text { text })
        })
        .collect()
}

/// 是文字區塊的種類。
fn is_text_kind(kind: Option<&str>) -> bool {
    matches!(kind, Some("input_text" | "output_text" | "text" | "summary_text"))
}

const REPLY_OPEN: &str = "<send_user_message_question_reply>";
const REPLY_CLOSE: &str = "</send_user_message_question_reply>";
/// 非同步提問的工具名稱(Codex 0.178)。
pub(crate) const ASYNC_QUESTION_TOOL: &str = "request_user_input_async";

/// Codex 0.178 非同步提問的回覆(raychiutw/purrdr.host#395):整則訊息(所有文字區塊接起來)被 `<send_user_message_question_reply>` 包住,
/// 內文是 JSON 陣列(`[{answer, question, questionItemId}]`),排成與 AskUserQuestion 結果同形狀的 `ToolResult`(`question_answers`),
/// 不當成使用者說的話。`questionItemId` 是 JSON 字串 `["request_user_input_async","<call id>",<題號>]`,同一個呼叫的答案併成一個片段。
/// 這裡只認答案文字,分不出選項或自行輸入(`selected`);`Transcript` 看得到提問呼叫時再依選項改成 `custom`。
/// 判斷看包裝標籤,不看內文開頭:內文是物件陣列、或壞掉卻含 `questionItemId` 的才是回覆(看不懂回 `unknown` 並記診斷,
/// 認得出呼叫就帶 `callId`);其他(舊格式的純文字回覆、`[draft]` 這類使用者文字)回 `None`,照一般使用者文字。
fn question_reply_parts(content: Option<&Value>) -> Option<Vec<TranscriptPart>> {
    let joined = texts(content).join("\n");
    let body = joined.trim().strip_prefix(REPLY_OPEN)?.strip_suffix(REPLY_CLOSE)?.trim();
    let items = match serde_json::from_str::<Value>(body) {
        Ok(Value::Array(items)) if !items.is_empty() && items.iter().all(Value::is_object) => items,
        _ if body.contains("questionItemId") => return Some(vec![unknown_reply(None)]),
        _ => return None,
    };
    let call_of = |item: &Value| item.get("questionItemId").and_then(Value::as_str).and_then(question_item_call_id);
    let mut groups: Vec<(Option<String>, Vec<QuestionAnswer>)> = Vec::new();
    for item in &items {
        let (Some(answer), Some(question)) = (item.get("answer").and_then(Value::as_str), item.get("question").and_then(Value::as_str)) else {
            return Some(vec![unknown_reply(items.iter().find_map(call_of))]);
        };
        let call_id = call_of(item);
        let entry = QuestionAnswer {
            question: question.to_owned(),
            selected: vec![answer.to_owned()],
            custom: None,
        };
        match groups.iter_mut().find(|(id, _)| *id == call_id) {
            Some((_, answers)) => answers.push(entry),
            None => groups.push((call_id, vec![entry])),
        }
    }
    Some(
        groups
            .into_iter()
            .map(|(call_id, answers)| TranscriptPart::ToolResult {
                call_id,
                text: answers.iter().map(|answer| answer.selected.join(", ")).collect::<Vec<_>>().join("\n"),
                is_error: false,
                answers: Some(answers),
                outcome: Some(QuestionOutcome::Answered),
                delegation: None,
            })
            .collect(),
    )
}

/// 看不懂的回覆:`unknown`、不帶 answers,記診斷(只記類別)。
fn unknown_reply(call_id: Option<String>) -> TranscriptPart {
    note_unknown(Interpretation::QuestionResult, None);
    TranscriptPart::ToolResult {
        call_id,
        text: String::new(),
        is_error: false,
        answers: None,
        outcome: Some(QuestionOutcome::Unknown),
        delegation: None,
    }
}

/// 提問工具立刻回的 `{"accepted":true}`:沒有任何資訊,不送成 toolResult(一個呼叫只有一個結果,答案回來才是唯一結果)。
fn is_accepted_ack(output: &str) -> bool {
    serde_json::from_str::<Value>(output.trim()).is_ok_and(|value| value == serde_json::json!({"accepted": true}))
}

/// `["request_user_input_async","<call id>",0]` 的 call id。
fn question_item_call_id(item_id: &str) -> Option<String> {
    let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(item_id) else {
        return None;
    };
    (parts.first().and_then(Value::as_str) == Some(ASYNC_QUESTION_TOOL))
        .then(|| parts.get(1).and_then(Value::as_str).map(str::to_owned))
        .flatten()
}

/// 使用者以 `!` 執行的指令與輸出。Codex 另外寫給模型看的 `<user_shell_command>` 是同一次的重複，也可能截斷過，不用。
fn user_shell(item: Option<&Value>) -> Option<(TranscriptPart, TranscriptPart)> {
    let item = item?.as_object()?;
    if string(item, "type") != Some("CommandExecution") || string(item, "source") != Some("user_shell") {
        return None;
    }
    let command = strings(item.get("command"))?.last()?.trim();
    if command.is_empty() {
        return None;
    }
    let (stdout, is_truncated) = shell_text(string(item, "aggregated_output").unwrap_or_default());
    let output = TranscriptPart::ShellOutput {
        stdout,
        stderr: String::new(),
        is_truncated,
        exit_code: item.get("exit_code").and_then(Value::as_i64),
    };
    Some((TranscriptPart::ShellInput { command: command.to_owned() }, output))
}

/// Codex 記明是使用者打的(`user.text`)`<user_shell_command>` 文字，不是它自己加的標記。
fn typed_shell_markers(payload: &Map<String, Value>) -> Vec<&str> {
    let kinds = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|metadata| strings(metadata.get("content_item_kinds")))
        .unwrap_or_default();
    object_array(payload.get("content"))
        .into_iter()
        .zip(kinds)
        .filter(|(_, kind)| *kind == "user.text")
        .filter_map(|(block, _)| string(block, "text"))
        .filter(|text| text.trim_start().starts_with("<user_shell_command>"))
        .collect()
}

/// 使用者訊息：文字合成一段，接著認不得的區塊(保留原文),圖片數最後。
fn user_parts(payload: &Map<String, Value>) -> Vec<TranscriptPart> {
    let content = payload.get("content");
    let blocks = object_array(content);
    let images = blocks.iter().filter(|block| string(block, "type") == Some("input_image")).count();
    let typed = typed_shell_markers(payload);
    let text = texts(content)
        .into_iter()
        .filter_map(|text| {
            if typed.contains(&text) {
                Some(text.trim().to_owned())
            } else {
                user_text(text)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(TranscriptPart::Text { text });
    }
    parts.extend(
        blocks
            .into_iter()
            .filter(|block| !is_text_kind(string(block, "type")) && string(block, "type") != Some("input_image"))
            .map(unrecognized),
    );
    if images > 0 {
        parts.push(TranscriptPart::Images { count: images });
    }
    parts
}

/// 使用者文字清理(§4.2):AGENTS.md 整段是 harness;移除 permissions 區塊與圖片參照;
/// 單一問題回覆顯示其內容;剝掉開頭的 harness 元素。
fn user_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("# AGENTS.md instructions") || is_image_reference(trimmed) {
        return None;
    }
    let mut text = remove_blocks(trimmed, "<permissions instructions>", "</permissions instructions>");
    text = remove_image_references(&text);
    let candidate = text.trim();
    if candidate.len() >= REPLY_OPEN.len() + REPLY_CLOSE.len() && candidate.starts_with(REPLY_OPEN) && candidate.ends_with(REPLY_CLOSE) {
        text = candidate[REPLY_OPEN.len()..candidate.len() - REPLY_CLOSE.len()].to_owned();
    }
    // 開頭的 harness 元素：標籤名含 `_` 或 `-`,或是 `heartbeat`。
    loop {
        let head = text.trim();
        let Some(tag) = leading_tag(head) else {
            break;
        };
        if !(tag.contains('_') || tag.contains('-') || tag == "heartbeat") {
            break;
        }
        let closing = format!("</{tag}>");
        let Some(close) = head.find(&closing) else {
            break;
        };
        text = head[close + closing.len()..].to_owned();
    }
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// 整段是 `<image…>`(中間沒有 `>`)或 `</image>`。
fn is_image_reference(text: &str) -> bool {
    text == "</image>"
        || text
            .strip_prefix("<image")
            .and_then(|rest| rest.strip_suffix('>'))
            .is_some_and(|middle| !middle.contains('>'))
}

/// 由左而右移除每個 `<image name=…>` 與 `</image>`。
fn remove_image_references(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        result += &rest[..start];
        let candidate = &rest[start..];
        let matched = if candidate.starts_with("<image name=") {
            candidate.find('>').map(|close| close + 1)
        } else if candidate.starts_with("</image>") {
            Some("</image>".len())
        } else {
            None
        };
        match matched {
            Some(length) => rest = &candidate[length..],
            None => {
                result.push('<');
                rest = &candidate[1..];
            }
        }
    }
    result + rest
}

/// 移除每個 `open…close`(取最近的 close);沒有 close 的 open 保留。
fn remove_blocks(text: &str, open: &str, close: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let Some(end) = rest[start + open.len()..].find(close) else {
            break;
        };
        result += &rest[..start];
        rest = &rest[start + open.len() + end + close.len()..];
    }
    result + rest
}

/// 開頭 `<name 屬性…>` 的標籤名:ASCII 字母開頭，接著字母、數字、`_`、`-`,之後到 `>` 之前可有任何字。
fn leading_tag(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('<')?;
    if !rest.starts_with(|character: char| character.is_ascii_alphabetic()) {
        return None;
    }
    let name_length = rest
        .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_' || character == '-'))
        .unwrap_or(rest.len());
    rest[name_length..].contains('>').then(|| &rest[..name_length])
}

/// assistant 文字去掉 `<oai-mem-citation>…</oai-mem-citation>`(含結尾未閉合的)。
fn assistant_text(raw: &str) -> Option<String> {
    const OPEN: &str = "<oai-mem-citation>";
    let mut text = remove_blocks(raw, OPEN, "</oai-mem-citation>");
    if let Some(start) = text.find(OPEN) {
        text.truncate(start);
    }
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// 工具輸入：多半是 JSON 字串;argv 的 `command` 以空白連接(`sh -c <腳本>` 只顯示腳本)。
/// 不是 JSON 物件的文字原樣顯示，`apply_patch` 取第一個 `*** Add/Update/Delete File:` 當路徑。
fn tool_input(value: Option<&Value>) -> (String, Option<String>) {
    let mut arguments = match value {
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(arguments)) => arguments,
            _ => return (truncated(text, INPUT_PREVIEW_LIMIT), patch_path(text)),
        },
        _ => return (String::new(), None),
    };
    if let Some(argv) = strings(arguments.get("command")) {
        let is_shell = matches!(argv.first().copied(), Some("sh" | "bash" | "zsh" | "/bin/sh" | "/bin/bash" | "/bin/zsh"));
        let command = if argv.len() == 3 && is_shell && matches!(argv[1], "-c" | "-lc") {
            argv[2].to_owned()
        } else {
            argv.join(" ")
        };
        arguments.insert("command".to_owned(), Value::String(command));
    }
    (input_preview(&arguments), file_path(&arguments))
}

fn patch_path(text: &str) -> Option<String> {
    text.match_indices("*** ").find_map(|(start, _)| {
        let rest = &text[start + 4..];
        let after = ["Add", "Update", "Delete"]
            .into_iter()
            .find_map(|verb| rest.strip_prefix(verb)?.strip_prefix(" File: "))?;
        let path = &after[..after.find('\n').unwrap_or(after.len())];
        (!path.is_empty()).then(|| path.to_owned())
    })
}

/// 每個元素都是字串的陣列;否則 `None`。
fn strings(value: Option<&Value>) -> Option<Vec<&str>> {
    value?.as_array()?.iter().map(Value::as_str).collect()
}

/// 結果文字：字串，或 `{content: …}`／content block 陣列。
fn output_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(object)) => output_text(object.get("content")),
        other => texts(other).join("\n"),
    }
}

/// 結果沒有錯誤旗標，從文字判斷：失敗前綴，或第一個 `"exit_code": N`／`Process exited with code N`／`Exit code: N` 的 N 不是 `0`。
fn is_error(text: &str) -> bool {
    let trimmed = text.trim();
    if ["Script failed", "failed to spawn", "aborted by user"]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return true;
    }
    text.char_indices()
        .find_map(|(start, _)| exit_code_at(&text[start..]))
        .is_some_and(|code| code != "0")
}

/// 從開頭比對一種結束碼寫法，回傳碼(含負號)。
fn exit_code_at(text: &str) -> Option<&str> {
    let digits_from = |rest: &str| -> Option<usize> {
        let sign = usize::from(rest.starts_with('-'));
        let digits = rest[sign..].bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then_some(sign + digits)
    };
    let number = if let Some(rest) = text.strip_prefix("\"exit_code\"") {
        rest.trim_start().strip_prefix(':')?.trim_start()
    } else if let Some(rest) = text.strip_prefix("Process exited with code ") {
        rest
    } else {
        text.strip_prefix("Exit code: ")?
    };
    digits_from(number).map(|length| &number[..length])
}

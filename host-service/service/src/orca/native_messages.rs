use serde_json::{Map, Value, json};

use super::messages::{Message, is_silent_reply};
use crate::claude_transcript::{self, InterruptionKind, Role, TranscriptMessage, TranscriptPart, with_full_tool_results};
use crate::message_text::message_text;
use crate::transcript_json::date_from_unix_milliseconds;

const TURN_START: &str = "provider-turn-start";
const TOO_LARGE: &str = "history-item-too-large";
const INTERRUPTED: &str = "Conversation interrupted";

/// 不送給這個 app 的安靜回覆;它寫到一半的內容可能已經送出過。
pub(super) fn is_withheld(row: &Value, agent_messages: bool) -> bool {
    !agent_messages && message(row, true).is_some() && message(row, false).is_none()
}

pub(super) fn message(row: &Value, agent_messages: bool) -> Option<Message> {
    let id = row["id"].as_str()?;
    let blocks = || row["blocks"].as_array().into_iter().flatten().filter_map(Value::as_object);
    let images = blocks().filter(|block| block.get("type").is_some_and(|kind| kind == "image-ref")).count();
    let (role, mut parts) = match row["role"].as_str() {
        Some("user") => (Role::User, parsed("user", blocks().map(user_block))),
        Some("tool") => (Role::User, parsed("user", blocks().map(tool_block))),
        Some("assistant") => (Role::Assistant, parsed("assistant", blocks().map(assistant_block))),
        Some("reasoning") => (
            Role::Assistant,
            blocks().filter_map(|block| Some(TranscriptPart::Thinking { text: text(block)? })).collect(),
        ),
        _ => (Role::System, blocks().filter_map(notice).collect()),
    };
    let is_notice = |part: &TranscriptPart| matches!(part, TranscriptPart::Note { .. } | TranscriptPart::Skill { .. });
    let role = if role == Role::User && !parts.is_empty() && parts.iter().all(is_notice) {
        Role::System
    } else {
        role
    };
    if images > 0 {
        parts.push(TranscriptPart::Images { count: images });
    }
    if parts.is_empty() {
        return None;
    }
    if is_silent_reply(role, &parts) {
        if !agent_messages {
            return None;
        }
        parts = vec![TranscriptPart::Quiet];
    }
    let message = TranscriptMessage {
        id: id.to_owned(),
        role,
        date: row["timestamp"].as_f64().and_then(date_from_unix_milliseconds),
        is_sidechain: false,
        parts,
    };
    Some(Message {
        id: message.id.clone(),
        text: message_text(&message, 0, &|_| None),
    })
}

pub(super) fn is_left_out(row: &Value) -> bool {
    row["blocks"].as_array().into_iter().flatten().any(|block| block["presentation"] == TOO_LARGE)
}

fn parsed(kind: &str, blocks: impl Iterator<Item = Option<Value>>) -> Vec<TranscriptPart> {
    let content: Vec<Value> = blocks.flatten().collect();
    let line = json!({ "type": kind, "uuid": "-", "message": { "role": kind, "content": content } }).to_string();
    let messages = with_full_tool_results(|| claude_transcript::messages(&line));
    messages.into_iter().flat_map(|message| message.parts).collect()
}

fn text(block: &Map<String, Value>) -> Option<String> {
    let is_text = block.get("type").is_some_and(|kind| kind == "text");
    let text = block.get("text").and_then(Value::as_str).filter(|text| is_text && !text.trim().is_empty())?;
    Some(text.to_owned())
}

fn notice(block: &Map<String, Value>) -> Option<TranscriptPart> {
    if block.get("presentation").is_some_and(|presentation| presentation == TURN_START) {
        return None;
    }
    match text(block) {
        Some(text) if text == INTERRUPTED => Some(TranscriptPart::Interruption {
            kind: InterruptionKind::Stopped,
        }),
        Some(text) => Some(TranscriptPart::Note { text }),
        None if matches!(block.get("type").and_then(Value::as_str), Some("text" | "image-ref")) => None,
        None => Some(claude_transcript::unrecognized(block)),
    }
}

fn user_block(block: &Map<String, Value>) -> Option<Value> {
    match block.get("type").and_then(Value::as_str) {
        Some("image-ref") => None,
        Some("tool-result") => tool_block(block),
        _ => Some(Value::Object(block.clone())),
    }
}

fn tool_block(block: &Map<String, Value>) -> Option<Value> {
    match block.get("type").and_then(Value::as_str) {
        Some("image-ref") => None,
        Some("tool-result") => Some(json!({
            "type": "tool_result",
            "tool_use_id": block.get("callId"),
            "content": block.get("output"),
            "is_error": block.get("isError").is_some_and(|is_error| is_error == true),
        })),
        _ => Some(Value::Object(block.clone())),
    }
}

fn assistant_block(block: &Map<String, Value>) -> Option<Value> {
    match block.get("type").and_then(Value::as_str) {
        Some("image-ref") => None,
        Some("tool-call") => Some(json!({
            "type": "tool_use",
            "id": block.get("callId"),
            "name": block.get("name"),
            "input": input(block.get("input").unwrap_or(&Value::Null)),
        })),
        _ => Some(Value::Object(block.clone())),
    }
}

fn input(given: &Value) -> Value {
    match given {
        Value::Object(_) => given.clone(),
        Value::Null => json!({}),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(fields @ Value::Object(_)) => fields,
            _ => json!({ "command": text }),
        },
        other => json!({ "command": other.to_string() }),
    }
}

use serde_json::{Map, Value, json};

use super::agent_mail::AgentMail;
use super::background_rows;
use super::groups;
use crate::claude_transcript::{
    INPUT_PREVIEW_LIMIT, InterruptionKind, QuestionAnswer, QuestionOutcome, Role, TranscriptMessage, TranscriptPart, file_path, input_preview,
    tool_result_excerpt, unrecognized,
};
use crate::codex_transcript::ASYNC_QUESTION_TOOL;
use crate::message_text::message_text;
use crate::question_result;
use crate::transcript_json::{date_from_unix_milliseconds, truncated};

const RESULT_SUFFIX: &str = "#result";
const STOP_NOTE_PREFIX: &str = "orca:stop%3A";
const STOP_REQUESTED: &str = "Cancellation requested.";

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Message {
    pub id: String,
    pub text: String,
}

pub(super) fn messages(item: &Value, agent_messages: bool) -> Vec<Message> {
    let Some(id) = item["itemId"].as_str() else { return Vec::new() };
    let body = &item["body"];
    let message = |id: String, role, parts| (id, role, parts);
    let shown = match body["kind"].as_str() {
        Some("turn" | "approval") => Vec::new(),
        Some("message") => {
            let (role, mut parts) = match AgentMail::of_message(body) {
                Some(mail) => {
                    let mut parts = mail.parts(agent_messages);
                    parts.extend(images_of(body));
                    (Role::System, parts)
                }
                None => spoken(id, body),
            };
            if is_silent_reply(role, &parts) {
                if !agent_messages {
                    return Vec::new();
                }
                parts = vec![TranscriptPart::Quiet];
            }
            vec![message(id.to_owned(), role, parts)]
        }
        Some("agent-start" | "agent-handoff") if let Some(mail) = AgentMail::of_creation(body) => {
            vec![message(id.to_owned(), Role::System, mail.parts(agent_messages))]
        }
        Some("tool-call") if body["name"] == question_result::TOOL_NAME => Vec::new(),
        Some("tool-call") => with_result(id, tool_call(id, body), tool_result(id, body)),
        Some("diff") => with_result(id, diff_call(id, body), Some(result(id, bounded(&body["patch"]), false))),
        Some("question") => with_result(id, question_call(id, body), question_answer(id, body)),
        Some("status") if let Some(mail) = AgentMail::of_sent_request(body).filter(|_| agent_messages) => {
            vec![message(id.to_owned(), Role::System, mail.parts(agent_messages))]
        }
        Some("status") => {
            let is_hidden = body["turnLifecycle"].is_object() || body["liveRetryShown"] == true;
            let text = body["text"].as_str().filter(|text| !is_hidden && !text.trim().is_empty());
            let note = text.map(|text| {
                if id.starts_with(STOP_NOTE_PREFIX) && text == STOP_REQUESTED {
                    TranscriptPart::Interruption {
                        kind: InterruptionKind::Stopped,
                    }
                } else {
                    TranscriptPart::Note { text: text.to_owned() }
                }
            });
            vec![message(id.to_owned(), Role::System, note.into_iter().collect())]
        }
        _ => vec![message(id.to_owned(), Role::System, body.as_object().map(unrecognized).into_iter().collect())],
    };
    let date = item["observedAt"].as_f64().and_then(date_from_unix_milliseconds);
    let is_sidechain = item["agentId"].is_string();
    shown
        .into_iter()
        .filter(|(_, _, parts)| !parts.is_empty())
        .map(|(id, role, parts)| {
            let message = TranscriptMessage {
                id: id.clone(),
                role,
                date: date.clone(),
                is_sidechain,
                parts,
            };
            Message {
                id,
                text: message_text(&message, 0, &|_| None),
            }
        })
        .collect()
}

pub(super) fn message_ids(item_id: &str) -> [String; 2] {
    [item_id.to_owned(), format!("{item_id}{RESULT_SUFFIX}")]
}

fn with_result(id: &str, call: TranscriptPart, result: Option<TranscriptPart>) -> Vec<(String, Role, Vec<TranscriptPart>)> {
    let [call_id, result_id] = message_ids(id);
    let mut shown = vec![(call_id, Role::Assistant, vec![call])];
    shown.extend(result.map(|result| (result_id, Role::User, vec![result])));
    shown
}

fn spoken(id: &str, body: &Value) -> (Role, Vec<TranscriptPart>) {
    let role = body["role"].as_str();
    let blocks = body["blocks"].as_array().map_or(&[][..], Vec::as_slice);
    let mut told = background_rows::Told::by(blocks);
    let mut parts = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                let text = block["text"].as_str().unwrap_or_default();
                let has_images = blocks.iter().any(|block| block["type"] == "image-ref");
                let own_words = groups::own_words(text, has_images).filter(|_| role == Some("user"));
                let text = own_words.unwrap_or(text).to_owned();
                if !text.trim().is_empty() {
                    parts.push(match role {
                        Some("reasoning") => TranscriptPart::Thinking { text },
                        Some("system") => TranscriptPart::Note { text },
                        _ => TranscriptPart::Text { text },
                    });
                }
            }
            Some("image-ref") => {}
            _ => match (async_questions(block), background_rows::sentence(block)) {
                (Some(questions), _) => parts.push(asked(&call_id(id, block), &questions)),
                (None, Some(text)) if told.already_says(&text) => {}
                (None, Some(text)) => parts.push(TranscriptPart::Note { text }),
                (None, None) => parts.extend(block.as_object().map(unrecognized)),
            },
        }
    }
    parts.extend(images_of(body));
    let role = match role {
        Some("user") => Role::User,
        Some("assistant" | "reasoning" | "tool") => Role::Assistant,
        _ => Role::System,
    };
    (role, parts)
}

/// 整則回覆就是 `NO_REPLY`(可帶 Markdown 修飾):Agent 表示這一輪沒有要說的話。
pub(super) fn is_silent_reply(role: Role, parts: &[TranscriptPart]) -> bool {
    let [TranscriptPart::Text { text }] = parts else { return false };
    let marked = text.trim().trim_start_matches(['`', '*', '_']).strip_prefix("NO_REPLY");
    role == Role::Assistant && marked.is_some_and(|rest| rest.trim_end_matches(['`', '*', '_', '.', '!']).is_empty())
}

/// 不送給這個 app 的安靜回覆;它寫到一半的內容可能已經送出過。
pub(super) fn is_withheld(item: &Value, agent_messages: bool) -> bool {
    let body = &item["body"];
    let id = item["itemId"].as_str().unwrap_or_default();
    let is_reply = body["kind"] == "message" && body["role"] == "assistant";
    !agent_messages && is_reply && {
        let (role, parts) = spoken(id, body);
        is_silent_reply(role, &parts)
    }
}

fn images_of(body: &Value) -> Option<TranscriptPart> {
    let blocks = body["blocks"].as_array().into_iter().flatten();
    let count = blocks.filter(|block| block["type"] == "image-ref").count();
    (count > 0).then_some(TranscriptPart::Images { count })
}

fn call_id(id: &str, body: &Value) -> String {
    body["callId"].as_str().unwrap_or(id).to_owned()
}

fn tool_call(id: &str, body: &Value) -> TranscriptPart {
    let input = &body["input"];
    TranscriptPart::ToolCall {
        id: Some(call_id(id, body)),
        name: body["name"].as_str().unwrap_or_default().to_owned(),
        input: match input {
            Value::Object(fields) => input_preview(fields),
            Value::String(text) => truncated(text, INPUT_PREVIEW_LIMIT),
            Value::Null => String::new(),
            other => truncated(&other.to_string(), INPUT_PREVIEW_LIMIT),
        },
        path: input.as_object().and_then(file_path),
    }
}

fn tool_result(id: &str, body: &Value) -> Option<TranscriptPart> {
    let is_finished = body["output"].is_object() || matches!(body["state"].as_str(), Some("completed" | "failed"));
    is_finished.then(|| result(&call_id(id, body), bounded(&body["output"]), body["state"] == "failed"))
}

fn diff_call(id: &str, body: &Value) -> TranscriptPart {
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    TranscriptPart::ToolCall {
        id: Some(id.to_owned()),
        name: "Diff".to_owned(),
        input: path.clone(),
        path: Some(path),
    }
}

fn result(call_id: &str, text: String, is_error: bool) -> TranscriptPart {
    TranscriptPart::ToolResult {
        call_id: Some(call_id.to_owned()),
        text,
        is_error,
        answers: None,
        outcome: None,
        delegation: None,
    }
}

fn bounded(payload: &Value) -> String {
    let head = payload["head"].as_str().unwrap_or_default();
    if payload["truncated"] == true {
        tool_result_excerpt(&format!("{head}…"))
    } else {
        tool_result_excerpt(head)
    }
}

fn questions(body: &Value) -> Vec<Value> {
    match body["questions"].as_array() {
        Some(questions) if !questions.is_empty() => questions.clone(),
        _ => vec![body.clone()],
    }
}

/// Codex 不停下來等答案的提問(`request_user_input_async`),排成 Orca 其他提問的樣子。題號就是識別碼;有一題讀不懂就是 `None`。
pub(super) fn async_questions(block: &Value) -> Option<Vec<Value>> {
    if block["type"] != "tool-call" || block["name"] != ASYNC_QUESTION_TOOL {
        return None;
    }
    let asked = block["input"]["questions"].as_array().filter(|asked| !asked.is_empty())?;
    let questions = asked.iter().zip(0..).map(|(question, number)| {
        let options = question["options"].as_array().into_iter().flatten().zip(0..);
        let options = options.map(|(label, choice)| Some(json!({ "id": format!("{number}:{choice}"), "label": label.as_str()? })));
        let id = number.to_string();
        Some(json!({ "id": id, "freeTextQuestionId": id, "question": question["title"].as_str()?, "options": options.collect::<Option<Vec<_>>>()? }))
    });
    questions.collect()
}

fn question_call(id: &str, body: &Value) -> TranscriptPart {
    asked(id, &questions(body))
}

fn asked(id: &str, questions: &[Value]) -> TranscriptPart {
    let asked = questions
        .iter()
        .map(|question| {
            let options = question["options"].as_array().into_iter().flatten();
            let options = options.map(|option| {
                let mut shown = Map::new();
                shown.insert("label".to_owned(), option["label"].clone());
                if option["description"].is_string() {
                    shown.insert("description".to_owned(), option["description"].clone());
                }
                Value::Object(shown)
            });
            json!({
                "question": question["question"],
                "header": question["header"].as_str().unwrap_or_default(),
                "multiSelect": question["multiSelect"] == true,
                "options": options.collect::<Vec<_>>(),
            })
        })
        .collect();
    let input = Map::from_iter([("questions".to_owned(), Value::Array(asked))]);
    TranscriptPart::ToolCall {
        id: Some(id.to_owned()),
        name: question_result::TOOL_NAME.to_owned(),
        input: input_preview(&input),
        path: None,
    }
}

fn question_answer(id: &str, body: &Value) -> Option<TranscriptPart> {
    let resolution = &body["resolution"];
    let (outcome, answers) = match resolution["state"].as_str() {
        Some("resolved") => match answers(body) {
            Some(answers) => (QuestionOutcome::Answered, Some(answers)),
            None => (QuestionOutcome::Unknown, None),
        },
        Some("cancelled") => (QuestionOutcome::Declined, None),
        _ => return None,
    };
    let chosen = answers.iter().flatten().flat_map(|answer| answer.selected.iter().chain(&answer.custom));
    Some(TranscriptPart::ToolResult {
        call_id: Some(id.to_owned()),
        text: chosen.cloned().collect::<Vec<_>>().join("\n"),
        is_error: false,
        answers,
        outcome: Some(outcome),
        delegation: None,
    })
}

fn answers(body: &Value) -> Option<Vec<QuestionAnswer>> {
    let given = body["resolution"]["answers"].as_array()?;
    let questions = questions(body);
    given
        .iter()
        .map(|answer| {
            let question = questions
                .iter()
                .find(|question| question["id"] == answer["questionId"])
                .or_else(|| questions.first().filter(|_| questions.len() == 1))?;
            let label = |id: &Value| {
                let mut options = question["options"].as_array().into_iter().flatten();
                let option = options.find(|option| option["id"] == *id)?;
                option["label"].as_str().map(str::to_owned)
            };
            Some(QuestionAnswer {
                question: question["question"].as_str()?.to_owned(),
                selected: answer["optionIds"].as_array().into_iter().flatten().map(label).collect::<Option<_>>()?,
                custom: answer["other"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::calls::{CallFailure, OrcaCalls, Reply};
use super::messages::async_questions;
use crate::agent_source::{RequestContent, SourceOption, SourceQuestion, SourceQuestionOption, SourceRequest};
use crate::protocol::PermissionOptionSemantic;

const UNKNOWN_VERSION: &str = "00000000-0000-4000-8000-000000000000";
const MAX_RESTARTS: usize = 5;
const MAX_REQUESTS_BYTES: usize = 8 * 1024 * 1024;
const CUT_BY_ORCA: &str = "[Orca: output truncated";
const CUT_DETAIL_UNITS: usize = 4000;
const PLAN_TOOL: &str = "ExitPlanMode";
const ONLY_QUESTION: &str = "q1";
const MAX_QUESTIONS: usize = 4;

/// 這個對話現在可以回答的請求;`awaited` 是等著下一則訊息當答案的那個提問。
pub(super) async fn read(calls: &OrcaCalls, session_id: &str, awaited: Option<&str>) -> Result<Vec<SourceRequest>, CallFailure> {
    let mut requests: Vec<SourceRequest> = pending(calls, session_id).await?.iter().filter_map(shown).collect();
    if let Some(awaited) = awaited {
        match item(calls, session_id, awaited).await {
            Ok(item) => requests.extend(answered_by_message(&item)),
            Err(CallFailure::Refused(_)) => {}
            Err(failure) => return Err(failure),
        }
    }
    Ok(requests)
}

pub(super) async fn item(calls: &OrcaCalls, session_id: &str, id: &str) -> Reply {
    let params = json!({ "sessionId": session_id, "itemId": id });
    let mut result = calls.call("agentSession.item", params).await?;
    result.get_mut("item").map(Value::take).ok_or(CallFailure::NoAnswer)
}

pub(super) async fn pending(calls: &OrcaCalls, session_id: &str) -> Result<Vec<Value>, CallFailure> {
    let mut version = UNKNOWN_VERSION.to_owned();
    let (mut text, mut cursor, mut restarts) = (String::new(), 0, 0);
    loop {
        let params = json!({ "sessionId": session_id, "version": version, "cursor": cursor });
        let piece = calls.call("agentSession.currentRequests", params).await?;
        let marker = &piece["marker"];
        let current = marker["version"].as_str().filter(|_| marker["sessionId"] == session_id);
        let current = current.ok_or(CallFailure::NoAnswer)?;
        if piece["restart"] == true {
            restarts += 1;
            if restarts > MAX_RESTARTS {
                return Err(CallFailure::NoAnswer);
            }
            current.clone_into(&mut version);
            text.clear();
            cursor = 0;
            continue;
        }
        text.push_str(piece["json"].as_str().filter(|_| current == version).ok_or(CallFailure::NoAnswer)?);
        match &piece["nextCursor"] {
            Value::Null => return serde_json::from_str(&text).map_err(|_| CallFailure::NoAnswer),
            next => {
                let next = next.as_u64().filter(|next| *next > cursor && text.len() <= MAX_REQUESTS_BYTES);
                cursor = next.ok_or(CallFailure::NoAnswer)?;
            }
        }
    }
}

pub(super) fn shown(item: &Value) -> Option<SourceRequest> {
    let body = &item["body"];
    if body["resolution"]["state"] != "pending" {
        return None;
    }
    let content = match body["kind"].as_str()? {
        "approval" => approval(body)?,
        "question" => RequestContent::Question { questions: questions(body)? },
        _ => return None,
    };
    request(item, content)
}

/// 下一則訊息就是答案的提問;整則訊息要剛好問一次。
pub(super) fn answered_by_message(item: &Value) -> Option<SourceRequest> {
    let blocks = item["body"]["blocks"].as_array()?;
    let mut asked = blocks.iter().filter(|block| block["type"] == "tool-call");
    let grouped = json!({ "questions": async_questions(asked.next()?)? });
    let questions = questions(&grouped).filter(|_| asked.next().is_none())?;
    request(item, RequestContent::Question { questions })
}

fn request(item: &Value, content: RequestContent) -> Option<SourceRequest> {
    let body = &item["body"];
    if item["shortened"] == true || body["shortened"] == true || is_cut(body) {
        return None;
    }
    Some(SourceRequest {
        key: text(item, "itemId")?.to_owned(),
        revision: item["revision"].as_u64()?.to_string(),
        content,
    })
}

fn is_cut(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains(CUT_BY_ORCA),
        Value::Array(values) => values.iter().any(is_cut),
        Value::Object(fields) => fields.values().any(is_cut),
        _ => false,
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value[field].as_str().filter(|text| !text.trim().is_empty())
}

fn approval(body: &Value) -> Option<RequestContent> {
    let (tool_name, tool_input_json) = match body["subject"]["kind"].as_str() {
        Some("plan") => (PLAN_TOOL, json!({ "plan": text(&body["subject"], "text")? }).to_string()),
        None if body["subject"].is_null() => {
            let detail = text(body, "detail").filter(|detail| !(detail.ends_with('…') && detail.encode_utf16().count() >= CUT_DETAIL_UNITS))?;
            let tool = text(body, "toolName");
            let is_tool_input = tool.is_some() && serde_json::from_str::<Map<String, Value>>(detail).is_ok();
            let asked = if is_tool_input {
                detail.to_owned()
            } else {
                let around = ["description", "decisionReason"].into_iter().filter_map(|field| text(body, field));
                around.chain([detail]).collect::<Vec<_>>().join("\n\n")
            };
            (tool.or_else(|| text(body, "title").map(asked_by_title))?, asked)
        }
        _ => return None,
    };
    let options = options(body)?;
    if options.is_empty() {
        return None;
    }
    let declines_with_words = body["declineFeedback"] == true;
    Some(RequestContent::Permission {
        tool_name: tool_name.to_owned(),
        tool_input_json,
        options: options
            .into_iter()
            .map(|(option, intent)| {
                let (semantic, persistent) = match intent {
                    Some("allow_once") => (PermissionOptionSemantic::Allow, false),
                    Some("allow_always") => (PermissionOptionSemantic::Allow, true),
                    Some("reject_once") => (PermissionOptionSemantic::Deny, false),
                    Some("reject_always") => (PermissionOptionSemantic::Deny, true),
                    _ => (PermissionOptionSemantic::Other, false),
                };
                SourceOption {
                    id: option.id,
                    label: option.label,
                    description: option.description,
                    semantic,
                    persistent,
                    accepts_text: declines_with_words && intent == Some("reject_once"),
                }
            })
            .collect(),
    })
}

/// Orca 的 Codex 核准沒有 `toolName`,工具只看得出在固定的標題裡。
fn asked_by_title(title: &str) -> &str {
    match title {
        "Run a command?" => "Bash",
        "Apply file changes?" => "apply_patch",
        title => title,
    }
}

fn options(asked: &Value) -> Option<Vec<(SourceQuestionOption, Option<&str>)>> {
    let mut ids = HashSet::new();
    let offered = asked["options"].as_array()?.iter().map(|option| {
        let id = text(option, "id").filter(|id| ids.insert(*id))?;
        let shown = SourceQuestionOption {
            id: id.to_owned(),
            label: text(option, "label")?.to_owned(),
            description: text(option, "description").map(str::to_owned),
            preview: text(option, "preview").map(str::to_owned),
            recommended: false,
        };
        Some((shown, option["intent"].as_str()))
    });
    offered.collect()
}

fn questions(body: &Value) -> Option<Vec<SourceQuestion>> {
    let questions = match &body["questions"] {
        Value::Null => {
            let id = text(body, "freeTextQuestionId").unwrap_or(ONLY_QUESTION);
            vec![question(id, body)?]
        }
        grouped => {
            let grouped = grouped.as_array()?.iter().map(|asked| question(text(asked, "id")?, asked));
            grouped.collect::<Option<Vec<_>>>()?
        }
    };
    let ids: HashSet<&str> = questions.iter().map(|question| question.id.as_str()).collect();
    ((1..=MAX_QUESTIONS).contains(&questions.len()) && ids.len() == questions.len()).then_some(questions)
}

fn question(id: &str, asked: &Value) -> Option<SourceQuestion> {
    let options: Vec<SourceQuestionOption> = options(asked)?.into_iter().map(|(option, _)| option).collect();
    let labels: HashSet<&str> = options.iter().map(|option| option.label.as_str()).collect();
    let allow_other = text(asked, "freeTextQuestionId").is_some();
    let is_prefilled = text(&asked["freeTextInput"], "initialValue").is_some();
    if labels.len() != options.len() || is_prefilled || (options.is_empty() && !allow_other) {
        return None;
    }
    Some(SourceQuestion {
        id: id.to_owned(),
        question: text(asked, "question")?.to_owned(),
        header: text(asked, "header").map(str::to_owned),
        options,
        multi_select: asked["multiSelect"] == true,
        allow_other,
    })
}

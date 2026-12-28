use serde_json::{Value, json};

use super::actions::{self, Mutation};
use super::calls::{CallFailure, OrcaCalls};
use super::requests;
use crate::agent_source::{ActFailure, ActResult, Answer, Outcome, QuestionReply, RequestContent, RequestEnd};

const APPROVAL: Mutation = Mutation {
    method: "agentSession.respondToApproval",
    signed_as: "agentSession.respondTo:approval",
};
const QUESTION: Mutation = Mutation {
    method: "agentSession.respondToQuestion",
    signed_as: "agentSession.respondTo:question",
};
const NOT_FOR_US: [&str; 3] = ["invalid_argument", "method_not_found", "method_not_supported"];
const DOES_NOT_FIT: &str = "the answer does not fit this request";
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_KEY_UNITS: usize = 1024;

/// `Unsupported` 是這個 Orca 不收我們的回答,不是這一個請求的問題。
pub(super) async fn answer(calls: &OrcaCalls, session_id: &str, request: &str, revision: &str, answer: &Answer, key: &str) -> ActResult {
    let pending = requests::pending(calls, session_id).await.map_err(|_| ActFailure::Unavailable)?;
    let Some(item) = pending.iter().find(|item| item["itemId"] == request) else {
        let item = item(calls, session_id, request).await.ok_or(ActFailure::Unavailable)?;
        return Err(ended(&item["body"]["resolution"]).unwrap_or(ActFailure::Gone));
    };
    let asked = requests::shown(item).filter(|asked| asked.revision == revision);
    let asked = asked.ok_or(ActFailure::Changed)?;
    let mut fields = json!({ "itemId": request, "expectedRevision": item["revision"] });
    let mutation = put(&mut fields, &asked.content, answer).ok_or_else(|| refused(DOES_NOT_FIT))?;
    match actions::submit(calls, mutation, session_id, fields, key).await {
        Ok(result) if result["ok"] == true => proof(calls, session_id, request, mutation).await,
        Ok(result) => refusal(&result["refusal"]),
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) if NOT_FOR_US.contains(&code.as_str()) => Err(ActFailure::Unsupported),
        Err(CallFailure::Refused(code)) if code == "unauthorized" => Err(refused(&code)),
        Err(CallFailure::Refused(_) | CallFailure::Disconnected | CallFailure::NoAnswer) => Ok(Outcome::Unproven),
    }
}

/// 回答 [`requests::answered_by_message`] 的提問:寫成一則訊息,格式與 Orca 自己的相同。
pub(super) async fn answer_by_message(calls: &OrcaCalls, session_id: &str, request: &str, revision: &str, answer: &Answer, key: &str) -> ActResult {
    let item = item(calls, session_id, request).await.ok_or(ActFailure::Unavailable)?;
    let asked = requests::answered_by_message(&item).filter(|asked| asked.revision == revision);
    let asked = asked.ok_or(ActFailure::Changed)?;
    let text = quoted(&asked.content, answer).ok_or_else(|| refused(DOES_NOT_FIT))?;
    if actions::is_followed_by_message(calls, session_id, &item).await.ok_or(ActFailure::Unavailable)? {
        return Err(ActFailure::AnsweredElsewhere(None));
    }
    actions::steer(calls, session_id, &text, key).await
}

fn quoted(asked: &RequestContent, answer: &Answer) -> Option<String> {
    let (RequestContent::Question { questions }, Answer::Questions(replies)) = (asked, answer) else {
        return None;
    };
    let answered = questions.iter().map(|question| {
        let reply = replies.iter().find(|reply| reply.question == question.id)?;
        let label = |id: &String| question.options.iter().find(|option| option.id == *id).map(|option| option.label.as_str());
        let chosen = reply.options.iter().map(label).collect::<Option<Vec<_>>>()?;
        let given = chosen.into_iter().chain(reply.text.as_deref()).collect::<Vec<_>>().join(", ");
        let lines = question.question.split(['\r', '\n']).filter(|line| !line.is_empty());
        (!given.is_empty()).then(|| format!("> {}\n\n{given}", lines.collect::<Vec<_>>().join(" ")))
    });
    let answered = answered.collect::<Option<Vec<_>>>()?.join("\n\n");
    (answered.len() <= MAX_TEXT_BYTES).then_some(answered)
}

fn refused(reason: &str) -> ActFailure {
    ActFailure::Refused(reason.to_owned())
}

fn put(fields: &mut Value, asked: &RequestContent, answer: &Answer) -> Option<Mutation> {
    match (asked, answer) {
        (RequestContent::Permission { options, .. }, Answer::Option { id, message }) => {
            let option = options.iter().find(|option| option.id == *id)?;
            fields["optionId"] = json!(id);
            if let Some(message) = message {
                fields["feedback"] = json!(option.accepts_text.then_some(message)?);
            }
            Some(APPROVAL)
        }
        (RequestContent::Question { questions }, Answer::Questions(replies)) => {
            let is_whole = replies.len() == questions.len() && questions.iter().all(|question| replies.iter().any(|reply| reply.question == question.id));
            let is_short = replies.iter().flat_map(|reply| &reply.text).all(|text| text.len() <= MAX_TEXT_BYTES);
            fields["answers"] = replies.iter().map(given).collect();
            (is_whole && is_short).then_some(QUESTION)
        }
        _ => None,
    }
}

fn given(reply: &QuestionReply) -> Value {
    let mut given = json!({ "questionId": reply.question, "optionIds": reply.options });
    if let Some(text) = &reply.text {
        given["other"] = json!(text);
    }
    given
}

fn refusal(refusal: &Value) -> ActResult {
    let details = &refusal["details"];
    match (refusal["code"].as_str(), details["reason"].as_str()) {
        (None | Some("agent_session_operation_unknown"), _) => Ok(Outcome::Unproven),
        (Some("agent_session_item_revision_stale" | "agent_session_already_resolved"), _) => Err(ended(&details["resolution"]).unwrap_or(ActFailure::Changed)),
        (_, Some("promptGone" | "promptOwnerEnded")) => Err(ActFailure::Gone),
        (Some(code), _) => Err(refused(refusal["message"].as_str().unwrap_or(code))),
    }
}

fn ended(resolution: &Value) -> Option<ActFailure> {
    match resolution["state"].as_str()? {
        "resolved" => Some(ActFailure::AnsweredElsewhere(previous(resolution))),
        "cancelled" => Some(ActFailure::Gone),
        _ => None,
    }
}

pub(super) async fn request_end(calls: &OrcaCalls, session_id: &str, request: &str) -> Option<RequestEnd> {
    let item = item(calls, session_id, request).await?;
    let resolution = &item["body"]["resolution"];
    match ended(resolution)? {
        ActFailure::AnsweredElsewhere(_) if resolution["resolvedByDevice"]["kind"] == "current" => Some(RequestEnd::AnsweredHere),
        ActFailure::AnsweredElsewhere(_) => Some(RequestEnd::AnsweredElsewhere),
        _ => Some(RequestEnd::Gone),
    }
}

fn previous(resolution: &Value) -> Option<Answer> {
    let owned = |value: &Value| value.as_str().map(str::to_owned);
    let Some(answers) = resolution["answers"].as_array() else {
        return Some(Answer::Option {
            id: owned(&resolution["selectedOptionId"])?,
            message: owned(&resolution["feedback"]),
        });
    };
    let replies = answers.iter().map(|answer| {
        Some(QuestionReply {
            question: owned(&answer["questionId"])?,
            options: answer["optionIds"].as_array()?.iter().map(owned).collect::<Option<_>>()?,
            text: owned(&answer["other"]),
        })
    });
    replies.collect::<Option<_>>().map(Answer::Questions)
}

async fn proof(calls: &OrcaCalls, session_id: &str, request: &str, mutation: Mutation) -> ActResult {
    let Some(item) = item(calls, session_id, request).await else {
        return Ok(Outcome::Accepted);
    };
    let resolution = &item["body"]["resolution"];
    if resolution["resolvedByDevice"]["kind"] == "named" {
        return Err(ActFailure::AnsweredElsewhere(previous(resolution)));
    }
    let undelivered = format!("{request}#delivery");
    let failure = if undelivered.encode_utf16().count() <= MAX_KEY_UNITS {
        self::item(calls, session_id, &format!("orca:{}", uri_component(&undelivered))).await
    } else {
        None
    };
    let is_ours = resolution["state"] == "resolved" && resolution["resolvedByDevice"]["kind"] == "current";
    Ok(match failure {
        Some(Value::Null) if is_ours && (mutation == APPROVAL || resolution["delivered"] == true) => Outcome::Confirmed,
        Some(Value::Null) | None => Outcome::Accepted,
        Some(_) => Outcome::Unproven,
    })
}

async fn item(calls: &OrcaCalls, session_id: &str, id: &str) -> Option<Value> {
    requests::item(calls, session_id, id).await.ok()
}

fn uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

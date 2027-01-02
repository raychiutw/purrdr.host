//! Agent 的提問(Claude 的 `AskUserQuestion`,raychiutw/purrdr.host#151、purrdr.ios#ADR-0020 2026-12-02):
//! 把 `PermissionRequest` hook 的輸入變成 `kind: question` 的請求，並把裝置的回答變成 hook 要輸出的決定。
//!
//! 送出前逐題檢查:Claude 會把缺答案、空字串當成使用者不答，所以不合格的回答在這裡就被拒。
//! 題目與答案只存在記憶體與連線上，不進任何紀錄檔。

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::agent_requests::{Content, Seed};
use crate::claude_hook::input_digest;
use crate::permission_request::PermissionHookRequest;
use crate::protocol::{AgentRequestKind, Question, QuestionAction, QuestionAnswer, QuestionAnswerItem, QuestionContent, QuestionOption};

/// Claude 提問工具的名稱。
pub(crate) const TOOL_NAME: &str = "AskUserQuestion";
/// 逗號加空白:Claude 自己的多選答案也是這樣串起來。
const ANSWER_SEPARATOR: &str = ", ";
const CANCELLED_FROM_PHONE: &str = "The user cancelled the questions from Purrdr on the phone";
const DISCUSS_PREFIX: &str = "The user has not answered yet and wants to discuss the questions first.";

/// 檢查回答用的題目資訊。
#[derive(Debug, Clone)]
pub(crate) struct AskedQuestion {
    pub question: String,
    pub multi_select: bool,
    pub labels: Vec<String>,
}

/// 要交給 hook 的輸出，與裝置回答的各題答案(題目全文, 答案;沒有答案的動作是空的)。
pub(crate) struct Reply {
    pub output: Value,
    pub sent_answers: Vec<(String, String)>,
}

/// hook 輸入是提問就變成請求;不是提問回 `None`，照一般權限請求處理。
/// 提問格式看不懂時仍開提問請求，標明只能到終端機回答(不退成允許／拒絕的權限卡)。
pub(crate) fn seed(request: &PermissionHookRequest) -> Option<Seed> {
    if request.tool_name != TOOL_NAME {
        return None;
    }
    let (questions, content_questions, terminal_only) = match parse_questions(&request.tool_input) {
        Some((questions, content_questions)) => (questions, content_questions, None),
        None => (Vec::new(), readable_questions(&request.tool_input), Some(true)),
    };
    Some(Seed {
        kind: AgentRequestKind::Question,
        pane_id: request.pane_id.clone(),
        session_id: request.session_id.clone(),
        tool_name: request.tool_name.clone(),
        input_digest: input_digest(&request.tool_input),
        permission: None,
        question: Some(QuestionContent {
            questions: content_questions,
            discuss_available: None,
            terminal_only,
        }),
        transcript_path: request.transcript_path.clone(),
        content: Content::Question {
            questions,
            input: request.tool_input.clone(),
        },
    })
}

/// 全部看得懂才回題目;任何一題缺欄位就整個放棄。
fn parse_questions(tool_input: &Value) -> Option<(Vec<AskedQuestion>, Vec<Question>)> {
    let asked = tool_input.get("questions")?.as_array()?;
    if asked.is_empty() {
        return None;
    }
    let mut questions = Vec::new();
    let mut content_questions = Vec::new();
    for entry in asked {
        let text = entry.get("question")?.as_str()?.to_owned();
        let options: Vec<QuestionOption> = entry
            .get("options")?
            .as_array()?
            .iter()
            .map(|option| {
                Some(QuestionOption {
                    label: option.get("label")?.as_str()?.to_owned(),
                    description: option.get("description").and_then(Value::as_str).map(str::to_owned),
                    preview: option.get("preview").and_then(Value::as_str).map(str::to_owned),
                    recommended: None,
                })
            })
            .collect::<Option<_>>()?;
        let multi_select = entry.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
        questions.push(AskedQuestion {
            question: text.clone(),
            multi_select,
            labels: options.iter().map(|option| option.label.clone()).collect(),
        });
        content_questions.push(Question {
            question: text,
            header: entry.get("header").and_then(Value::as_str).map(str::to_owned),
            options,
            multi_select,
            allow_other: None,
        });
    }
    Some((questions, content_questions))
}

/// 看不懂的提問:盡量讓手機看得到在問什麼(只收有題目文字的題,選項只收有標籤的)。
fn readable_questions(tool_input: &Value) -> Vec<Question> {
    let Some(asked) = tool_input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    asked
        .iter()
        .filter_map(|entry| {
            let text = entry.get("question")?.as_str()?.to_owned();
            let options = entry
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| {
                            Some(QuestionOption {
                                label: option.get("label")?.as_str()?.to_owned(),
                                description: option.get("description").and_then(Value::as_str).map(str::to_owned),
                                preview: option.get("preview").and_then(Value::as_str).map(str::to_owned),
                                recommended: None,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Question {
                question: text,
                header: entry.get("header").and_then(Value::as_str).map(str::to_owned),
                options,
                multi_select: entry.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                allow_other: None,
            })
        })
        .collect()
}

/// 回答變成 hook 的輸出;回答不合格時回原因(請求仍在等)。
pub(crate) fn reply(content: &Content, answer: &QuestionAnswer) -> Result<Reply, String> {
    let Content::Question { questions, input } = content else {
        return Err("the request is not a question".to_owned());
    };
    match answer.action {
        QuestionAction::Answer => {
            let sent_answers = complete_answers(questions, &answer.answers)?;
            let mut updated = input.clone();
            let answers: Map<String, Value> = sent_answers.iter().map(|(question, text)| (question.clone(), json!(text))).collect();
            updated["answers"] = Value::Object(answers);
            Ok(Reply {
                output: decision(json!({"behavior": "allow", "updatedInput": updated})),
                sent_answers,
            })
        }
        QuestionAction::Discuss => {
            let picked = partial_answers(questions, &answer.answers)?;
            let mut message = DISCUSS_PREFIX.to_owned();
            if let Some(note) = answer.note.as_deref().map(str::trim).filter(|note| !note.is_empty()) {
                message.push_str(&format!("\nNote from the user: {note}"));
            }
            for (question, picked_text) in picked {
                message.push_str(&format!("\nSelected so far - {question}: {picked_text}"));
            }
            Ok(Reply {
                output: decision(json!({"behavior": "deny", "message": message})),
                sent_answers: Vec::new(),
            })
        }
        QuestionAction::Cancel => Ok(Reply {
            output: decision(json!({"behavior": "deny", "message": CANCELLED_FROM_PHONE, "interrupt": true})),
            sent_answers: Vec::new(),
        }),
        QuestionAction::Unrecognized => Err("action is not recognized".to_owned()),
    }
}

fn decision(decision: Value) -> Value {
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}})
}

/// 每題都要有合格的非空答案。
pub(crate) fn complete_answers(questions: &[AskedQuestion], items: &[QuestionAnswerItem]) -> Result<Vec<(String, String)>, String> {
    if items.len() != questions.len() {
        return Err(format!(
            "answers must have one entry per question ({} expected, {} given)",
            questions.len(),
            items.len()
        ));
    }
    questions
        .iter()
        .zip(items)
        .enumerate()
        .map(|(index, (question, item))| match answer_text(question, item)? {
            Some(text) => Ok((question.question.clone(), text)),
            None => Err(format!("question {} has no answer", index + 1)),
        })
        .collect()
}

/// 先討論:只收有填的題目(可以全空)，填了就要合格。
fn partial_answers(questions: &[AskedQuestion], items: &[QuestionAnswerItem]) -> Result<Vec<(String, String)>, String> {
    if items.len() > questions.len() {
        return Err("answers has more entries than questions".to_owned());
    }
    let mut picked = Vec::new();
    for (question, item) in questions.iter().zip(items) {
        if let Some(text) = answer_text(question, item)? {
            picked.push((question.question.clone(), text));
        }
    }
    Ok(picked)
}

/// 一題的答案文字;沒有任何答案是 `None`，不合格是錯誤。
fn answer_text(question: &AskedQuestion, item: &QuestionAnswerItem) -> Result<Option<String>, String> {
    let labels = item.selected.as_deref().unwrap_or_default();
    let text = item.text.as_deref().map(str::trim).filter(|text| !text.is_empty());
    if let Some(unknown) = labels.iter().find(|label| !question.labels.contains(label)) {
        return Err(format!("\"{unknown}\" is not an option of the question"));
    }
    let distinct: HashSet<&String> = labels.iter().collect();
    if distinct.len() != labels.len() {
        return Err("an option was selected twice".to_owned());
    }
    let picks = labels.len() + usize::from(text.is_some());
    if picks == 0 {
        return Ok(None);
    }
    if !question.multi_select && picks > 1 {
        return Err("a single-select question takes one option or one custom text".to_owned());
    }
    let mut parts: Vec<&str> = labels.iter().map(String::as_str).collect();
    parts.extend(text);
    Ok(Some(parts.join(ANSWER_SEPARATOR)))
}

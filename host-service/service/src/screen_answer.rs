//! 把裝置對畫面來源請求的回答(`permission.answer`、`question.answer`)變成要送給 Pane 的內容(raychiutw/purrdr.host#346)。
//!
//! 只做決定、不碰 herdr:選哪個選項、要不要輸入文字、回答不合格的原因;送鍵與確認在 `screen_requests.rs`。

use crate::agent_requests::AnswerFailure;
use crate::permission_request::{MAX_DENY_MESSAGE_CHARS, check_deny_message};
use crate::protocol::{PermissionDecision, PermissionOptionSemantic, QuestionAction, QuestionAnswer};
use crate::screen_prompt::{ScreenOption, ScreenState};

/// 回答送出的內容:按鍵;之後有文字就輸入文字;`submit` 再按 Enter(要接文字的選項:選了之後停在輸入框,Enter 才送出)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub keys: Vec<String>,
    pub text: Option<String>,
    pub submit: bool,
}

fn invalid(reason: &str) -> AnswerFailure {
    AnswerFailure::Invalid(reason.to_owned())
}

/// 要輸入進 Pane 的文字:去掉前後空白,不能有換行等控制字元(會提早送出或操作 TUI),長度有上限;空白回 `None`。
fn typed_text(text: Option<&str>) -> Result<Option<String>, AnswerFailure> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().any(char::is_control) {
        return Err(invalid("text must not contain control characters"));
    }
    if text.chars().count() > MAX_DENY_MESSAGE_CHARS {
        return Err(invalid(&format!("text is too long (at most {MAX_DENY_MESSAGE_CHARS} characters)")));
    }
    Ok(Some(text.to_owned()))
}

/// 選這個選項的計畫:要接文字的選項選了之後停在輸入框,所以一律再按 Enter(沒有文字就是空回答)。
fn plan_for(option: &ScreenOption, text: Option<String>) -> Result<Plan, AnswerFailure> {
    let keys = option.select_keys().ok_or(AnswerFailure::TerminalOnly)?;
    Ok(Plan {
        keys,
        submit: option.accepts_text,
        text: text.filter(|_| option.accepts_text),
    })
}

pub(crate) fn option_plan(state: &ScreenState, index: usize, text: Option<&str>) -> Result<Plan, AnswerFailure> {
    let option = state.options.get(index).ok_or_else(|| invalid("the selected option does not exist"))?;
    plan_for(option, typed_text(text)?)
}

/// 回答權限請求:回送鍵計畫,與「訊息有沒有送到」(帶了訊息才有值:選到的選項能輸入文字才是 true)。
pub(crate) fn permission_plan(
    state: &ScreenState,
    decision: PermissionDecision,
    option_index: Option<i64>,
    message: Option<&str>,
) -> Result<(Plan, Option<bool>), AnswerFailure> {
    check_deny_message(decision, message).map_err(AnswerFailure::Invalid)?;
    let answerable = |option: &&ScreenOption| option.keys.is_some() && !option.persistent;
    let chosen = match decision {
        PermissionDecision::AllowOnce => state
            .options
            .iter()
            .filter(answerable)
            .find(|option| option.semantic == PermissionOptionSemantic::Allow),
        PermissionDecision::Deny => {
            let denies = || {
                state
                    .options
                    .iter()
                    .filter(answerable)
                    .filter(|option| option.semantic == PermissionOptionSemantic::Deny)
            };
            let wants_text = message.is_some_and(|message| !message.trim().is_empty());
            denies().find(|option| option.accepts_text == wants_text).or_else(|| denies().next())
        }
        PermissionDecision::ClaudeOption => {
            let index = option_index.ok_or_else(|| invalid("option_index is required for claude_option"))?;
            Some(
                usize::try_from(index)
                    .ok()
                    .and_then(|index| state.options.get(index))
                    .ok_or_else(|| invalid("option_index is out of range"))?,
            )
        }
        PermissionDecision::Unrecognized => return Err(invalid("decision is not recognized")),
    };
    let option = chosen.ok_or_else(|| invalid("the screen has no option for this decision"))?;
    // 訊息只在拒絕與 claude_option 時用;選到的選項不能輸入文字就照樣選它,訊息沒送到(`message_delivered: false`)。
    let reason = if matches!(decision, PermissionDecision::Deny | PermissionDecision::ClaudeOption) {
        typed_text(message)?
    } else {
        None
    };
    let delivered = reason.as_ref().map(|_| option.accepts_text);
    Ok((plan_for(option, reason)?, delivered))
}

/// 回答提問:題目只有畫面上這一題;選項以 label 指定,自訂文字走能接文字的選項(「Type something.」);cancel 是 Esc。
pub(crate) fn question_plan(state: &ScreenState, request: &QuestionAnswer) -> Result<Plan, AnswerFailure> {
    if state.options.iter().all(|option| option.keys.is_none()) {
        return Err(AnswerFailure::TerminalOnly);
    }
    match request.action {
        QuestionAction::Cancel => {
            if state.agent.and_then(crate::agent_kind::AgentKind::screen_answers).is_none() {
                return Err(AnswerFailure::TerminalOnly);
            }
            Ok(Plan {
                keys: vec!["esc".to_owned()],
                text: None,
                submit: false,
            })
        }
        QuestionAction::Answer => {
            let [item] = request.answers.as_slice() else {
                return Err(invalid("the screen asks one question; answers must have exactly one item"));
            };
            let selected = item.selected.as_deref().unwrap_or_default();
            let text = typed_text(item.text.as_deref())?;
            match (selected, text) {
                ([label], None) => {
                    let option = state.asked_option(label).ok_or_else(|| invalid("the selected option does not exist"))?;
                    plan_for(option, None)
                }
                ([], Some(text)) => {
                    let option = state.text_option().ok_or_else(|| invalid("this question does not accept custom text"))?;
                    plan_for(option, Some(text))
                }
                ([], None) => Err(invalid("the answer is empty")),
                _ => Err(invalid("a single-select question takes one option or custom text, not both")),
            }
        }
        QuestionAction::Discuss | QuestionAction::Unrecognized => Err(invalid("this screen cannot discuss; answer or cancel")),
    }
}

use std::time::Duration;

use serde_json::Value;

use crate::agent_requests::{AgentRequests, AnswerFailure, Content};
use crate::antigravity_flow::{self, Unfinished};
use crate::antigravity_question;
use crate::codex_requests;
use crate::herdr_client::Reach;
use crate::herdr_state::HerdrState;
use crate::permission_request;
use crate::protocol::{AgentRequestOutcome, PermissionAnswer, PermissionAnswerOutcome, QuestionActualAnswer, QuestionAnswer, QuestionOutcome};
use crate::question_confirmation::{self, Confirmation};
use crate::question_request;
use crate::screen_answer;
use crate::screen_requests::{Delivery, ScreenRequests};

#[derive(Clone)]
pub(crate) struct AgentAnswers {
    state: HerdrState,
    requests: AgentRequests,
    /// 畫面來源請求的回答(重讀畫面比對、送鍵、確認)。
    screen_requests: ScreenRequests,
    /// 提問回答送出後等對話紀錄結果的上限。
    question_confirmation_wait: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PermissionAnswered {
    /// 只有畫面來源的請求才有(raychiutw/purrdr.host#346);hook 來源省略。
    pub outcome: Option<PermissionAnswerOutcome>,
    pub message_delivered: Option<bool>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct QuestionAnswered {
    pub outcome: QuestionOutcome,
    pub actual_answers: Option<Vec<QuestionActualAnswer>>,
    pub leftover_input: Option<bool>,
}

impl QuestionAnswered {
    fn new(outcome: QuestionOutcome) -> Self {
        QuestionAnswered {
            outcome,
            actual_answers: None,
            leftover_input: None,
        }
    }
}

/// 回答失敗的原因。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AnswerError {
    Rejected(AnswerFailure),
    /// 畫面已經不是請求當時的選單(什麼都沒送)。
    PaneChanged(String),
    /// herdr 讀不到畫面或拒絕送鍵。
    Herdr {
        reason: String,
        reach: Reach,
    },
}

impl AgentAnswers {
    pub fn new(state: HerdrState, requests: AgentRequests, screen_requests: ScreenRequests, question_confirmation_wait: Duration) -> Self {
        AgentAnswers {
            state,
            requests,
            screen_requests,
            question_confirmation_wait,
        }
    }

    pub fn typing_pane(&self, agent_request_id: &str) -> Option<String> {
        self.requests
            .terminal_pane(agent_request_id)
            .or_else(|| self.requests.screen_pane(agent_request_id))
    }

    /// 裝置回答權限請求:先答先贏;請求已結束、識別碼不認得或是舊的就拒絕。
    pub async fn permission(&self, answer: &PermissionAnswer) -> Result<PermissionAnswered, AnswerError> {
        if self.requests.screen_snapshot(&answer.agent_request_id).is_some() {
            return self.screen_permission(answer).await;
        }
        let receipt = self
            .requests
            .answer(&answer.agent_request_id, |content| decision_output(content, answer))
            .map_err(AnswerError::Rejected)?;
        Ok(PermissionAnswered {
            outcome: None,
            message_delivered: codex_requests::reason_delivery(&receipt.content, answer.decision, answer.message.as_deref()).await,
        })
    }

    /// 裝置回答提問:Claude 先交給 hook，Antigravity 由主機兩段送鍵;再以對話紀錄確認結果(出現結果才算採用);
    /// 請求已結束、識別碼不認得或是舊的就拒絕。
    pub async fn question(&self, answer: &QuestionAnswer) -> Result<QuestionAnswered, AnswerError> {
        if self.requests.screen_snapshot(&answer.agent_request_id).is_some() {
            return self.screen_question(answer).await;
        }
        let mut sent_answers = None;
        let mut typing = None;
        let receipt = self
            .requests
            .answer(&answer.agent_request_id, |content| {
                let reply = match content {
                    Content::TerminalQuestion { questions, .. } => {
                        let reply = antigravity_question::reply(questions, answer)?;
                        sent_answers = Some(reply.sent_answers).filter(|sent| !sent.is_empty());
                        typing = Some((reply.plan, questions.clone()));
                        return Ok(Value::Null);
                    }
                    Content::CodexQuestion { .. } => codex_requests::reply(content, answer)?,
                    _ => question_request::reply(content, answer)?,
                };
                sent_answers = Some(reply.sent_answers).filter(|sent| !sent.is_empty());
                Ok(reply.output)
            })
            .map_err(AnswerError::Rejected)?;
        if let Some((plan, questions)) = typing {
            let typed = antigravity_flow::type_plan(self.state.client(), &self.state, &receipt.pane_id, &receipt.session_id, &plan, &questions).await;
            if let Err(Unfinished::NothingSent { method, failure }) = &typed {
                self.requests.abort_answer(&answer.agent_request_id);
                return Err(AnswerError::Herdr {
                    reason: format!("herdr {method} failed: {failure:?}"),
                    reach: Reach::Never,
                });
            }
            if let Err(Unfinished::Stopped(stopped)) = typed {
                self.requests.finish_answer(&answer.agent_request_id, AgentRequestOutcome::Unconfirmed);
                return Ok(QuestionAnswered {
                    leftover_input: stopped.leftover_input.then_some(true),
                    ..QuestionAnswered::new(QuestionOutcome::Unconfirmed)
                });
            }
            self.requests.finish_answer(&answer.agent_request_id, AgentRequestOutcome::Answered);
        }
        let confirmation = if matches!(receipt.content, Content::CodexQuestion { .. }) {
            codex_requests::confirm(receipt, sent_answers, self.question_confirmation_wait).await
        } else {
            question_confirmation::confirm(receipt, sent_answers, self.question_confirmation_wait).await
        };
        Ok(match confirmation {
            Confirmation::Adopted => QuestionAnswered::new(QuestionOutcome::Adopted),
            Confirmation::AnsweredElsewhere(actual) => QuestionAnswered {
                actual_answers: Some(actual.into_iter().map(|(question, answer)| QuestionActualAnswer { question, answer }).collect()),
                ..QuestionAnswered::new(QuestionOutcome::AnsweredElsewhere)
            },
            Confirmation::Gone => QuestionAnswered::new(QuestionOutcome::Gone),
            Confirmation::Unconfirmed => QuestionAnswered::new(QuestionOutcome::Unconfirmed),
        })
    }

    /// 回答畫面來源的核准請求(#346):依選項的語意選一項,主機重讀畫面比對後才送鍵,有期限。
    async fn screen_permission(&self, answer: &PermissionAnswer) -> Result<PermissionAnswered, AnswerError> {
        let mut message_delivered = None;
        let delivery = self
            .screen_requests
            .answer(&answer.agent_request_id, |state| {
                if !state.is_permission {
                    return Err(AnswerFailure::Invalid("the request is not a permission request".to_owned()));
                }
                let (plan, delivered) = screen_answer::permission_plan(state, answer.decision, answer.option_index, answer.message.as_deref())?;
                message_delivered = delivered;
                Ok(plan)
            })
            .await?;
        Ok(PermissionAnswered {
            outcome: Some(match delivery {
                Delivery::Delivered => PermissionAnswerOutcome::Delivered,
                Delivery::TimedOut => PermissionAnswerOutcome::TimedOut,
            }),
            message_delivered,
        })
    }

    /// 回答畫面來源的提問(#346):選項或自訂文字(或取消 = Esc),同樣重讀畫面比對後才送鍵,有期限。
    async fn screen_question(&self, answer: &QuestionAnswer) -> Result<QuestionAnswered, AnswerError> {
        let delivery = self
            .screen_requests
            .answer(&answer.agent_request_id, |state| {
                if state.is_permission {
                    return Err(AnswerFailure::Invalid("the request is not a question".to_owned()));
                }
                screen_answer::question_plan(state, answer)
            })
            .await?;
        Ok(QuestionAnswered::new(match delivery {
            Delivery::Delivered => QuestionOutcome::Adopted,
            Delivery::TimedOut => QuestionOutcome::TimedOut,
        }))
    }
}

/// 回答變成 hook 的輸出(Claude 的 `hookSpecificOutput.decision`、Antigravity 的 `decision`);回答不合格時回原因。
fn decision_output(content: &Content, answer: &PermissionAnswer) -> Result<Value, String> {
    let (decision, message) = (answer.decision, answer.message.as_deref());
    permission_request::check_deny_message(decision, message)?;
    match content {
        Content::Permission { suggestions } => permission_request::claude_decision_output(suggestions, decision, answer.option_index, message),
        Content::AntigravityPermission => permission_request::antigravity_decision_output(decision, message),
        Content::CodexApproval { .. } => codex_requests::decision_output(decision, message),
        Content::Question { .. } | Content::TerminalQuestion { .. } | Content::CodexQuestion { .. } | Content::Screen(_) => {
            Err("the request is not a permission request".to_owned())
        }
    }
}

#[cfg(test)]
mod tests;

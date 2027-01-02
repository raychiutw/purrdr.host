//! Antigravity 提問的流程(raychiutw/purrdr.host#152):從 herdr 狀態發現提問、開請求並盯著它;裝置回答時兩段送鍵並核對畫面。
//!
//! 送鍵規則:先確認畫面是提問框、問的是同一題、勾選和預期一致，才送這一題的選擇鍵與文字;核對選擇結果後最後才送 Enter。
//! 題目被答掉後沒有 Enter 的殘鍵只留在輸入框(帶 Enter 會變成訊息),所以任何對不上都停手、不重送。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::agent_kind::AgentKind;
use crate::agent_requests::{AgentRequests, Content, DEFAULT_WAIT, Seed};
use crate::antigravity_question::{self, Expectation, Input, Plan, QuestionBox, QuestionSteps};
use crate::claude_hook::input_digest;
use crate::herdr_client::{HerdrClient, HerdrFailure, Reach};
use crate::herdr_state::HerdrState;
use crate::pane_guard::{self, GuardFailure};
use crate::protocol::{AgentRequestKind, AgentRequestOutcome, AgentStatus, Question, QuestionContent, QuestionOption};
use crate::transcript::{self, TranscriptEnvironment};

/// 提問工具的名稱(對話紀錄裡的 tool call)。
const TOOL_NAME: &str = "ask_question";
/// blocked 後對話紀錄可能還沒寫好:找不到提問時重試的次數與間隔。
const DETECT_ATTEMPTS: usize = 12;
const DETECT_INTERVAL: Duration = Duration::from_millis(250);
/// 盯著請求有沒有在終端機被答掉的輪詢間隔。
const WATCH_INTERVAL: Duration = Duration::from_millis(200);
/// 送鍵後等畫面變成預期樣子的上限與輪詢間隔(對不上就停手)。
const SCREEN_WAIT: Duration = Duration::from_millis(1000);
const SCREEN_POLL: Duration = Duration::from_millis(40);
/// Write-in 輸入框的提示(去掉空白);下一行起是輸入的文字，再下面是 `enter Submit · esc Back`。
const INPUT_LABEL: &str = "Youranswer:";

/// 發現並盯著 Antigravity 的提問;與觀察者共用 herdr 狀態事件。
#[derive(Clone)]
pub(crate) struct AntigravityQuestions {
    state: HerdrState,
    requests: AgentRequests,
    transcripts: TranscriptEnvironment,
    detecting: Arc<Mutex<HashSet<String>>>,
}

impl AntigravityQuestions {
    pub fn new(state: HerdrState, requests: AgentRequests, transcripts: TranscriptEnvironment) -> Self {
        AntigravityQuestions {
            state,
            requests,
            transcripts,
            detecting: Arc::default(),
        }
    }

    /// herdr 回報這個 pane 的 Agent 狀態變了:blocked 就找提問，離開 blocked 就結束這個 pane 的提問。
    pub fn status_changed(&self, pane_id: &str, status: &str) {
        if status != "blocked" {
            self.requests.close_terminal_questions(pane_id, AgentRequestOutcome::Gone);
            return;
        }
        if self.requests.has_terminal_question(pane_id)
            || !self
                .detecting
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(pane_id.to_owned())
        {
            return;
        }
        let this = self.clone();
        let pane_id = pane_id.to_owned();
        tokio::spawn(async move {
            this.detect_and_watch(&pane_id).await;
            this.detecting.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&pane_id);
        });
    }

    async fn detect_and_watch(&self, pane_id: &str) {
        let Some((transcript_path, session_id, pending)) = self.find_pending(pane_id).await else {
            return;
        };
        let content_questions: Vec<Question> = pending
            .questions
            .iter()
            .map(|question| Question {
                question: question.question.clone(),
                header: None,
                options: question
                    .labels
                    .iter()
                    .map(|label| QuestionOption {
                        label: label.clone(),
                        description: None,
                        preview: None,
                        recommended: None,
                    })
                    .collect(),
                multi_select: question.multi_select,
                allow_other: None,
            })
            .collect();
        let call_step = pending.call_step;
        let Ok(agent_request_id) = self.requests.open_observed(Seed {
            kind: AgentRequestKind::Question,
            pane_id: pane_id.to_owned(),
            session_id,
            tool_name: TOOL_NAME.to_owned(),
            input_digest: input_digest(&json!({})),
            permission: None,
            question: Some(QuestionContent {
                questions: content_questions,
                discuss_available: Some(false),
                terminal_only: pending.terminal_only.then_some(true),
            }),
            transcript_path: transcript_path.to_string_lossy().into_owned(),
            content: Content::TerminalQuestion {
                questions: pending.questions,
                call_step,
            },
        }) else {
            return;
        };
        self.watch(&agent_request_id, &transcript_path, call_step).await;
    }

    /// blocked 的 Antigravity pane 的對話紀錄裡有沒有回答的提問;對話紀錄可能稍晚才寫好，重試幾次。
    async fn find_pending(&self, pane_id: &str) -> Option<(PathBuf, String, antigravity_question::Pending)> {
        for attempt in 0..DETECT_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(DETECT_INTERVAL).await;
            }
            // 由 herdr 的 blocked 事件觸發,要事件之後的狀態。
            let snapshot = self.state.snapshot().await.ok()?;
            let agent = snapshot.agent(pane_id)?;
            if AgentKind::from_herdr(agent.agent.as_deref()?) != Some(AgentKind::Antigravity) || agent.agent_status != Some(AgentStatus::Blocked) {
                return None;
            }
            let session = agent.session_info()?;
            let Ok(path) = transcript::locate(&self.transcripts, &session) else {
                return None;
            };
            let path_for_read = path.clone();
            let pending = tokio::task::spawn_blocking(move || antigravity_question::pending_in_file(&path_for_read))
                .await
                .ok()?;
            if let Some(pending) = pending {
                return Some((path, session.value, pending));
            }
        }
        None
    }

    /// 請求還在等時，對話紀錄出現提問之後的 step 就是在終端機答掉了。
    async fn watch(&self, agent_request_id: &str, transcript_path: &std::path::Path, call_step: i64) {
        let give_up = tokio::time::Instant::now() + DEFAULT_WAIT;
        while self.requests.is_open(agent_request_id) && tokio::time::Instant::now() < give_up {
            let path = transcript_path.to_owned();
            let answered = tokio::task::spawn_blocking(move || has_step_after(&path, call_step)).await.unwrap_or(false);
            if answered {
                self.requests.close(agent_request_id, AgentRequestOutcome::AnsweredOnTerminal);
                return;
            }
            tokio::time::sleep(WATCH_INTERVAL).await;
        }
        self.requests.close(agent_request_id, AgentRequestOutcome::TimedOut);
    }
}

/// 對話紀錄最後的 step 序號大於 `call_step`。
fn has_step_after(path: &std::path::Path, call_step: i64) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|step| step.get("step_index").and_then(Value::as_i64).is_some_and(|index| index > call_step))
}

// MARK: - 送鍵

/// 停手:`leftover_input` 表示已送出的選擇鍵可能還留在輸入框(沒有 Enter,不會送出)。
#[derive(Debug)]
pub(crate) struct Stopped {
    pub leftover_input: bool,
}

/// 沒有送完。
#[derive(Debug)]
pub(crate) enum Unfinished {
    /// 讀不到 herdr 或連不上,一個鍵都沒送到。
    NothingSent {
        method: &'static str,
        failure: HerdrFailure,
    },
    Stopped(Stopped),
}

/// 兩段送鍵:全程核對畫面，對不上就停手。成功回傳表示最後的確認鍵(或 Esc)已送出，之後以對話紀錄確認。
pub(crate) async fn type_plan(
    herdr: &HerdrClient,
    state: &HerdrState,
    pane_id: &str,
    session_id: &str,
    plan: &Plan,
    questions: &[crate::question_request::AskedQuestion],
) -> Result<(), Unfinished> {
    match pane_guard::check(state, pane_id, Some(session_id), None).await {
        Ok(()) => {}
        Err(GuardFailure::Changed(_)) => return Err(Unfinished::Stopped(Stopped { leftover_input: false })),
        Err(GuardFailure::Herdr { method, failure }) => return Err(Unfinished::NothingSent { method, failure }),
    }
    let mut typing = Typing {
        herdr,
        pane_id,
        reach: Reach::Never,
        failed: None,
    };
    typing.type_all(plan, questions).await.map_err(|stopped| match typing.failed {
        Some((method, failure)) if typing.reach == Reach::Never => Unfinished::NothingSent { method, failure },
        _ => Unfinished::Stopped(stopped),
    })
}

/// 送到哪裡了。
struct Typing<'a> {
    herdr: &'a HerdrClient,
    pane_id: &'a str,
    reach: Reach,
    /// 最近一次問 herdr 失敗的原因;成功之後是空的。
    failed: Option<(&'static str, HerdrFailure)>,
}

impl Typing<'_> {
    async fn type_all(&mut self, plan: &Plan, questions: &[crate::question_request::AskedQuestion]) -> Result<(), Stopped> {
        let total = questions.len();
        match plan {
            Plan::Skip => {
                let on_a_question = |screen: &str| {
                    (1..=total).any(|index| {
                        questions
                            .iter()
                            .any(|question| antigravity_question::find_box(screen, index, total, &question.question).is_some())
                    })
                };
                self.wait_for_screen(on_a_question).await.ok_or(Stopped { leftover_input: false })?;
                self.send("pane.send_keys", json!({"pane_id": self.pane_id, "keys": ["esc"]}))
                    .await
                    .map_err(|()| Stopped { leftover_input: false })
            }
            Plan::Answer(steps) => {
                let mut unconfirmed_keys = false;
                for (position, step) in steps.iter().enumerate() {
                    // 這一題的提問框已畫出來(代表前一題的鍵都落地了)，而且還沒被動過。
                    let starts_clean = |screen: &str| {
                        antigravity_question::find_box(screen, position + 1, total, &step.question).is_some_and(|found| is_untouched(&found, step))
                    };
                    if self.wait_for_screen(starts_clean).await.is_none() {
                        return Err(Stopped {
                            leftover_input: unconfirmed_keys,
                        });
                    }
                    unconfirmed_keys = false;
                    for input in &step.selection {
                        unconfirmed_keys = true;
                        let (method, params) = match input {
                            Input::Keys(keys) => ("pane.send_keys", json!({"pane_id": self.pane_id, "keys": keys})),
                            Input::Text(text) => ("pane.send_text", json!({"pane_id": self.pane_id, "text": text})),
                        };
                        if self.send(method, params).await.is_err() {
                            return Err(Stopped {
                                leftover_input: unconfirmed_keys,
                            });
                        }
                    }
                    if !step.confirm {
                        continue;
                    }
                    let shows_selection = |screen: &str| {
                        antigravity_question::find_box(screen, position + 1, total, &step.question)
                            .is_some_and(|found| matches_expectation(&found, &step.expect))
                    };
                    if self.wait_for_screen(shows_selection).await.is_none() {
                        return Err(Stopped {
                            leftover_input: unconfirmed_keys,
                        });
                    }
                    if self.send("pane.send_keys", json!({"pane_id": self.pane_id, "keys": ["enter"]})).await.is_err() {
                        return Err(Stopped {
                            leftover_input: unconfirmed_keys,
                        });
                    }
                    unconfirmed_keys = false;
                }
                Ok(())
            }
        }
    }

    async fn send(&mut self, method: &'static str, params: Value) -> Result<(), ()> {
        let sent = self.herdr.request(method, params).await;
        self.reach = self.reach.after(&sent);
        self.failed = sent.err().map(|failure| (method, failure));
        if self.failed.is_none() { Ok(()) } else { Err(()) }
    }

    /// 輪詢可見畫面直到 `accept` 成立;上限內等不到回 `None`。
    async fn wait_for_screen(&mut self, accept: impl Fn(&str) -> bool) -> Option<()> {
        let method = "pane.read";
        let deadline = tokio::time::Instant::now() + SCREEN_WAIT;
        loop {
            let read = self
                .herdr
                .request(method, json!({"pane_id": self.pane_id, "source": "visible", "format": "text"}))
                .await;
            if let Some(text) = read.as_ref().ok().and_then(|result| result["read"]["text"].as_str())
                && accept(text)
            {
                self.failed = None;
                return Some(());
            }
            self.failed = read.err().map(|failure| (method, failure));
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(SCREEN_POLL).await;
        }
    }
}

/// 這題還沒被動過:多選看得到勾選框而且都沒勾;之後要靠方向鍵移動的單選游標在第一個。
fn is_untouched(found: &QuestionBox, step: &QuestionSteps) -> bool {
    if step.multi_select {
        let boxes: Vec<bool> = found.options.iter().filter_map(|option| option.checked).collect();
        if boxes.is_empty() || boxes.contains(&true) {
            return false;
        }
    }
    !step.cursor_starts_first || found.options.first().is_some_and(|option| option.cursor)
}

fn matches_expectation(found: &QuestionBox, expect: &Expectation) -> bool {
    if let Some(checked) = &expect.checked {
        let ticked: Vec<usize> = found
            .options
            .iter()
            .enumerate()
            .filter(|(_, option)| option.checked == Some(true))
            .map(|(index, _)| index + 1)
            .collect();
        let mut wanted = checked.clone();
        wanted.sort_unstable();
        let has_boxes = found.options.iter().any(|option| option.checked.is_some());
        if !has_boxes || ticked != wanted {
            return false;
        }
    }
    if let Some(cursor) = expect.cursor
        && found.options.iter().position(|option| option.cursor) != Some(cursor - 1)
    {
        return false;
    }
    if let Some(text) = &expect.text {
        // 文字要完整出現在「Your answer:」下面的輸入框(空的輸入框按 Enter 會直接送出這題;
        // 文字也可能剛好等於某個選項，不能只看畫面上有沒有)。
        let squashed: String = text.chars().filter(|character| !character.is_whitespace()).collect();
        let in_input_box = found
            .below_squashed
            .split_once(INPUT_LABEL)
            .is_some_and(|(_, after)| after.strip_prefix(squashed.as_str()).is_some_and(|rest| rest.starts_with("enter")));
        if !in_input_box {
            return false;
        }
    }
    true
}

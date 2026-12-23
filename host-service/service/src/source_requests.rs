use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::broadcast;

use crate::agent_requests::{Change, now_seconds};
use crate::agent_source::{ActTarget, Action, Answer, Outcome, QuestionReply, RequestContent, SourceOption, SourceQuestion, SourceRequest, SourceSession};
use crate::approval_preview;
use crate::permission_request::MAX_DENY_MESSAGE_CHARS;
use crate::protocol::{
    AgentRequest, AgentRequestKind, AgentRequestOutcome, AgentRequestSource, PermissionAnswer, PermissionContent, PermissionDecision, PermissionOption,
    Question, QuestionAction, QuestionActualAnswer, QuestionAnswer, QuestionContent, QuestionOption,
};
use crate::text_format::hex;

const CHANGE_CAPACITY: usize = 256;
const REMEMBERED_CLOSED: usize = 256;

#[derive(Clone)]
pub(crate) struct SourceRequests {
    state: Arc<Mutex<State>>,
    changes: broadcast::Sender<Change>,
}

#[derive(Default)]
struct State {
    open: Vec<Arc<Asked>>,
    closed: VecDeque<Arc<Asked>>,
    settled: HashSet<String>,
    leaving: HashSet<String>,
}

pub(crate) struct Asked {
    pub source: usize,
    pub target: ActTarget,
    pub request: SourceRequest,
    pub shown: AgentRequest,
    pub given: tokio::sync::Mutex<Option<Given>>,
}

#[derive(Clone)]
pub(crate) struct Given {
    pub device_id: String,
    pub answer: Answer,
    pub outcome: Outcome,
}

pub(crate) struct ReplyDraft {
    pub answer: Answer,
    pub message_delivered: Option<bool>,
}

impl Default for SourceRequests {
    fn default() -> Self {
        SourceRequests {
            state: Arc::default(),
            changes: broadcast::channel(CHANGE_CAPACITY).0,
        }
    }
}

impl SourceRequests {
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    pub fn pending(&self) -> Vec<AgentRequest> {
        self.lock().open.iter().map(|asked| asked.shown.clone()).collect()
    }

    pub fn find(&self, agent_request_id: &str) -> Option<Arc<Asked>> {
        let state = self.lock();
        let mut known = state.open.iter().chain(&state.closed);
        known.find(|asked| asked.shown.agent_request_id == agent_request_id).cloned()
    }

    /// 回傳剛不見的請求:還開著,由呼叫端查出原因後以 `close_leaving` 結束。
    pub fn reconcile(&self, source: usize, sessions: &[SourceSession], pane_id: impl Fn(&SourceSession) -> Option<String>) -> Vec<Arc<Asked>> {
        let current: Vec<(&SourceSession, &SourceRequest)> = sessions
            .iter()
            .flat_map(|session| session.requests.iter().map(move |request| (session, request)))
            .collect();
        let mut state = self.lock();
        let mut leaving = Vec::new();
        for asked in state.open.clone().into_iter().filter(|asked| asked.source == source) {
            let id = &asked.shown.agent_request_id;
            if current.iter().any(|(session, request)| asked.is(source, session, request)) {
                state.leaving.remove(id);
            } else if current.iter().any(|(session, request)| asked.is_same_request(session, request)) && asked.given.try_lock().is_ok() {
                self.close_open(&mut state, id, AgentRequestOutcome::Gone);
            } else if state.leaving.insert(id.clone()) {
                leaving.push(asked);
            }
        }
        for (session, request) in current {
            let is_known = state.open.iter().any(|asked| asked.is(source, session, request))
                || state
                    .closed
                    .iter()
                    .any(|asked| state.settled.contains(&asked.shown.agent_request_id) && asked.is(source, session, request));
            if is_known {
                continue;
            }
            let Some(asked) = pane_id(session).and_then(|pane_id| Asked::new(source, session, request, pane_id)) else {
                continue;
            };
            let _ = self.changes.send(Change::Opened(asked.shown.clone()));
            state.open.push(Arc::new(asked));
        }
        leaving
    }

    pub fn is_leaving(&self, agent_request_id: &str) -> bool {
        self.lock().leaving.contains(agent_request_id)
    }

    pub fn close_leaving(&self, agent_request_id: &str, outcome: AgentRequestOutcome) {
        let mut state = self.lock();
        if state.leaving.contains(agent_request_id) {
            self.close_open(&mut state, agent_request_id, outcome);
        }
    }

    pub fn settle(&self, agent_request_id: &str, outcome: AgentRequestOutcome) {
        let mut state = self.lock();
        state.settled.insert(agent_request_id.to_owned());
        self.close_open(&mut state, agent_request_id, outcome);
    }

    fn close_open(&self, state: &mut State, agent_request_id: &str, outcome: AgentRequestOutcome) {
        state.leaving.remove(agent_request_id);
        let Some(index) = state.open.iter().position(|asked| asked.shown.agent_request_id == agent_request_id) else {
            return;
        };
        let asked = state.open.remove(index);
        let _ = self.changes.send(Change::Closed {
            agent_request_id: asked.shown.agent_request_id.clone(),
            kind: asked.shown.kind,
            outcome,
        });
        state.closed.push_back(asked);
        while state.closed.len() > REMEMBERED_CLOSED {
            if let Some(oldest) = state.closed.pop_front() {
                state.settled.remove(&oldest.shown.agent_request_id);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Asked {
    fn new(source: usize, session: &SourceSession, request: &SourceRequest, pane_id: String) -> Option<Asked> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).ok()?;
        let (kind, permission, question) = match &request.content {
            RequestContent::Permission {
                tool_name,
                tool_input_json,
                options,
            } => {
                let content = PermissionContent {
                    preview: Some(approval_preview::preview(tool_name, tool_input_json)),
                    tool_name: tool_name.clone(),
                    tool_input_json: tool_input_json.clone(),
                    options: options.iter().zip(0..).map(shown_option).collect(),
                };
                (AgentRequestKind::Permission, Some(content), None)
            }
            RequestContent::Question { questions } => {
                let content = QuestionContent {
                    questions: questions.iter().map(shown_question).collect(),
                    discuss_available: Some(false),
                    terminal_only: None,
                };
                (AgentRequestKind::Question, None, Some(content))
            }
        };
        Some(Asked {
            source,
            target: ActTarget {
                session: session.key.clone(),
                conversation: session.conversation.clone(),
            },
            request: request.clone(),
            shown: AgentRequest {
                agent_request_id: hex(&random),
                kind,
                pane_id,
                session_id: session.session.as_ref().map(|session| session.value.clone()).unwrap_or_default(),
                opened_at: now_seconds(),
                permission,
                question,
                source: Some(AgentRequestSource::AgentSource),
            },
            given: tokio::sync::Mutex::default(),
        })
    }

    fn is(&self, source: usize, session: &SourceSession, request: &SourceRequest) -> bool {
        self.source == source && self.is_same_request(session, request) && self.request.revision == request.revision
    }

    fn is_same_request(&self, session: &SourceSession, request: &SourceRequest) -> bool {
        self.target.session == session.key && self.target.conversation == session.conversation && self.request.key == request.key
    }

    pub fn action(&self, answer: Answer) -> Action {
        Action::Answer {
            request: self.request.key.clone(),
            revision: self.request.revision.clone(),
            answer,
        }
    }

    pub fn permission_reply(&self, answer: &PermissionAnswer) -> Result<ReplyDraft, String> {
        let RequestContent::Permission { options, .. } = &self.request.content else {
            return Err("the request is not a permission request".to_owned());
        };
        if answer.decision != PermissionDecision::ClaudeOption {
            return Err("this request takes one of its own options (claude_option with option_index)".to_owned());
        }
        let option = answer
            .option_index
            .and_then(|index| options.get(usize::try_from(index).ok()?))
            .ok_or("option_index is missing or out of range")?;
        let message = answer.message.as_deref().map(str::trim).filter(|message| !message.is_empty());
        if message.is_some_and(|message| message.chars().count() > MAX_DENY_MESSAGE_CHARS) {
            return Err(format!("message is too long (at most {MAX_DENY_MESSAGE_CHARS} characters)"));
        }
        Ok(ReplyDraft {
            answer: Answer::Option {
                id: option.id.clone(),
                message: message.filter(|_| option.accepts_text).map(str::to_owned),
            },
            message_delivered: message.map(|_| option.accepts_text),
        })
    }

    pub fn question_reply(&self, answer: &QuestionAnswer) -> Result<ReplyDraft, String> {
        let RequestContent::Question { questions } = &self.request.content else {
            return Err("the request is not a question".to_owned());
        };
        if answer.action != QuestionAction::Answer {
            return Err("this question can only be answered; use agent.stop to stop the turn".to_owned());
        }
        if answer.answers.len() != questions.len() {
            return Err("answers must have one item per question".to_owned());
        }
        let replies = questions.iter().zip(&answer.answers).map(|(question, item)| {
            let selected = item.selected.as_deref().unwrap_or_default();
            let options = selected.iter().map(|label| option_id(question, label)).collect::<Result<Vec<_>, String>>()?;
            let text = item.text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
            match (options.len(), &text) {
                (0, None) => Err("every question needs an answer".to_owned()),
                (_, Some(_)) if !question.allow_other => Err("this question does not accept custom text".to_owned()),
                (count, text) if !question.multi_select && count + usize::from(text.is_some()) > 1 => {
                    Err("a single-select question takes one option or custom text".to_owned())
                }
                _ => Ok(QuestionReply {
                    question: question.id.clone(),
                    options,
                    text,
                }),
            }
        });
        Ok(ReplyDraft {
            answer: Answer::Questions(replies.collect::<Result<_, String>>()?),
            message_delivered: None,
        })
    }

    pub fn option_label(&self, answer: &Answer) -> Option<String> {
        match (&self.request.content, answer) {
            (RequestContent::Permission { options, .. }, Answer::Option { id, .. }) => {
                options.iter().find(|option| option.id == *id).map(|option| option.label.clone())
            }
            _ => None,
        }
    }

    pub fn question_labels(&self, answer: &Answer) -> Option<Vec<QuestionActualAnswer>> {
        let (RequestContent::Question { questions }, Answer::Questions(replies)) = (&self.request.content, answer) else {
            return None;
        };
        let shown = replies.iter().filter_map(|reply| {
            let question = questions.iter().find(|question| question.id == reply.question)?;
            let chosen = reply.options.iter().map(|id| {
                let option = question.options.iter().find(|option| option.id == *id);
                option.map_or(id.as_str(), |option| option.label.as_str())
            });
            Some(QuestionActualAnswer {
                question: question.question.clone(),
                answer: chosen.chain(reply.text.as_deref()).collect::<Vec<_>>().join(", "),
            })
        });
        Some(shown.collect())
    }
}

fn option_id(question: &SourceQuestion, label: &str) -> Result<String, String> {
    let mut matching = question.options.iter().filter(|option| option.label == label);
    match (matching.next(), matching.next()) {
        (Some(option), None) => Ok(option.id.clone()),
        (None, _) => Err("the selected option does not exist".to_owned()),
        (Some(_), Some(_)) => Err("more than one option has this label".to_owned()),
    }
}

fn shown_option((option, index): (&SourceOption, i64)) -> PermissionOption {
    PermissionOption {
        index,
        suggestion_json: "{}".to_owned(),
        label: Some(option.label.clone()),
        semantic: Some(option.semantic),
        persistent: option.persistent.then_some(true),
        accepts_text: option.accepts_text.then_some(true),
        description: option.description.clone(),
    }
}

fn shown_question(question: &SourceQuestion) -> Question {
    Question {
        question: question.question.clone(),
        header: question.header.clone(),
        options: question
            .options
            .iter()
            .map(|option| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone(),
                preview: option.preview.clone(),
            })
            .collect(),
        multi_select: question.multi_select,
        allow_other: (!question.allow_other).then_some(false),
    }
}

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::link::OrcaFeatures;
use super::prompts::TerminalPrompt;
use crate::agent_kind::AgentKind;
use crate::agent_source::{SourceRequest, SourceSession};
use crate::protocol::{AgentCapability, AgentSession, AgentStatus};
use crate::text_format::hex;

const BOT_GROUP_PREFIX: &str = "bot-group-";
const PANE_KEY_PREFIX: &str = "structured-agent-session-";
const WORKTREE_SEPARATOR: &str = "::";
const WORKSPACE_INSTANCE_SEPARATOR: &str = "::workspace:";
const LOCAL_HOST: &str = "local";
const MAXIMUM_PANE_ID_LENGTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
struct Row {
    key: String,
    session_id: String,
    agent: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
}

#[derive(Debug)]
struct Terminal {
    pane_key: String,
    kind: Option<AgentKind>,
    session: SourceSession,
}

#[derive(Debug)]
pub(super) struct Chats {
    features: OrcaFeatures,
    rows: Vec<Row>,
    terminals: Vec<Terminal>,
    summaries: HashMap<String, Value>,
    requests: HashMap<String, Vec<SourceRequest>>,
    prompts: HashMap<String, TerminalPrompt>,
}

impl Chats {
    pub fn new(features: OrcaFeatures) -> Self {
        Chats {
            features,
            rows: Vec::new(),
            terminals: Vec::new(),
            summaries: HashMap::new(),
            requests: HashMap::new(),
            prompts: HashMap::new(),
        }
    }

    pub fn stop_answering(&mut self) {
        self.features.answers = false;
        self.requests.clear();
    }

    /// 在等人、又能在這裡回答的對話。
    pub fn asking(&mut self) -> Vec<String> {
        let blocked = |row: &&Row| status(self.summaries.get(&row.session_id)) == AgentStatus::Blocked;
        let asking = self.rows.iter().filter(|_| self.features.answers).filter(blocked);
        let asking: Vec<String> = asking.map(|row| row.session_id.clone()).collect();
        self.requests.retain(|session_id, _| asking.contains(session_id));
        asking
    }

    /// `None` 是這次沒讀到,留著先前讀到的。
    pub fn set_requests(&mut self, session_id: String, requests: Option<Vec<SourceRequest>>) {
        match requests {
            Some(requests) => _ = self.requests.insert(session_id, requests),
            None => _ = self.requests.entry(session_id).or_default(),
        }
    }

    pub fn asking_terminals(&mut self) -> Vec<(String, AgentKind)> {
        let blocked = self.terminals.iter().filter(|terminal| terminal.session.status == AgentStatus::Blocked);
        let answerable = blocked.filter_map(|terminal| Some((terminal.pane_key.clone(), terminal.kind.filter(|kind| kind.screen_answers().is_some())?)));
        let asking: Vec<(String, AgentKind)> = answerable.collect();
        self.prompts.retain(|pane_key, _| asking.iter().any(|(known, _)| known == pane_key));
        asking
    }

    pub fn set_prompt(&mut self, pane_key: String, prompt: TerminalPrompt) {
        self.prompts.insert(pane_key, prompt);
    }

    pub fn set_rows(&mut self, list: &Value) -> bool {
        let Some(agents) = list["agents"].as_array() else { return false };
        let mut rows: Vec<Row> = Vec::new();
        for row in agents.iter().filter_map(Row::read) {
            if rows.iter().all(|known| known.key != row.key) {
                rows.push(row);
            }
        }
        self.rows = rows;
        let mut terminals: Vec<Terminal> = Vec::new();
        for terminal in agents.iter().filter_map(|row| Terminal::read(row, self.features)) {
            if terminals.iter().all(|known| known.pane_key != terminal.pane_key) {
                terminals.push(terminal);
            }
        }
        self.terminals = terminals;
        true
    }

    pub fn apply(&mut self, event: &Value) -> bool {
        match event["type"].as_str() {
            Some("snapshot") => {
                self.summaries.clear();
                for session in event["sessions"].as_array().into_iter().flatten() {
                    self.set_summary(session);
                }
                true
            }
            Some("status") => self.set_summary(&event["session"]),
            Some("removed") => {
                for id in event["sessionIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    self.summaries.remove(id);
                }
                true
            }
            _ => false,
        }
    }

    fn set_summary(&mut self, summary: &Value) -> bool {
        let Some(id) = summary["sessionId"].as_str() else { return false };
        let previous = self.summaries.insert(id.to_owned(), summary.clone());
        let is_listed = self.rows.iter().any(|row| row.session_id == id);
        previous.is_none_or(|previous| {
            previous["conversationName"] != summary["conversationName"] || (!is_listed && status(Some(&previous)) != status(Some(summary)))
        })
    }

    pub fn awaiting_answer(&self) -> HashSet<String> {
        let awaiting = self.summaries.iter().filter(|(_, summary)| summary["awaitsAnswer"] == true);
        awaiting.map(|(id, _)| id.clone()).collect()
    }

    pub fn sessions(&self) -> Vec<SourceSession> {
        self.rows
            .iter()
            .map(|row| {
                let requests = self.requests.get(&row.session_id);
                row.session(self.summaries.get(&row.session_id), requests, self.features)
            })
            .chain(self.terminals.iter().map(|terminal| terminal.session(self.prompts.get(&terminal.pane_key))))
            .collect()
    }

    pub fn pane_key(&self, key: &str) -> Option<&str> {
        let terminal = self.terminals.iter().find(|terminal| terminal.session.key == key)?;
        Some(&terminal.pane_key)
    }

    pub fn terminal_agent(&self, key: &str) -> Option<AgentKind> {
        self.terminals.iter().find(|terminal| terminal.session.key == key)?.kind
    }
}

impl Row {
    fn read(row: &Value) -> Option<Row> {
        if row["kind"] != "chat" {
            return None;
        }
        let (session_id, _) = row["paneKey"].as_str()?.strip_prefix(PANE_KEY_PREFIX)?.rsplit_once(':')?;
        Some(Row {
            key: chat_key(text(row, "orcaSessionId")?),
            session_id: session_id.to_owned(),
            agent: text(row, "agent"),
            title: text(row, "title"),
            cwd: cwd(row),
        })
    }

    fn capabilities(&self, requests: Option<&Vec<SourceRequest>>, features: OrcaFeatures) -> Vec<AgentCapability> {
        let mut capabilities = vec![AgentCapability::Read];
        if features.sends && !self.session_id.starts_with(BOT_GROUP_PREFIX) {
            capabilities.push(AgentCapability::Send);
        }
        if features.stops {
            capabilities.push(AgentCapability::Stop);
        }
        if features.answers && requests.is_none_or(|requests| !requests.is_empty()) {
            capabilities.push(AgentCapability::Answer);
        }
        capabilities
    }

    fn session(&self, summary: Option<&Value>, requests: Option<&Vec<SourceRequest>>, features: OrcaFeatures) -> SourceSession {
        let launched_in = summary.and_then(|summary| summary["launchDirectory"].as_str()).map(str::to_owned);
        SourceSession {
            key: self.key.clone(),
            conversation: Some(self.session_id.clone()),
            agent: self.agent.clone(),
            status: status(summary),
            title: self.title.clone(),
            cwd: self.cwd.as_ref().and(launched_in).or_else(|| self.cwd.clone()),
            session: agent_session(self.agent.as_ref(), Some(&self.session_id)),
            capabilities: self.capabilities(requests, features),
            requests: requests.cloned().unwrap_or_default(),
        }
    }
}

impl Terminal {
    fn read(row: &Value, features: OrcaFeatures) -> Option<Terminal> {
        if row["kind"] != "terminal" {
            return None;
        }
        let (agent, session_id) = (text(row, "agent"), text(row, "orcaSessionId"));
        let pane_key = text(row, "paneKey")?;
        let kind = agent
            .as_deref()
            .and_then(agent_kind)
            .filter(|_| features.terminal_screen && session_id.is_some());
        let session = SourceSession {
            key: short_key("terminal", &pane_key),
            session: agent_session(agent.as_ref(), session_id.as_ref()),
            conversation: session_id,
            agent,
            status: match row["state"].as_str() {
                Some("working") => AgentStatus::Working,
                Some("blocked" | "waiting") => AgentStatus::Blocked,
                Some("done") => AgentStatus::Done,
                _ => AgentStatus::Unknown,
            },
            title: text(row, "title"),
            cwd: cwd(row),
            capabilities: features.terminal_screen.then_some(AgentCapability::Terminal).into_iter().collect(),
            requests: Vec::new(),
        };
        Some(Terminal { pane_key, kind, session })
    }

    fn session(&self, prompt: Option<&TerminalPrompt>) -> SourceSession {
        let mut session = self.session.clone();
        let Some(kind) = self.kind else { return session };
        if kind.screen_read().composer {
            session.capabilities.push(AgentCapability::Send);
        }
        if kind.screen_read().stop {
            session.capabilities.push(AgentCapability::Stop);
        }
        if kind.screen_answers().is_some() && prompt != Some(&TerminalPrompt::Unreadable) {
            session.capabilities.push(AgentCapability::Answer);
        }
        if let Some(TerminalPrompt::Asking(request)) = prompt {
            session.requests.push(request.as_ref().clone());
        }
        session
    }
}

fn agent_kind(name: &str) -> Option<AgentKind> {
    match name {
        "antigravity" => Some(AgentKind::Antigravity),
        name => AgentKind::from_herdr(name),
    }
}

fn chat_key(id: String) -> String {
    let is_plain = id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte));
    let fits = super::source::ID.len() + 1 + id.len() <= MAXIMUM_PANE_ID_LENGTH;
    if is_plain && fits { id } else { short_key("chat", &id) }
}

fn short_key(kind: &str, id: &str) -> String {
    format!("{kind}:{}", hex(&Sha256::digest(id)[..16]))
}

fn text(row: &Value, field: &str) -> Option<String> {
    row[field].as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

fn agent_session(agent: Option<&String>, id: Option<&String>) -> Option<AgentSession> {
    Some(AgentSession {
        source: super::source::ID.to_owned(),
        agent: agent?.clone(),
        kind: "id".to_owned(),
        value: id?.clone(),
    })
}

fn cwd(row: &Value) -> Option<String> {
    let is_here = row["hostId"].is_null() || row["hostId"] == LOCAL_HOST;
    row["worktreeId"].as_str().filter(|_| is_here).and_then(worktree_path)
}

fn worktree_path(id: &str) -> Option<String> {
    let (_, path) = id.split_once(WORKTREE_SEPARATOR)?;
    let path = path.split_once(WORKSPACE_INSTANCE_SEPARATOR).map_or(path, |(path, _)| path);
    crate::claude_transcript::is_absolute(path).then(|| path.to_owned())
}

fn status(summary: Option<&Value>) -> AgentStatus {
    let Some(summary) = summary else { return AgentStatus::Unknown };
    let lead = summary["status"].as_str();
    if lead == Some("attention") {
        return AgentStatus::Blocked;
    }
    if !matches!(lead, Some("working" | "idle")) {
        return AgentStatus::Unknown;
    }
    let children: Vec<&Value> = summary["children"].as_array().into_iter().flatten().collect();
    if summary["awaitsAnswer"] == true || children.iter().any(|child| child["state"] == "waiting") {
        return AgentStatus::Blocked;
    }
    if lead == Some("working") {
        return AgentStatus::Working;
    }
    let agents = || children.iter().filter(|child| child["kind"] == "agent").map(|child| child["state"].as_str());
    if agents().any(|state| matches!(state, Some("working" | "monitoring"))) {
        return AgentStatus::Working;
    }
    if agents().any(|state| !matches!(state, Some("done" | "idle" | "blocked"))) {
        return AgentStatus::Unknown;
    }
    match &summary["turnOutcome"] {
        Value::Null => AgentStatus::Idle,
        outcome => match outcome.as_str() {
            Some("success" | "failure") => AgentStatus::Done,
            Some("cancellation" | "superseded" | "interruption") => AgentStatus::Idle,
            _ => AgentStatus::Unknown,
        },
    }
}

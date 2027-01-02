use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::background::Background;
use super::groups::Room;
use super::items;
use super::link::OrcaFeatures;
use super::new_groups::{self, NewGroup};
use super::prompts::TerminalPrompt;
use crate::agent_kind::AgentKind;
use crate::agent_source::{BackgroundWork, SourceActivity, SourceRequest, SourceSession};
use crate::protocol::{AgentCapability, AgentChatKind, AgentSession, AgentStatus, TranscriptStreamEnd};
use crate::text_format::hex;

const BOT_GROUP_PREFIX: &str = "bot-group-";
const FOLDER_PREFIX: &str = "folder:";
const PANE_KEY_PREFIX: &str = "structured-agent-session-";
const WORKTREE_SEPARATOR: &str = "::";
const WORKSPACE_INSTANCE_SEPARATOR: &str = "::workspace:";
const LOCAL_HOST: &str = "local";
const MAXIMUM_PANE_ID_LENGTH: usize = 64;
const TERMINAL_KEY: &str = "terminal";
const READABLE_AGENTS: [&str; 8] = ["claude", "openclaude", "codex", "grok", "omp", "opencode", "opencode2", "zcode"];

/// 等著下一則訊息當答案的對話,與它等的那個提問的項目。
pub(super) type AwaitingAnswer = HashMap<String, Option<String>>;

#[derive(Debug, Clone, PartialEq)]
struct Row {
    key: String,
    session_id: String,
    /// Orca 的識別碼,`/clear` 之後不變;Bot 的項目以它指向對話。
    chat: String,
    agent: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
    runs_here: bool,
    /// 開在資料夾工作區裡的,那個工作區的 id。
    folder: Option<String>,
}

/// 開在資料夾工作區裡的對話:(session id, 工作區 id)。
pub(super) type FolderChats = HashSet<(String, String)>;

/// 上次問到的 Bot。
#[derive(Debug, Default)]
struct Bots {
    bot_workspaces: HashSet<String>,
    /// (Bot id, 它的資料夾工作區)。
    folders: Vec<(String, String)>,
    /// Orca 上次回覆(含拒絕)的那一次:什麼時候問的、當時有哪些資料夾工作區的對話。
    answered: Option<(Instant, FolderChats)>,
}

/// 各 Bot 項目上還沒回答的提問。
type ItemAsks = HashMap<String, items::Asked>;

/// 上次問到的 Bot 與項目上的提問,跨連線保留。
#[derive(Debug, Clone, Default)]
pub(super) struct KnownBots {
    workspaces: HashSet<String>,
    folders: Vec<(String, String)>,
    asks: ItemAsks,
}

#[derive(Debug)]
struct Terminal {
    pane_key: String,
    kind: Option<AgentKind>,
    session: SourceSession,
    is_named_once: bool,
    transcript: Option<Transcript>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Transcript {
    pub agent: String,
    pub session_id: String,
    pub path: Option<String>,
}

#[derive(Debug)]
pub(super) struct Chats {
    features: OrcaFeatures,
    rows: Vec<Row>,
    rooms: Vec<Room>,
    new_groups: Vec<NewGroup>,
    bots: Bots,
    item_asks: ItemAsks,
    terminals: Vec<Terminal>,
    summaries: HashMap<String, Value>,
    requests: HashMap<String, Vec<SourceRequest>>,
    prompts: HashMap<String, TerminalPrompt>,
    backgrounds: HashMap<String, KnownBackground>,
}

/// 上次問到的背景工作,與那時狀態訂閱說的樣子。
#[derive(Debug)]
struct KnownBackground {
    seen: Seen,
    background: Option<Background>,
}

/// 狀態訂閱裡會跟著背景工作變的部分。
#[derive(Debug, Default, PartialEq)]
struct Seen {
    is_active: bool,
    children: Vec<(Value, Value)>,
}

impl Seen {
    fn of(summary: Option<&Value>) -> Self {
        let children = summary.and_then(|summary| summary["children"].as_array()).into_iter().flatten();
        Seen {
            is_active: matches!(status(summary), AgentStatus::Working | AgentStatus::Blocked),
            children: children.map(|child| (child["id"].clone(), child["state"].clone())).collect(),
        }
    }
}

impl Chats {
    pub fn new(features: OrcaFeatures) -> Self {
        Chats {
            features,
            rows: Vec::new(),
            rooms: Vec::new(),
            new_groups: Vec::new(),
            bots: Bots::default(),
            item_asks: HashMap::new(),
            terminals: Vec::new(),
            summaries: HashMap::new(),
            requests: HashMap::new(),
            prompts: HashMap::new(),
            backgrounds: HashMap::new(),
        }
    }

    pub fn stop_answering(&mut self) {
        self.features.answers = false;
        self.requests.clear();
    }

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

    /// 背景工作可能變了、該再問一次的對話;問到的交給 [`Chats::set_background`]。沒有動靜的對話不問。
    pub fn backgrounds_due(&mut self, is_time_to_read: bool) -> Vec<String> {
        let ids: HashSet<&String> = self.rows.iter().map(|row| &row.session_id).collect();
        self.backgrounds.retain(|id, _| ids.contains(id));
        let mut due = Vec::new();
        for id in ids {
            let seen = Seen::of(self.summaries.get(id));
            match self.backgrounds.get_mut(id) {
                None if seen == Seen::default() => continue,
                None => _ = self.backgrounds.insert(id.clone(), KnownBackground { seen, background: None }),
                Some(known) if known.seen != seen => known.seen = seen,
                Some(known) if is_time_to_read && known.background.as_ref().is_some_and(Background::may_change) => {}
                Some(_) => continue,
            }
            due.push(id.clone());
        }
        due
    }

    pub fn set_background(&mut self, session_id: &str, background: Background) {
        if let Some(known) = self.backgrounds.get_mut(session_id) {
            known.background = Some(background);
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
        self.drop_listed_groups();
        let mut terminals: Vec<Terminal> = Vec::new();
        for terminal in agents.iter().filter_map(|row| Terminal::read(row, self.features)) {
            if terminals.iter().all(|known| known.pane_key != terminal.pane_key) {
                terminals.push(terminal);
            }
        }
        for terminal in &mut terminals {
            let known = self.terminals.iter().find(|known| known.pane_key == terminal.pane_key);
            let known = known.filter(|known| known.session.conversation == terminal.session.conversation);
            let id = terminal.session.conversation.as_deref();
            let named = agents.iter().filter(|row| id.is_some() && row["orcaSessionId"].as_str() == id).count();
            terminal.is_named_once = named == 1 && self.rows.iter().all(|row| Some(row.session_id.as_str()) != id);
            terminal.transcript = known.filter(|_| terminal.is_named_once).and_then(|known| known.transcript.clone());
        }
        self.terminals = terminals;
        true
    }

    pub fn has_group_members(&self) -> bool {
        self.features.groups && self.rows.iter().any(|row| row.session_id.starts_with(BOT_GROUP_PREFIX))
    }

    pub fn set_rooms(&mut self, rooms: Vec<Room>) {
        self.rooms = rooms;
    }

    pub fn new_groups(&self) -> &[NewGroup] {
        &self.new_groups
    }

    pub fn known_groups(&self) -> new_groups::Known {
        new_groups::Known::of(self.rows.iter().map(|row| row.session_id.clone()).collect(), &self.new_groups)
    }

    pub fn set_new_groups(&mut self, new_groups: Vec<NewGroup>) {
        self.new_groups = new_groups;
        self.drop_listed_groups();
    }

    /// 問到之後才列出來的,以列出來的為準。
    fn drop_listed_groups(&mut self) {
        let rows = &self.rows;
        self.new_groups.retain(|group| !rows.iter().any(|row| group.has(&row.session_id)));
    }

    /// 這次問不到群組:成員數可能變了,其他照舊。
    pub fn forget_member_counts(&mut self) {
        for room in &mut self.rooms {
            room.member_count = None;
        }
    }

    /// 現在該問一次 Bot 清單時,回傳要交給 [`Chats::set_bots`] 的資料夾工作區對話。
    /// 這些對話變了馬上問;沒變時隔 `max_age` 才問,跟上只改 Bot 不動對話的情況。
    pub fn bots_due(&self, max_age: Duration) -> Option<FolderChats> {
        let folder_chats = self.rows.iter().filter_map(|row| Some((row.session_id.clone(), row.folder.clone()?)));
        let folder_chats: FolderChats = folder_chats.collect();
        let is_fresh = |(at, known): &(Instant, FolderChats)| at.elapsed() < max_age && *known == folder_chats;
        (!folder_chats.is_empty() && !self.bots.answered.as_ref().is_some_and(is_fresh)).then_some(folder_chats)
    }

    /// Orca 對 `asked_at` 問的 `bots.list` 的回覆;明確拒絕(`None`)或回覆裡沒有清單時留著先前的。
    /// 逾時與斷線不交進來,下次清單更新再問。
    pub fn set_bots(&mut self, asked_at: Instant, folder_chats: FolderChats, list: Option<&Value>) {
        if let Some(bots) = list.and_then(|list| list["bots"].as_array()) {
            self.bots.bot_workspaces = bots.iter().filter_map(|bot| text(bot, "folderWorkspaceId")).collect();
            self.bots.folders = bots
                .iter()
                .filter_map(|bot| Some((text(bot, "id")?, text(bot, "folderWorkspaceId")?)))
                .collect();
            self.item_asks.retain(|bot, _| self.bots.folders.iter().any(|(known, _)| known == bot));
        }
        self.bots.answered = Some((asked_at, folder_chats));
    }

    /// 有對話列著的 Bot:只問它們的項目。
    pub fn bots_with_chats(&self) -> Vec<String> {
        let listed: HashSet<&str> = self.rows.iter().filter_map(|row| row.folder.as_deref()).collect();
        let bots = self.bots.folders.iter().filter(|(_, folder)| listed.contains(folder.as_str()));
        bots.map(|(bot, _)| bot.clone()).collect()
    }

    /// `None` 是這次沒讀到,留著先前讀到的。
    pub fn set_item_asks(&mut self, bot: String, asked: Option<items::Asked>) {
        if let Some(asked) = asked {
            self.item_asks.insert(bot, asked);
        }
    }

    pub fn known_bots(&self) -> KnownBots {
        KnownBots {
            workspaces: self.bots.bot_workspaces.clone(),
            folders: self.bots.folders.clone(),
            asks: self.item_asks.clone(),
        }
    }

    /// 重新連線時先沿用上次的,分類與提問才不會消失一下又回來;仍會重問。
    pub fn remember_bots(&mut self, known: KnownBots) {
        self.bots.bot_workspaces = known.workspaces;
        self.bots.folders = known.folders;
        if self.features.items {
            self.item_asks = known.asks;
        }
    }

    /// `chat` 這段對話擁有的項目上的提問。
    fn item_requests(&self, chat: &str) -> impl Iterator<Item = &SourceRequest> {
        let asked = self.item_asks.values().flatten().filter(|(owner, _)| owner == chat);
        let mut requests: Vec<&SourceRequest> = asked.map(|(_, request)| request).collect();
        requests.sort_by(|left, right| left.key.cmp(&right.key));
        requests.into_iter()
    }

    fn kind_of(&self, row: &Row, room: Option<&Room>) -> Option<AgentChatKind> {
        if room.is_some() {
            return Some(AgentChatKind::BotGroup);
        }
        // 已經不在任何群組的成員對話,說不出是哪一種。
        let in_bot_workspace = row.folder.as_ref().is_some_and(|folder| self.bots.bot_workspaces.contains(folder));
        (in_bot_workspace && !row.session_id.starts_with(BOT_GROUP_PREFIX)).then_some(AgentChatKind::Bot)
    }

    pub fn forget_statuses(&mut self) {
        self.summaries.clear();
    }

    /// Orca 的快照是併進已知的狀態,不是取代;不在的對話另有 `removed`。
    pub fn apply(&mut self, event: &Value) -> bool {
        match event["type"].as_str() {
            Some("snapshot") => {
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

    pub fn awaiting_answer(&self) -> AwaitingAnswer {
        let awaiting = self.summaries.iter().filter(|(_, summary)| summary["awaitsAnswer"] == true);
        let asked = |id: &str, summary: &Value| text(&summary["awaitsQuestion"], "itemId").filter(|_| sends_to(id, self.features));
        awaiting.map(|(id, summary)| (id.clone(), asked(id, summary))).collect()
    }

    /// 各對話的 Agent 正在用的權限模式。
    pub fn running_permission_modes(&self) -> HashMap<String, String> {
        let summaries = self.summaries.iter();
        summaries
            .filter_map(|(id, summary)| Some((id.clone(), text(summary, "runningPermissionMode")?)))
            .collect()
    }

    pub fn sessions(&self) -> Vec<SourceSession> {
        self.rows
            .iter()
            .map(|row| {
                let requests = self.requests.get(&row.session_id);
                let room = self.rooms.iter().find(|room| room.has(&row.session_id));
                let kind = self.kind_of(row, room);
                let known = self.backgrounds.get(&row.session_id);
                let work = known.and_then(|known| known.background.as_ref()?.work());
                // 附的檔案在這台電腦上:看得到訊息的 Agent 都在這台才讀得到。
                let reads_here = room.map_or(row.runs_here, |room| {
                    self.rows.iter().all(|member| member.runs_here || !room.has(&member.session_id))
                });
                let session = row.session(self.summaries.get(&row.session_id), requests, room, kind, work, self.features, reads_here);
                with_item_requests(session, self.item_requests(&row.chat))
            })
            .chain(self.new_groups.iter().map(|group| self.new_group_session(group)))
            .chain(self.terminals.iter().map(|terminal| terminal.shown(self.prompts.get(&terminal.pane_key))))
            .collect()
    }

    fn new_group_session(&self, group: &NewGroup) -> SourceSession {
        let summary = self.summaries.get(&group.session_id);
        let row = Row::of_new_group(group);
        let mut session = row.session(summary, None, group.room(), Some(AgentChatKind::BotGroup), None, self.features, true);
        if summary.is_none_or(|summary| summary["status"].is_null()) {
            session.status = AgentStatus::Idle;
        }
        session
    }

    pub fn has_named_terminals(&self) -> bool {
        self.terminals.iter().any(|terminal| terminal.is_named_once)
    }

    pub fn readable_terminals(&self) -> Vec<(String, String)> {
        let readable = self.terminals.iter().filter(|terminal| terminal.transcript.is_some());
        readable
            .filter_map(|terminal| Some((terminal.session.key.clone(), terminal.session.conversation.clone()?)))
            .collect()
    }

    pub fn set_tabs(&mut self, list: &Value) {
        let snapshots = list["snapshots"].as_array().into_iter().flatten();
        let tabs = snapshots.flat_map(|snapshot| snapshot["tabs"].as_array().into_iter().flatten());
        let statuses: Vec<&Value> = tabs.filter(|tab| tab["type"] == "terminal").map(|tab| &tab["agentStatus"]).collect();
        for terminal in &mut self.terminals {
            let own = statuses.iter().find(|status| status["paneKey"] == terminal.pane_key.as_str());
            let is_working = terminal.session.status == AgentStatus::Working;
            terminal.session.activity = own
                .filter(|status| is_working && status["state"] == "working")
                .and_then(|status| activity(status));
            let id = terminal.session.conversation.as_deref().filter(|_| terminal.is_named_once);
            let mut named = statuses.iter().filter(|status| id.is_some() && status["orcaSessionId"].as_str() == id);
            let only = named
                .next()
                .filter(|status| named.next().is_none() && status["paneKey"] == terminal.pane_key.as_str());
            terminal.transcript = only.and_then(|status| Transcript::read(status, terminal.session.agent.as_deref()));
        }
    }

    pub fn transcript(&self, key: &str, conversation: &str) -> Result<Transcript, TranscriptStreamEnd> {
        let terminal = self.terminals.iter().find(|terminal| terminal.session.key == key);
        let terminal = terminal.ok_or(TranscriptStreamEnd::Absent)?;
        if terminal.session.conversation.as_deref() != Some(conversation) {
            return Err(TranscriptStreamEnd::Replaced);
        }
        terminal.transcript.clone().ok_or(TranscriptStreamEnd::Unreadable)
    }

    pub fn key_of_chat(&self, session_id: &str) -> Option<String> {
        self.rows.iter().find(|row| row.session_id == session_id).map(|row| row.key.clone())
    }

    pub fn key_of_terminal(&self, pane_key: &str) -> Option<String> {
        self.terminals
            .iter()
            .find(|terminal| terminal.pane_key == pane_key)
            .map(|terminal| terminal.session.key.clone())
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
            chat: text(row, "orcaSessionId")?,
            agent: text(row, "agent"),
            title: text(row, "title"),
            cwd: cwd(row),
            runs_here: runs_here(row),
            folder: row["worktreeId"].as_str().and_then(|id| id.strip_prefix(FOLDER_PREFIX)).map(str::to_owned),
        })
    }

    /// 和成員說過話之後 `agent.list` 給的是同一段:沒有清除過的對話,Orca 的識別碼就是 session id。
    fn of_new_group(group: &NewGroup) -> Row {
        Row {
            key: chat_key(group.session_id.clone()),
            session_id: group.session_id.clone(),
            chat: group.session_id.clone(),
            agent: Some(group.agent.clone()),
            title: group.room().map(|room| room.name.clone()),
            cwd: None,
            runs_here: true,
            folder: None,
        }
    }

    fn capabilities(&self, requests: Option<&Vec<SourceRequest>>, room: Option<&Room>, features: OrcaFeatures, reads_here: bool) -> Vec<AgentCapability> {
        let mut capabilities = vec![AgentCapability::Read];
        let mut takes_attachments = false;
        if sends_to(&self.session_id, features) {
            capabilities.push(AgentCapability::Send);
            takes_attachments = features.attaches;
        } else if room.is_some_and(|room| room.takes_posts) {
            capabilities.push(AgentCapability::PostToGroup);
            takes_attachments = features.group_attaches;
        }
        if features.stops {
            capabilities.push(AgentCapability::Stop);
        }
        if features.answers && requests.is_none_or(|requests| !requests.is_empty()) {
            capabilities.push(AgentCapability::Answer);
        }
        if takes_attachments && reads_here {
            capabilities.push(AgentCapability::Attach);
        }
        capabilities
    }

    #[allow(clippy::too_many_arguments)]
    fn session(
        &self,
        summary: Option<&Value>,
        requests: Option<&Vec<SourceRequest>>,
        room: Option<&Room>,
        chat_kind: Option<AgentChatKind>,
        background_work: Option<BackgroundWork>,
        features: OrcaFeatures,
        reads_here: bool,
    ) -> SourceSession {
        let launched_in = summary.and_then(|summary| summary["launchDirectory"].as_str()).map(str::to_owned);
        SourceSession {
            key: self.key.clone(),
            conversation: Some(self.session_id.clone()),
            agent: self.agent.clone(),
            status: status(summary),
            title: self.title.clone(),
            group_name: room.map(|room| room.name.clone()),
            group_member_count: room.and_then(|room| room.member_count),
            chat_kind,
            background_work,
            activity: summary.filter(|summary| summary["status"] == "working").and_then(activity),
            cwd: self.cwd.as_ref().and(launched_in).or_else(|| self.cwd.clone()),
            runs_here: self.runs_here,
            session: agent_session(self.agent.as_ref(), Some(&self.session_id)),
            // 清單不帶,狀態訂閱才有;Orca 還沒回報時不知道。
            agent_session_id: summary.and_then(|summary| text(&summary["providerSession"], "id")),
            has_ended: false,
            capabilities: self.capabilities(requests, room, features, reads_here),
            requests: requests.cloned().unwrap_or_default(),
        }
    }
}

/// 對話的狀態摘要與終端機的 `agentStatus` 都這樣說正在用的工具。
fn activity(reported: &Value) -> Option<SourceActivity> {
    Some(SourceActivity {
        tool: text(reported, "toolName")?,
        detail: text(reported, "toolInput"),
    })
}

impl Terminal {
    fn read(row: &Value, features: OrcaFeatures) -> Option<Terminal> {
        if row["kind"] != "terminal" {
            return None;
        }
        let (agent, session_id) = (text(row, "agent"), text(row, "orcaSessionId"));
        let pane_key = text(row, "paneKey")?;
        // 終端機結束後 Orca 仍列出 Agent,只是不帶 handle。
        let has_terminal = features.terminal_screen && text(row, "terminalHandle").is_some();
        let kind = agent
            .as_deref()
            .and_then(AgentKind::from_source)
            .filter(|_| has_terminal && session_id.is_some());
        let session = SourceSession {
            key: short_key(TERMINAL_KEY, &pane_key),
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
            group_name: None,
            group_member_count: None,
            chat_kind: None,
            background_work: None,
            activity: None,
            cwd: cwd(row),
            runs_here: runs_here(row),
            agent_session_id: None,
            // 終端機結束後 Orca 仍列出 Agent,只是不帶 handle。
            has_ended: text(row, "terminalHandle").is_none(),
            capabilities: has_terminal.then_some(AgentCapability::Terminal).into_iter().collect(),
            requests: Vec::new(),
        };
        Some(Terminal {
            pane_key,
            kind,
            session,
            is_named_once: false,
            transcript: None,
        })
    }

    fn shown(&self, prompt: Option<&TerminalPrompt>) -> SourceSession {
        let mut session = self.session.clone();
        if let Some(transcript) = &self.transcript {
            session.agent_session_id = Some(transcript.session_id.clone());
            session.capabilities.insert(0, AgentCapability::Read);
        }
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

/// 項目上有還沒回答的問題,這段對話就算「需要你」,也能回答。
fn with_item_requests<'a>(mut session: SourceSession, asked: impl Iterator<Item = &'a SourceRequest>) -> SourceSession {
    let mut asked = asked.peekable();
    if asked.peek().is_none() {
        return session;
    }
    session.status = AgentStatus::Blocked;
    if !session.capabilities.contains(&AgentCapability::Answer) {
        let attach = session.capabilities.iter().position(|capability| *capability == AgentCapability::Attach);
        let at = attach.unwrap_or(session.capabilities.len());
        session.capabilities.insert(at, AgentCapability::Answer);
    }
    session.requests.extend(asked.cloned());
    session
}

fn sends_to(session_id: &str, features: OrcaFeatures) -> bool {
    features.sends && !session_id.starts_with(BOT_GROUP_PREFIX)
}

/// 只說哪些對話正在命名、叫什麼名字,沒有狀態。Orca 訂閱時先送這種,再送真正的快照。
pub(super) fn is_naming_only(event: &Value) -> bool {
    event["namingActiveSessionIds"].is_array()
}

impl Transcript {
    fn read(status: &Value, listed_agent: Option<&str>) -> Option<Transcript> {
        let agent = text(status, "agentType").filter(|agent| Some(agent.as_str()) == listed_agent && READABLE_AGENTS.contains(&agent.as_str()))?;
        let session = &status["providerSession"];
        Some(Transcript {
            agent,
            session_id: text(session, "id")?,
            path: text(session, "transcriptPath"),
        })
    }
}

pub(super) fn is_terminal(key: &str) -> bool {
    key.split_once(':').is_some_and(|(kind, _)| kind == TERMINAL_KEY)
}

pub(super) fn chat_key(id: String) -> String {
    let is_plain = id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte));
    let fits = super::source::ID.len() + 1 + id.len() <= MAXIMUM_PANE_ID_LENGTH;
    if is_plain && fits { id } else { short_key("chat", &id) }
}

fn short_key(kind: &str, id: &str) -> String {
    format!("{kind}:{}", hex(&Sha256::digest(id)[..16]))
}

pub(super) fn text(row: &Value, field: &str) -> Option<String> {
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
    row["worktreeId"].as_str().filter(|_| runs_here(row)).and_then(worktree_path)
}

fn runs_here(row: &Value) -> bool {
    row["hostId"].is_null() || row["hostId"] == LOCAL_HOST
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

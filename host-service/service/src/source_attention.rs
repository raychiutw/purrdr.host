use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::agent_observer::{MAX_TAB_UTF16_UNITS, ObserverOptions, cut_to_utf16_units, direct_status, status_name};
use crate::agent_push;
use crate::agent_sessions::pane_id;
use crate::agent_source::{AgentSource, ReadAt, ReadRequest, SourceChange, SourceSession};
use crate::attention::AttentionDetector;
use crate::conversation::{ends_quietly, preview_of_page};
use crate::device_store::DeviceStore;
use crate::protocol::AgentStatus;
use crate::update_push::{HttpPushTransport, pairings};

const DONE: &str = "done";
const PREVIEW_MESSAGES: usize = 20;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(crate) struct SourcePushes {
    pub home: PathBuf,
    pub devices: DeviceStore,
    pub reminder_after: Duration,
    pub check_interval: Duration,
}

impl SourcePushes {
    pub(crate) fn new(home: PathBuf, devices: DeviceStore, options: &ObserverOptions) -> Self {
        SourcePushes {
            home,
            devices,
            reminder_after: options.reminder_after,
            check_interval: options.screen_check_interval,
        }
    }

    pub(crate) fn send(&self, source: &Arc<dyn AgentSource>, session: &SourceSession, status: &'static str, work_seconds: Option<u64>) {
        let Some(pane_id) = pane_id(source.as_ref(), session) else { return };
        let source = source.clone();
        let SourcePushes { home, devices, .. } = self.clone();
        let folder = session.cwd.as_deref().and_then(|cwd| cwd.rsplit(['/', '\\']).find(|name| !name.is_empty()));
        let workspace = cut_to_utf16_units(folder.unwrap_or(source.name()), MAX_TAB_UTF16_UNITS).to_owned();
        let agent = session.agent.as_deref().map(str::trim).filter(|agent| !agent.is_empty());
        let tab = agent.map(|agent| cut_to_utf16_units(agent, MAX_TAB_UTF16_UNITS).trim_end().to_owned());
        let muted_by = session.session.as_ref().map(|session| session.value.clone());
        let conversation = session.conversation.clone();
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || {
            let Ok(accepting) = devices.push_devices_accepting_agent_sources() else {
                return;
            };
            let mut pairings = pairings(&home.join(".purrdr"));
            pairings.retain(|pairing| pairing.push_device_id().is_some_and(|id| accepting.contains(&id)));
            if pairings.is_empty() {
                return;
            }
            let read = || runtime.block_on(last_reply(source.as_ref(), conversation.as_deref()));
            // Agent 之間的事做完、或沒有話要說,就不通知;讀不到時照常送,不漏掉通知。
            if status == DONE && runtime.block_on(is_between_agents(source.as_ref(), conversation.as_deref())) {
                return;
            }
            let mut finished_with = (status == DONE).then(read);
            if matches!(finished_with, Some(LastReply::Quiet)) {
                return;
            }
            let mut preview_source = || match finished_with.take().unwrap_or_else(read) {
                LastReply::Text(text) => Some(text),
                LastReply::Quiet | LastReply::Unknown => None,
            };
            agent_push::send_to(
                &pairings,
                &mut HttpPushTransport::default(),
                status,
                &workspace,
                &pane_id,
                muted_by.as_deref(),
                tab.as_deref(),
                work_seconds,
                false,
                &mut preview_source,
            );
        });
    }
}

pub(crate) struct SourceAttention {
    source: Arc<dyn AgentSource>,
    pushes: SourcePushes,
    detector: AttentionDetector,
    /// 每段對話上次顯示的狀態與 Agent 真正的狀態。
    statuses: HashMap<String, (AgentStatus, AgentStatus)>,
    has_listed: bool,
}

impl SourceAttention {
    pub(crate) fn new(source: Arc<dyn AgentSource>, pushes: SourcePushes) -> Self {
        SourceAttention {
            source,
            detector: AttentionDetector::new(Duration::MAX, pushes.reminder_after),
            pushes,
            statuses: HashMap::new(),
            has_listed: false,
        }
    }

    pub(crate) fn check_interval(&self) -> Duration {
        self.pushes.check_interval
    }

    pub(crate) fn observe(&mut self, change: &SourceChange) {
        match change {
            SourceChange::NotConfigured => {
                *self = SourceAttention::new(self.source.clone(), self.pushes.clone());
            }
            SourceChange::Unavailable(_) => {}
            SourceChange::Listed(sessions) => {
                self.statuses.retain(|key, _| sessions.iter().any(|session| session.key == *key));
                let may_push = std::mem::replace(&mut self.has_listed, true);
                for session in sessions {
                    self.update(session, false, may_push);
                }
            }
            SourceChange::Changed(session) => self.update(session, true, true),
            SourceChange::CaughtUp(session) => self.update(session, false, false),
            SourceChange::Removed { key } => {
                self.statuses.remove(key);
                self.detector.status(key, status_name(AgentStatus::Idle), Instant::now());
            }
        }
    }

    fn update(&mut self, session: &SourceSession, is_live: bool, may_push: bool) {
        let status = session.shown_status();
        if matches!(status, AgentStatus::Unknown | AgentStatus::Unrecognized) {
            return;
        }
        let now = Instant::now();
        let mut work_seconds = None;
        if is_live {
            if session.status == AgentStatus::Done {
                work_seconds = self.detector.finish_work(&session.key, now);
            }
            self.detector.status(&session.key, status_name(status), now);
        } else {
            self.detector.snapshot_status(&session.key, status_name(status), now);
        }
        // 讀不出來的那一下沿用上次的真實狀態,回到原樣才不會被當成新的變化。
        let real = match session.status {
            AgentStatus::Unknown | AgentStatus::Unrecognized => self.statuses.get(&session.key).map_or(session.status, |(_, real)| *real),
            known => known,
        };
        let previous = self.statuses.insert(session.key.clone(), (status, real));
        let shown = previous.map(|(shown, _)| shown);
        // 只是收掉了項目提問、Agent 早就做完了:那次「做完」不再通知。
        let is_withdrawal = status == AgentStatus::Done && previous == Some((AgentStatus::Blocked, AgentStatus::Done));
        let is_news = !is_withdrawal && shown != Some(status) && (shown.is_some() || status == AgentStatus::Blocked);
        // 項目提問開著時顯示的狀態一直是「需要你」:Agent 自己停下來等人或做完,看真實狀態。
        let is_news_under_it = shown == Some(AgentStatus::Blocked)
            && status == AgentStatus::Blocked
            && previous.is_some_and(|(_, before)| before != real)
            && matches!(real, AgentStatus::Blocked | AgentStatus::Done);
        let news = if is_news_under_it { Some(real) } else { is_news.then_some(status) };
        if may_push && let Some(kind) = news.and_then(direct_status) {
            self.pushes.send(&self.source, session, kind, work_seconds);
        }
    }

    pub(crate) fn remind(&mut self, sessions: &[SourceSession]) {
        for key in self.detector.reminders(Instant::now()) {
            let waiting = sessions
                .iter()
                .find(|session| session.key == key && session.shown_status() == AgentStatus::Blocked);
            if let Some(session) = waiting {
                self.pushes.send(&self.source, session, "reminder", None);
            }
        }
    }
}

/// 主 Agent 最後說的話。
enum LastReply {
    Text(String),
    /// 表示這一輪沒有要說的話。
    Quiet,
    /// 讀不到,或最後不是 Agent 說的話。
    Unknown,
}

async fn is_between_agents(source: &dyn AgentSource, conversation: Option<&str>) -> bool {
    let Some(conversation) = conversation else { return false };
    let checked = tokio::time::timeout(PREVIEW_TIMEOUT, source.is_between_agents(conversation)).await;
    checked.unwrap_or(false)
}

async fn last_reply(source: &dyn AgentSource, conversation: Option<&str>) -> LastReply {
    let Some(conversation) = conversation else { return LastReply::Unknown };
    let request = ReadRequest {
        at: ReadAt::Latest,
        limit: PREVIEW_MESSAGES,
        max_bytes: None,
        agent_messages: true,
    };
    let Ok(Ok(reading)) = tokio::time::timeout(PREVIEW_TIMEOUT, source.read(conversation, request)).await else {
        return LastReply::Unknown;
    };
    if ends_quietly(&reading.page) {
        return LastReply::Quiet;
    }
    let preview = preview_of_page(&reading.page, String::new(), None);
    preview
        .text
        .filter(|_| preview.is_from_user == Some(false))
        .map_or(LastReply::Unknown, LastReply::Text)
}

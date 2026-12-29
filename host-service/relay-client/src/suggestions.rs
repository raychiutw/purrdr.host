//! 建議提示詞:Agent 回完後建議使用者說的下一句。其他來源的跟著對話一起推送;herdr 的由主機判讀終端機畫面,有人要才讀。

use std::collections::BTreeSet;
use std::time::Duration;

use purrdr_protocol::{AgentStatus, ScreenReading, ScreenReadingState, ScreenStateItem, ServerMessage};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};

use crate::capability::Capability;
use crate::chats::{Refusal, list, subscribe};
use crate::conversation::ConversationId;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet, Stream};
use crate::screen;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestionChange {
    /// 現在建議這一句;原本有的不要了。文字是原文,可能有控制字元。
    Suggested(String),
    /// 沒有建議了。
    Withdrawn,
}

/// 一個對話的建議提示詞。放掉就不再讀。
pub struct Suggestions {
    pushed: watch::Receiver<Option<String>>,
    on_screen: Option<Feed<Option<String>>>,
    shown: Option<String>,
}

impl Suggestions {
    pub(crate) fn start(host: &Host, id: &ConversationId, mut pushed: watch::Receiver<Option<String>>) -> Self {
        if pushed.borrow().is_some() {
            pushed.mark_changed();
        }
        let on_screen = id.session().is_some().then(|| Feed::start(host.clone(), OnScreen::of(id.clone())));
        Suggestions {
            pushed,
            on_screen,
            shown: None,
        }
    }

    /// 建議變了才給。一開始當成沒有。
    /// 主機或這種 Agent 沒有建議、暫時讀不到,都是沒有,不是錯誤。`None` 是連線不在了,或 [`Conversation`](crate::Conversation) 已經放掉。可以取消。
    pub async fn next(&mut self) -> Option<SuggestionChange> {
        loop {
            let on_screen = async {
                match &mut self.on_screen {
                    Some(reading) => reading.next().await,
                    None => std::future::pending().await,
                }
            };
            let now = tokio::select! {
                changed = self.pushed.changed() => {
                    changed.ok()?;
                    self.pushed.borrow_and_update().clone()
                }
                read = on_screen => read?.unwrap_or_default(),
            };
            if now != self.shown {
                self.shown.clone_from(&now);
                return Some(now.map_or(SuggestionChange::Withdrawn, SuggestionChange::Suggested));
            }
        }
    }
}

/// Agent 回完之後才另外產生建議,第一次讀常常還沒有。同一段時間最多讀這麼多次。
const READS: u32 = 3;
const AGAIN: Duration = Duration::from_secs(4);

const EVENTS: [&str; 2] = ["pane.agent_detected", "pane.exited"];

/// herdr 不支援事件時隔多久重看一次。
const POLL: Duration = Duration::from_secs(30);

struct OnScreen {
    id: ConversationId,
    reads_left: u32,
    read_at: Instant,
}

struct Found {
    place: Option<Place>,
    /// 要跟著狀態的 Pane:這個對話的;還找不到時是全部,因為它的 session 可能比 Agent 晚出現。
    watched: BTreeSet<String>,
}

/// 這個對話的 Agent 現在在哪裡。
struct Place {
    pane: String,
    awaits_prompt: bool,
}

enum Step {
    LookAgain,
    /// 訂閱沒了,從頭來。
    StartOver,
}

impl OnScreen {
    fn of(id: ConversationId) -> Self {
        OnScreen {
            id,
            reads_left: READS,
            read_at: Instant::now(),
        }
    }

    fn read_afresh(&mut self) {
        self.reads_left = READS;
        self.read_at = Instant::now();
    }

    async fn find(&self, host: &Host) -> Result<Found, Error> {
        let listed = list(host).await?;
        let in_herdr = || listed.agents.iter().filter(|agent| agent.source.is_none());
        let mine = in_herdr().find(|agent| agent.session.as_ref().is_some_and(|session| ConversationId::of(session) == self.id));
        let place = mine.map(|agent| Place {
            pane: agent.pane_id.clone(),
            awaits_prompt: matches!(agent.status, AgentStatus::Done | AgentStatus::Idle),
        });
        let watched = match &place {
            Some(place) => BTreeSet::from([place.pane.clone()]),
            None => in_herdr().map(|agent| agent.pane_id.clone()).collect(),
        };
        Ok(Found { place, watched })
    }

    /// 等到該再看一次列表,途中讀畫面。
    async fn wait(&mut self, host: &Host, place: Option<&Place>, events: &mut Option<Stream>, outlet: &mut Outlet<Option<String>>) -> Result<Step, Error> {
        let waiting = place.filter(|place| place.awaits_prompt);
        if waiting.is_none() {
            outlet.publish(None).await;
        }
        loop {
            let event = async {
                match events.as_mut() {
                    Some(events) => events.next().await,
                    None => {
                        sleep(POLL).await;
                        None
                    }
                }
            };
            tokio::select! {
                event = event => {
                    let Some(stream) = events else {
                        self.read_afresh();
                        return Ok(Step::LookAgain);
                    };
                    return Ok(event.map_or(Step::StartOver, |event| self.heard(event, stream, place)));
                }
                () = sleep_until(self.read_at), if waiting.is_some() && self.reads_left > 0 => {}
            }
            let Some(place) = waiting else { continue };
            let screen = screen::read(host, &place.pane, ScreenStateItem::Suggestion).await?;
            let reading = Reading::of(screen.and_then(|screen| screen.suggestion));
            if let Some(stream) = events
                && let Some(event) = stream.ready()
            {
                return Ok(self.heard(event, stream, Some(place)));
            }
            self.reads_left = if reading == Reading::NotYet { self.reads_left - 1 } else { 0 };
            self.read_at = Instant::now() + AGAIN;
            outlet.publish(reading.text()).await;
        }
    }

    /// 已經到的事件一起處理。提到這個 Pane 的可能跑完了一輪又回到原來的狀態,所以重新讀。
    fn heard(&mut self, first: ServerMessage, events: &mut Stream, place: Option<&Place>) -> Step {
        for event in std::iter::once(first).chain(std::iter::from_fn(|| events.ready())) {
            match event {
                ServerMessage::EventsEnded(_) => return Step::StartOver,
                ServerMessage::SubscribedEvent(event) if event.pane_id.as_deref() == place.map(|place| place.pane.as_str()) => self.read_afresh(),
                _ => {}
            }
        }
        Step::LookAgain
    }
}

impl Follow for OnScreen {
    type Update = Option<String>;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<Option<String>>) -> Result<(), Error> {
        host.require(Capability::Suggestions)?;
        self.read_afresh();
        let mut found = self.find(host).await?;
        loop {
            let watched = found.watched;
            let mut events = match subscribe(host, &EVENTS, &watched).await {
                Ok(events) => Some(events),
                Err(Refusal::NoEvents) => None,
                Err(refusal) => return Err(refusal.into()),
            };
            found = self.find(host).await?;
            while found.watched == watched {
                match self.wait(host, found.place.as_ref(), &mut events, outlet).await? {
                    Step::LookAgain => found = self.find(host).await?,
                    Step::StartOver => {
                        outlet.publish(None).await;
                        return Ok(());
                    }
                }
            }
            outlet.publish(None).await;
            self.read_afresh();
        }
    }
}

#[derive(PartialEq)]
enum Reading {
    Suggested(String),
    NotYet,
    /// 這種 Agent 沒有建議。
    Never,
}

impl Reading {
    fn of(reading: Option<ScreenReading>) -> Self {
        match reading {
            Some(ScreenReading {
                state: ScreenReadingState::Text,
                text: Some(text),
            }) if !text.is_empty() => Reading::Suggested(text),
            Some(ScreenReading {
                state: ScreenReadingState::Unsupported,
                ..
            }) => Reading::Never,
            _ => Reading::NotYet,
        }
    }

    fn text(self) -> Option<String> {
        match self {
            Reading::Suggested(text) => Some(text),
            Reading::NotYet | Reading::Never => None,
        }
    }
}

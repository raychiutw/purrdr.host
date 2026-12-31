use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream, unfold};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::calls::{CallFailure, OrcaCalls, Reply, Subscription};
use super::chats::{Chats, Transcript};
use super::link::OrcaFeatures;
use super::messages::Message;
use super::native_messages::{is_left_out, is_withheld, message};
use super::paging::{Backwards, Bounds, RESUBSCRIBE_AFTER, UNREADABLE};
use crate::agent_kind::AgentKind;
use crate::agent_source::{ConversationChange, ReadAt, ReadRequest, SourceFailure};
use crate::conversation::{self, position_from_this_version, versioned_cursor};
use crate::protocol::{ConversationPage, ConversationProgress, TranscriptStreamEnd};
use crate::random_key::random_key;
use crate::text_format::hex;
use crate::transcript::TranscriptFailure;

const PAGE_ROWS: usize = 100;
const LEAST_PAGE_ROWS: usize = 20;
const FOLLOWED_ROWS: usize = 200;
const TABS_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE: &str = "purrdr-probe";
const NOT_OFFERED: [&str; 2] = ["method_not_found", "forbidden"];

#[derive(Clone, Default)]
pub(super) struct TranscriptAccess(Arc<Mutex<Option<bool>>>);

impl TranscriptAccess {
    fn known(&self) -> Option<bool> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn learn(&self, is_offered: bool) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(is_offered);
    }

    async fn is_offered(&self, calls: &OrcaCalls) -> bool {
        if let Some(known) = self.known() {
            return known;
        }
        match call(calls, "nativeChat.unsubscribe", json!({ "subscriptionId": PROBE })).await {
            Ok(_) => self.learn(true),
            Err(CallFailure::Refused(code)) if NOT_OFFERED.contains(&code.as_str()) => self.learn(false),
            Err(_) => {}
        }
        self.known() == Some(true)
    }

    fn note(&self, failure: &CallFailure) {
        if matches!(failure, CallFailure::Refused(code) if NOT_OFFERED.contains(&code.as_str())) {
            self.learn(false);
        }
    }
}

async fn call(calls: &OrcaCalls, method: &'static str, params: Value) -> Reply {
    tokio::time::timeout(TABS_TIMEOUT, calls.call(method, params))
        .await
        .unwrap_or(Err(CallFailure::NoAnswer))
}

pub(super) async fn find_transcripts(calls: &OrcaCalls, chats: &mut Chats, access: &TranscriptAccess) -> Result<(), CallFailure> {
    if !chats.has_named_terminals() {
        return Ok(());
    }
    let is_offered = access.is_offered(calls).await;
    if access.known().is_none() {
        return Err(CallFailure::NoAnswer);
    }
    let tabs = if is_offered {
        match call(calls, "session.tabs.listAll", Value::Null).await {
            Ok(tabs) => tabs,
            Err(CallFailure::Refused(_)) => Value::Null,
            Err(failure) => return Err(failure),
        }
    } else {
        Value::Null
    };
    chats.set_tabs(&tabs);
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
struct Position {
    offset: u64,
    epoch: String,
    row: Option<String>,
}

impl Position {
    fn after(newest: Option<&Row>, epoch: &str) -> Position {
        Position {
            offset: newest.map_or(0, |row| row.offset),
            epoch: epoch.to_owned(),
            row: newest.map(Row::digest),
        }
    }

    fn parse(cursor: &str) -> Option<Position> {
        let mut fields = position_from_this_version(cursor)?.split('.');
        let position = Position {
            offset: fields.next()?.parse().ok()?,
            epoch: fields.next()?.to_owned(),
            row: fields.next().map(str::to_owned),
        };
        fields.next().is_none().then_some(position)
    }

    fn cursor(&self) -> String {
        let row = self.row.iter().map(|row| format!(".{row}")).collect::<String>();
        versioned_cursor(&format!("{}.{}{row}", self.offset, self.epoch))
    }
}

fn digest(text: &str) -> String {
    hex(&Sha256::digest(text)[..8])
}

#[derive(Debug, Clone)]
struct Row {
    offset: u64,
    is_mutable: bool,
    id: String,
    order: Value,
    timestamp: Value,
    is_left_out: bool,
    is_withheld: bool,
    message: Option<Message>,
}

impl Row {
    fn read(row: &Value, agent_messages: bool) -> Option<Row> {
        let offset = row["transcriptOffset"].as_u64();
        Some(Row {
            offset: offset.or_else(|| row["transcriptOrder"].as_u64())?,
            is_mutable: offset.is_some(),
            id: row["id"].as_str()?.to_owned(),
            order: row["transcriptOrder"].clone(),
            timestamp: row["timestamp"].clone(),
            is_left_out: is_left_out(row),
            is_withheld: is_withheld(row, agent_messages),
            message: message(row, agent_messages),
        })
    }

    fn digest(&self) -> String {
        digest(&format!("{}\n{}", self.id, self.timestamp))
    }

    fn resume_after(&self) -> Option<Value> {
        let is_known = !self.is_mutable && self.order.is_u64();
        is_known.then(|| json!({ "id": self.id, "transcriptOrder": self.order, "timestamp": self.timestamp }))
    }
}

fn rows(page: &Value, agent_messages: bool) -> Vec<Row> {
    let rows = page["messages"].as_array().into_iter().flatten();
    rows.filter_map(|row| Row::read(row, agent_messages)).collect()
}

fn shown(rows: &[Row]) -> Vec<Message> {
    rows.iter().filter_map(|row| row.message.clone()).collect()
}

fn bytes(rows: &[Row]) -> u64 {
    rows.iter()
        .filter_map(|row| row.message.as_ref())
        .map(|message| message.text.len() as u64)
        .sum()
}

#[derive(Clone)]
struct Located {
    transcript: Transcript,
    path: Option<String>,
}

impl Located {
    fn epoch(&self) -> String {
        digest(&self.transcript.session_id)
    }

    /// 對話紀錄裡的 context 用量與待辦,和 herdr 同一份算法。
    async fn progress(&self) -> Option<ConversationProgress> {
        let path = PathBuf::from(self.transcript.path.as_ref()?);
        let agent = AgentKind::from_source(&self.transcript.agent)?;
        let reading = tokio::task::spawn_blocking(move || conversation::facts_of(&path, agent));
        let read = reading.await.ok()?.ok()?.page_progress()?;
        (read.context.is_some() || read.todos.is_some() || read.todos_known.is_some()).then_some(ConversationProgress {
            permission_mode: None,
            observed_permission_modes: None,
            ..read
        })
    }

    fn params(&self, limit: usize) -> Value {
        let mut params = json!({
            "agent": self.transcript.agent,
            "sessionId": self.transcript.session_id,
            "limit": limit,
            "capabilities": { "transcriptPending": 1, "transcriptSourceOrder": 1 },
        });
        if let Some(path) = &self.path {
            params["transcriptPath"] = json!(path);
        }
        params
    }
}

struct Page {
    rows: Vec<Row>,
    has_older: bool,
}

impl Page {
    fn shown(&self, reset: bool, epoch: &str) -> ConversationPage {
        let older = self.rows.first().filter(|_| self.has_older).map(|oldest| Position {
            offset: oldest.offset,
            epoch: epoch.to_owned(),
            row: None,
        });
        ConversationPage {
            suggestion: None,
            reset,
            messages: shown(&self.rows).into_iter().map(|message| message.text).collect(),
            cursor: None,
            older_cursor: older.as_ref().map(Position::cursor),
            metadata: None,
            progress: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct TerminalConversation {
    pub calls: OrcaCalls,
    pub features: OrcaFeatures,
    pub access: TranscriptAccess,
    pub key: String,
    pub id: String,
    pub context_poll: Duration,
}

enum Lost {
    Ended(TranscriptStreamEnd),
    Unavailable,
}

impl From<Lost> for SourceFailure {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::Ended(_) => SourceFailure::Conversation(TranscriptFailure::NotAllowed),
            Lost::Unavailable => SourceFailure::Unavailable,
        }
    }
}

impl TerminalConversation {
    /// Orca 回報的對話紀錄位置;讀不到就是 `None`。
    pub async fn transcript_path(&self) -> Result<Option<PathBuf>, SourceFailure> {
        match self.locate().await {
            Ok(located) => Ok(located.transcript.path.map(PathBuf::from)),
            Err(Lost::Ended(_)) => Ok(None),
            Err(Lost::Unavailable) => Err(SourceFailure::Unavailable),
        }
    }

    pub async fn read(self, request: ReadRequest) -> Result<(ConversationPage, BoxStream<'static, ConversationChange>), SourceFailure> {
        let bounds = Bounds::of(&request);
        let mut located = self.locate().await?;
        let epoch = located.epoch();
        let position = |cursor: &str| Position::parse(cursor).filter(|position| position.epoch == epoch);
        let resumed = match &request.at {
            ReadAt::Before(cursor) => {
                let before = position(cursor).map(|position| position.offset);
                let page = self.backwards(&mut located, before, bounds).await?;
                let mut shown = page.shown(before.is_none(), &epoch);
                if before.is_none() {
                    shown.cursor = Some(Position::after(page.rows.last(), &epoch).cursor());
                }
                if before.is_none() {
                    shown.progress = located.progress().await;
                }
                return Ok((shown, stream::empty().boxed()));
            }
            ReadAt::After(cursor) => match position(cursor) {
                Some(position) => self.since(&mut located, &position, bounds).await?,
                None => None,
            },
            ReadAt::Latest => None,
        };
        let mut updates = Updates {
            conversation: self,
            bounds,
            subscription: None,
            floor: 0,
            newest: None,
            sent: HashMap::new(),
            epoch: epoch.clone(),
            uses_path: false,
            transcript: None,
            progress: None,
            measured: None,
        };
        let page = match resumed {
            Some((newest, rows)) => {
                updates.floor = newest.offset;
                updates.newest = Some(newest);
                updates.uses_path = located.path.is_some();
                updates.take(rows)
            }
            None => updates.start_over(&mut located).await?,
        };
        let mut page = page;
        updates.transcript = Some(located);
        updates.progress = None;
        updates.measured = None;
        page.progress = updates.changed_progress().await;
        let updates = unfold(Some(updates), |updates| async move { updates?.next().await });
        Ok((page, updates.boxed()))
    }

    async fn locate(&self) -> Result<Located, Lost> {
        let mut found = self.look_up().await?;
        if found == Err(TranscriptStreamEnd::Unreadable) {
            found = self.look_up().await?;
        }
        match found {
            Ok(transcript) => Ok(Located { transcript, path: None }),
            Err(why) => Err(Lost::Ended(why)),
        }
    }

    async fn look_up(&self) -> Result<Result<Transcript, TranscriptStreamEnd>, Lost> {
        let mut chats = Chats::new(self.features);
        let unavailable = |_| Lost::Unavailable;
        super::source::list(&self.calls, &mut chats).await.map_err(unavailable)?;
        find_transcripts(&self.calls, &mut chats, &self.access).await.map_err(unavailable)?;
        Ok(chats.transcript(&self.key, &self.id))
    }

    async fn page(&self, located: &mut Located, before: Option<u64>, limit: usize) -> Result<Option<Value>, SourceFailure> {
        loop {
            let mut params = located.params(limit);
            if let Some(before) = before {
                params["beforeOffset"] = json!(before);
            }
            let page = self.calls.call("nativeChat.readSession", params).await.map_err(|failure| {
                self.access.note(&failure);
                match failure {
                    CallFailure::Refused(_) => UNREADABLE,
                    _ => SourceFailure::Unavailable,
                }
            })?;
            if page["messages"].is_array() {
                return Ok(Some(page));
            }
            if page["notFound"] != true {
                return Err(UNREADABLE);
            }
            if located.path.is_some() || located.transcript.path.is_none() {
                return Ok(None);
            }
            located.path.clone_from(&located.transcript.path);
        }
    }

    async fn backwards(&self, located: &mut Located, mut before: Option<u64>, bounds: Bounds) -> Result<Page, SourceFailure> {
        let mut read = Backwards::new(bounds);
        let finish = |read: Backwards<Vec<Row>>, has_older| Page {
            rows: read.oldest_first().flatten().collect(),
            has_older,
        };
        loop {
            let limit = (read.missing() * 2).clamp(LEAST_PAGE_ROWS, PAGE_ROWS);
            let Some(page) = self.page(located, before, limit).await? else {
                return Ok(finish(read, false));
            };
            let rows = rows(&page, bounds.agent_messages);
            let groups: Vec<Vec<Row>> = rows.chunk_by(|first, second| first.offset == second.offset).map(<[Row]>::to_vec).collect();
            for group in groups.into_iter().rev() {
                let (messages, bytes) = (shown(&group).len(), bytes(&group));
                if !read.take_if_it_fits(group, messages, bytes) {
                    return Ok(finish(read, true));
                }
            }
            let has_older = page["hasMore"] == true;
            if !has_older || read.missing() == 0 {
                return Ok(finish(read, has_older));
            }
            let next = page["beforeOffset"].as_u64();
            let is_older = next.is_some_and(|next| before.is_none_or(|before| next < before));
            if !is_older {
                return Err(UNREADABLE);
            }
            before = next;
        }
    }

    async fn since(&self, located: &mut Located, position: &Position, bounds: Bounds) -> Result<Option<(Row, Vec<Row>)>, SourceFailure> {
        let Some(page) = self.page(located, None, FOLLOWED_ROWS).await? else {
            return Ok(None);
        };
        let mut rows = rows(&page, bounds.agent_messages);
        let is_held = |row: &Row| !row.is_mutable && row.offset == position.offset && Some(row.digest()) == position.row;
        let Some(held) = rows.iter().rposition(is_held) else { return Ok(None) };
        let newer = rows.split_off(held + 1);
        let fits = bytes(&newer) <= bounds.max_bytes && !newer.iter().any(|row| row.is_withheld);
        Ok(rows.pop().filter(|_| fits).map(|held| (held, newer)))
    }

    fn subscribe(&self, located: &Located, newest: Option<&Row>) -> Option<Subscription> {
        let subscription_id = format!("purrdr-{}", random_key()?);
        let mut params = located.params(FOLLOWED_ROWS);
        params["subscriptionId"] = json!(subscription_id);
        if let Some(held) = newest.and_then(Row::resume_after) {
            params["resumeAfter"] = held;
        }
        let unsubscribe = |_: &str| Some(("nativeChat.unsubscribe", json!({ "subscriptionId": subscription_id })));
        Some(self.calls.subscribe("nativeChat.subscribe", params, unsubscribe))
    }
}

struct Updates {
    conversation: TerminalConversation,
    bounds: Bounds,
    subscription: Option<Subscription>,
    floor: u64,
    newest: Option<Row>,
    sent: HashMap<String, String>,
    epoch: String,
    uses_path: bool,
    transcript: Option<Located>,
    progress: Option<ConversationProgress>,
    /// 上次算進度時對話紀錄的大小與修改時間;沒變就不重讀。
    measured: Option<(u64, SystemTime)>,
}

impl Updates {
    async fn next(mut self) -> Option<(ConversationChange, Option<Self>)> {
        match self.next_page().await {
            Ok(page) => Some((ConversationChange::Page(Box::new(page)), Some(self))),
            Err(why) => Some((ConversationChange::Ended(why), None)),
        }
    }

    async fn next_page(&mut self) -> Result<ConversationPage, TranscriptStreamEnd> {
        const BROKEN: TranscriptStreamEnd = TranscriptStreamEnd::Unreadable;
        loop {
            let subscription = match &mut self.subscription {
                Some(following) => following,
                None => {
                    let mut located = self.locate().await?;
                    if located.epoch() != self.epoch {
                        return self.start_over(&mut located).await.map_err(|_| BROKEN);
                    }
                    located.path = located.transcript.path.clone().filter(|_| self.uses_path);
                    let subscription = self.conversation.subscribe(&located, self.newest.as_ref()).ok_or(BROKEN)?;
                    self.subscription.insert(subscription)
                }
            };
            let event = tokio::select! {
                event = subscription.next() => event,
                () = tokio::time::sleep(self.conversation.context_poll) => {
                    // 有些用量行不是訊息(Codex 的 token_count),Orca 不會為它送事件。
                    if let Some(progress) = self.changed_progress().await {
                        return Ok(self.progress_page(progress));
                    }
                    continue;
                }
            };
            let event = match event {
                Ok(event) => event,
                Err(failure @ CallFailure::Refused(_)) => {
                    self.conversation.access.note(&failure);
                    return Err(BROKEN);
                }
                Err(_) => json!({ "type": "end" }),
            };
            let rows = rows(&event, self.bounds.agent_messages);
            let page = match event["type"].as_str() {
                Some("snapshot") if event["pending"] == true => None,
                Some("snapshot") if event["error"].is_string() => return Err(BROKEN),
                Some("snapshot") if !self.follows_on(&rows, event["hasMore"] == true) => Some(self.restart().await?),
                Some("snapshot" | "appended") if self.leaves_out_a_new_row(&rows) || self.withholds_a_sent_row(&rows) => Some(self.restart().await?),
                Some("snapshot" | "appended") => Some(self.take(rows)).filter(|page| !page.messages.is_empty()),
                Some("replacement") => Some(self.restart().await?),
                Some("end") => {
                    if self.conversation.calls.is_closed() {
                        return Err(BROKEN);
                    }
                    self.subscription = None;
                    tokio::time::sleep(RESUBSCRIBE_AFTER).await;
                    None
                }
                _ => None,
            };
            if let Some(mut page) = page {
                page.progress = self.changed_progress().await;
                return Ok(page);
            }
        }
    }

    async fn changed_progress(&mut self) -> Option<ConversationProgress> {
        let located = self.transcript.as_ref()?;
        let size_and_time = std::fs::metadata(located.transcript.path.as_ref()?)
            .ok()
            .and_then(|file| Some((file.len(), file.modified().ok()?)));
        if size_and_time.is_some() && size_and_time == self.measured {
            return None;
        }
        let progress = located.progress().await;
        self.measured = size_and_time;
        let progress = progress?;
        if self.progress.as_ref() == Some(&progress) {
            return None;
        }
        self.progress = Some(progress.clone());
        Some(progress)
    }

    fn progress_page(&self, progress: ConversationProgress) -> ConversationPage {
        ConversationPage {
            suggestion: None,
            reset: false,
            messages: Vec::new(),
            cursor: Some(Position::after(self.newest.as_ref(), &self.epoch).cursor()),
            older_cursor: None,
            metadata: None,
            progress: Some(progress),
        }
    }

    async fn locate(&self) -> Result<Located, TranscriptStreamEnd> {
        self.conversation.locate().await.map_err(|lost| match lost {
            Lost::Ended(why) => why,
            Lost::Unavailable => TranscriptStreamEnd::Unreadable,
        })
    }

    fn follows_on(&self, rows: &[Row], has_older: bool) -> bool {
        match &self.newest {
            Some(newest) => rows.iter().any(|row| row.offset == newest.offset && row.digest() == newest.digest()),
            None => !has_older,
        }
    }

    fn leaves_out_a_new_row(&self, rows: &[Row]) -> bool {
        rows.iter().any(|row| row.is_left_out && self.is_new(row))
    }

    fn withholds_a_sent_row(&self, rows: &[Row]) -> bool {
        rows.iter().any(|row| row.is_withheld && self.sent.contains_key(&row.id))
    }

    fn is_new(&self, row: &Row) -> bool {
        self.newest.as_ref().is_none_or(|newest| row.offset > newest.offset)
    }

    fn take(&mut self, rows: Vec<Row>) -> ConversationPage {
        let mut messages = Vec::new();
        for row in rows {
            let is_new = self.is_new(&row);
            let is_changed = row.is_mutable && row.offset >= self.floor && !row.is_left_out;
            if let Some(message) = row.message.clone().filter(|_| is_new || is_changed)
                && self.sent.get(&message.id) != Some(&message.text)
            {
                self.sent.insert(message.id, message.text.clone());
                messages.push(message.text);
            }
            if is_new || self.newest.as_ref().is_some_and(|newest| newest.offset == row.offset) {
                self.newest = Some(row);
            }
        }
        ConversationPage {
            suggestion: None,
            reset: false,
            messages,
            cursor: Some(Position::after(self.newest.as_ref(), &self.epoch).cursor()),
            older_cursor: None,
            metadata: None,
            progress: None,
        }
    }

    async fn restart(&mut self) -> Result<ConversationPage, TranscriptStreamEnd> {
        let mut located = self.locate().await?;
        self.start_over(&mut located).await.map_err(|_| TranscriptStreamEnd::Unreadable)
    }

    async fn start_over(&mut self, located: &mut Located) -> Result<ConversationPage, SourceFailure> {
        self.progress = None;
        self.measured = None;
        self.subscription = None;
        let page = self.conversation.backwards(located, None, self.bounds).await?;
        self.epoch = located.epoch();
        self.uses_path = located.path.is_some();
        self.floor = page.rows.first().map_or(0, |row| row.offset);
        self.newest = page.rows.last().cloned();
        self.sent = shown(&page.rows).into_iter().map(|message| (message.id, message.text)).collect();
        self.transcript = Some(Located {
            transcript: located.transcript.clone(),
            path: located.path.clone(),
        });
        Ok(ConversationPage {
            cursor: Some(Position::after(self.newest.as_ref(), &self.epoch).cursor()),
            ..page.shown(true, &self.epoch)
        })
    }
}

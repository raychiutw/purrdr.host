use std::collections::HashMap;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream, unfold};
use serde_json::{Value, json};

use super::agent_mail::AgentMail;
use super::calls::{CallFailure, OrcaCalls, Subscription};
use super::messages::{Message, is_withheld, message_ids, messages};
use super::options::{self, ContextReading};
use super::paging::{Backwards, Bounds, RESUBSCRIBE_AFTER, UNREADABLE};
use crate::agent_source::{ConversationChange, ReadAt, ReadRequest, SourceFailure};
use crate::conversation::{MAX_PAGE_MESSAGES, position_from_this_version, versioned_cursor};
use crate::message_text::redact;
use crate::protocol::{ConversationPage, ConversationProgress, ConversationSuggestion, TranscriptStreamEnd};

const PAGE_ITEMS: usize = 200;
const LEAST_PAGE_ITEMS: usize = 20;
/// 往前找一輪的開頭最多讀幾頁。
const TURN_PAGES: usize = 10;

#[derive(Debug, Clone, PartialEq)]
struct Position {
    sequence: u64,
    floor: u64,
    epoch: String,
}

impl Position {
    fn parse(cursor: &str) -> Option<Position> {
        let mut fields = position_from_this_version(cursor)?.splitn(3, '.');
        Some(Position {
            sequence: fields.next()?.parse().ok()?,
            floor: fields.next()?.parse().ok()?,
            epoch: fields.next()?.to_owned(),
        })
    }

    fn cursor(&self) -> String {
        versioned_cursor(&format!("{}.{}.{}", self.sequence, self.floor, self.epoch))
    }

    fn for_orca(&self) -> Value {
        json!({ "epoch": self.epoch, "sequence": self.sequence })
    }
}

fn place(cursor: &Value) -> Option<(u64, &str)> {
    Some((cursor["sequence"].as_u64()?, cursor["epoch"].as_str()?))
}

struct Entry {
    sequence: u64,
    messages: Vec<Message>,
}

impl Entry {
    fn bytes(&self) -> u64 {
        self.messages.iter().map(|message| message.text.len() as u64).sum()
    }
}

fn entries(items: &[Value], agent_messages: bool) -> Vec<Entry> {
    let mut items: Vec<&Value> = items.iter().filter(|item| item["sequence"].is_u64()).collect();
    items.sort_by_key(|item| (item["sequence"].as_u64(), item["sequenceIndex"].as_u64()));
    let mut entries: Vec<Entry> = Vec::new();
    for item in items {
        let sequence = item["sequence"].as_u64().unwrap_or_default();
        match entries.last_mut() {
            Some(entry) if entry.sequence == sequence => entry.messages.extend(messages(item, agent_messages)),
            _ => entries.push(Entry {
                sequence,
                messages: messages(item, agent_messages),
            }),
        }
    }
    entries
}

struct Snapshot {
    page: ConversationPage,
    position: Position,
    messages: Vec<Message>,
}

#[derive(Clone)]
pub(super) struct Conversation {
    calls: OrcaCalls,
    session_id: String,
    suggests: bool,
}

impl Conversation {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn calls(&self) -> &OrcaCalls {
        &self.calls
    }

    pub fn new(calls: OrcaCalls, session_id: &str, suggests: bool) -> Self {
        Conversation {
            calls,
            session_id: session_id.to_owned(),
            suggests,
        }
    }

    pub async fn read(self, request: ReadRequest) -> Result<(ConversationPage, BoxStream<'static, ConversationChange>), SourceFailure> {
        let bounds = Bounds::of(&request);
        let mut resumed_from = None;
        let snapshot = match request.at {
            ReadAt::Before(cursor) => {
                let page = match Position::parse(&cursor) {
                    Some(position) => self.older(position, bounds).await?,
                    None => None,
                };
                let page = match page {
                    Some(page) => page,
                    None => {
                        let mut page = self.latest(bounds).await?.page;
                        page.progress = progress(&self.context().await);
                        page
                    }
                };
                return Ok((page, stream::empty().boxed()));
            }
            ReadAt::After(cursor) => match Position::parse(&cursor) {
                Some(position) => {
                    let sequence = position.sequence;
                    let resumed = self.since(position, bounds).await?;
                    resumed_from = resumed.as_ref().map(|_| sequence);
                    resumed
                }
                None => None,
            },
            ReadAt::Latest => None,
        };
        let mut snapshot = match snapshot {
            Some(snapshot) => snapshot,
            None => self.latest(bounds).await?,
        };
        let context = self.context().await;
        snapshot.page.progress = progress(&context);
        snapshot.page.suggestion = self.cleared_suggestion();
        let updates = Updates {
            context,
            suggestion: None,
            sent: snapshot.messages.into_iter().map(|message| (message.id, message.text)).collect(),
            position: snapshot.position,
            resumed_from,
            conversation: self,
            bounds,
            subscription: None,
        };
        let updates = unfold(Some(updates), |updates| async move { updates?.next().await });
        Ok((snapshot.page, updates.boxed()))
    }

    /// 拿掉 app 手上的建議;現在的值訂閱後由 Orca 重述。
    fn cleared_suggestion(&self) -> Option<ConversationSuggestion> {
        self.suggests.then_some(ConversationSuggestion { text: None })
    }

    async fn context(&self) -> ContextReading {
        ContextReading::of_options(options::read(&self.calls, &self.session_id).await.as_ref())
    }

    async fn history(&self, direction: &str, cursor: Option<Value>, limit: usize) -> Result<Option<Value>, SourceFailure> {
        let mut params = json!({ "sessionId": self.session_id, "direction": direction, "limit": limit });
        if let Some(cursor) = cursor {
            params["cursor"] = cursor;
        }
        let mut result = self.calls.call("agentSession.history", params).await.map_err(|failure| match failure {
            CallFailure::Refused(_) => UNREADABLE,
            CallFailure::NotSent | CallFailure::Disconnected | CallFailure::NoAnswer => SourceFailure::Unavailable,
        })?;
        Ok((result["ok"] == true).then(|| result["page"].take()))
    }

    /// 最近做完的一輪是不是 Agent 之間的事:開始它的不是使用者,途中使用者也沒說話。找不到開頭時不是。
    pub async fn is_between_agents(&self) -> bool {
        let mut page = self.history("tail", None, PAGE_ITEMS).await;
        let mut person_spoke_during: Vec<Value> = Vec::new();
        let mut has_found_the_turn = false;
        for _ in 0..TURN_PAGES {
            let Ok(Some(read)) = page else { return false };
            for item in read["items"].as_array().into_iter().flatten().rev() {
                let body = &item["body"];
                if item["agentId"].is_string() {
                    continue;
                }
                if body["kind"] == "turn" && body["state"] != "running" && !has_found_the_turn {
                    if person_spoke_during.contains(&item["itemId"]) {
                        return false;
                    }
                    has_found_the_turn = true;
                } else if body["kind"] == "message" && body["role"] == "user" {
                    let is_from_an_agent = AgentMail::of_message(body).is_some();
                    let during = &item["turnScope"]["turnItemId"];
                    if has_found_the_turn && during.is_null() {
                        return is_from_an_agent;
                    }
                    if !is_from_an_agent && !during.is_null() {
                        person_spoke_during.push(during.clone());
                    }
                }
            }
            if read["hasOlder"] != true {
                return false;
            }
            page = self.history("before", Some(read["window"]["nextCursor"].clone()), PAGE_ITEMS).await;
        }
        false
    }

    async fn latest(&self, bounds: Bounds) -> Result<Snapshot, SourceFailure> {
        let tail = self.history("tail", None, page_items(bounds.limit)).await?.ok_or(UNREADABLE)?;
        let live = if tail["liveCursor"].is_object() {
            &tail["liveCursor"]
        } else {
            &tail["window"]["nextCursor"]
        };
        let (sequence, epoch) = place(live).ok_or(UNREADABLE)?;
        let (sequence, epoch) = (sequence, epoch.to_owned());
        let slice = self.backwards(tail, bounds).await?.ok_or(UNREADABLE)?;
        let position = Position {
            sequence,
            floor: slice.floor(),
            epoch,
        };
        Ok(Snapshot {
            page: ConversationPage {
                reset: true,
                cursor: Some(position.cursor()),
                ..slice.page(&position.epoch)
            },
            position,
            messages: slice.messages,
        })
    }

    async fn older(&self, position: Position, bounds: Bounds) -> Result<Option<ConversationPage>, SourceFailure> {
        let Some(first) = self.history("before", Some(position.for_orca()), page_items(bounds.limit)).await? else {
            return Ok(None);
        };
        let slice = self.backwards(first, bounds).await?;
        Ok(slice.map(|slice| slice.page(&position.epoch)))
    }

    async fn backwards(&self, mut page: Value, bounds: Bounds) -> Result<Option<Slice>, SourceFailure> {
        let mut read = Backwards::new(bounds);
        loop {
            for entry in entries(page["items"].as_array().map_or(&[], Vec::as_slice), bounds.agent_messages)
                .into_iter()
                .rev()
            {
                let (messages, size) = (entry.messages.len(), entry.bytes());
                if !read.take_if_it_fits(entry, messages, size) {
                    return Ok(Some(Slice::new(read, true)));
                }
            }
            let has_older = page["hasOlder"] == true;
            if !has_older || read.missing() == 0 {
                return Ok(Some(Slice::new(read, has_older)));
            }
            let next = page["window"]["nextCursor"].take();
            let Some((sequence, _)) = place(&next) else { return Ok(None) };
            if read.oldest().is_some_and(|entry| sequence > entry.sequence) {
                return Ok(None);
            }
            page = match self.history("before", Some(next), page_items(read.missing())).await? {
                Some(page) => page,
                None => return Ok(None),
            };
        }
    }

    async fn since(&self, position: Position, bounds: Bounds) -> Result<Option<Snapshot>, SourceFailure> {
        let mut reached = position.clone();
        let mut items: HashMap<String, Value> = HashMap::new();
        loop {
            let Some(mut page) = self.history("after", Some(reached.for_orca()), PAGE_ITEMS).await? else {
                return Ok(None);
            };
            if page["removedItemIds"].as_array().is_some_and(|removed| !removed.is_empty()) {
                return Ok(None);
            }
            if let Value::Array(changed) = page["items"].take() {
                items.extend(changed.into_iter().filter_map(|item| Some((item["itemId"].as_str()?.to_owned(), item))));
            }
            let Some((sequence, _)) = place(&page["window"]["nextCursor"]) else {
                return Ok(None);
            };
            let has_advanced = sequence > reached.sequence;
            reached.sequence = sequence.max(reached.sequence);
            if page["hasNewer"] != true {
                break;
            }
            if !has_advanced || items.len() > MAX_PAGE_MESSAGES {
                return Ok(None);
            }
        }
        let items: Vec<Value> = items.into_values().collect();
        if items.iter().any(|item| is_withheld(item, bounds.agent_messages)) {
            return Ok(None);
        }
        let messages = visible(&items, reached.floor, bounds.agent_messages);
        if messages.iter().map(|message| message.text.len() as u64).sum::<u64>() > bounds.max_bytes {
            return Ok(None);
        }
        Ok(Some(Snapshot {
            page: page_of(&messages, Some(&reached)),
            position: reached,
            messages,
        }))
    }

    fn subscribe(&self, position: &Position) -> Subscription {
        let mut params = json!({ "sessionId": self.session_id, "cursor": position.for_orca() });
        if self.suggests {
            params["capabilities"] = json!({ "promptSuggestions": 1 });
        }
        self.calls.subscribe("agentSession.subscribe", params, |id| {
            Some(("agentSession.unsubscribe", json!({ "sessionId": self.session_id, "subscriptionId": id })))
        })
    }
}

fn page_items(wanted: usize) -> usize {
    (wanted * 2).clamp(LEAST_PAGE_ITEMS, PAGE_ITEMS)
}

fn visible(items: &[Value], floor: u64, agent_messages: bool) -> Vec<Message> {
    let shown = entries(items, agent_messages).into_iter().filter(|entry| entry.sequence >= floor);
    shown.flat_map(|entry| entry.messages).collect()
}

fn progress(context: &ContextReading) -> Option<ConversationProgress> {
    context.context().map(|context| ConversationProgress {
        context: Some(context),
        todos: None,
        todos_known: None,
        permission_mode: None,
        observed_permission_modes: None,
    })
}

fn page_of(messages: &[Message], position: Option<&Position>) -> ConversationPage {
    ConversationPage {
        suggestion: None,
        reset: false,
        messages: messages.iter().map(|message| message.text.clone()).collect(),
        cursor: position.map(Position::cursor),
        older_cursor: None,
        metadata: None,
        progress: None,
    }
}

struct Slice {
    messages: Vec<Message>,
    oldest: Option<u64>,
    has_older: bool,
}

impl Slice {
    fn new(read: Backwards<Entry>, has_older: bool) -> Self {
        Slice {
            oldest: read.oldest().map(|entry| entry.sequence),
            messages: read.oldest_first().flat_map(|entry| entry.messages).collect(),
            has_older,
        }
    }

    fn floor(&self) -> u64 {
        self.oldest.filter(|_| self.has_older).unwrap_or_default()
    }

    fn page(&self, epoch: &str) -> ConversationPage {
        let older = self.oldest.filter(|_| self.has_older).map(|oldest| Position {
            sequence: oldest,
            floor: oldest,
            epoch: epoch.to_owned(),
        });
        ConversationPage {
            older_cursor: older.as_ref().map(Position::cursor),
            ..page_of(&self.messages, None)
        }
    }
}

struct Updates {
    conversation: Conversation,
    position: Position,
    /// app 從這個序號接著讀;在它之前寫的項目,app 手上可能有,而 `sent` 沒有。從頭讀的是 `None`。
    resumed_from: Option<u64>,
    bounds: Bounds,
    subscription: Option<Subscription>,
    sent: HashMap<String, String>,
    context: ContextReading,
    /// app 手上的建議提示詞。
    suggestion: Option<String>,
}

impl Updates {
    async fn next(mut self) -> Option<(ConversationChange, Option<Self>)> {
        loop {
            let conversation = &self.conversation;
            let position = &self.position;
            let subscription = self.subscription.get_or_insert_with(|| conversation.subscribe(position));
            let event = match subscription.next().await {
                Ok(event) => event,
                Err(CallFailure::Refused(_)) => return Some((ConversationChange::Ended(TranscriptStreamEnd::Unreadable), None)),
                Err(CallFailure::NotSent | CallFailure::Disconnected | CallFailure::NoAnswer) => json!({ "type": "end" }),
            };
            let page = match event["type"].as_str() {
                Some("batch") if !self.takes_back_a_message(&event["batch"]) => {
                    let context = self.follow_context(&event).await;
                    let suggestion = self.follow_suggestion(&event);
                    let page = self.advance(&event["batch"]);
                    (page.is_some() || context.is_some() || suggestion.is_some()).then(|| ConversationPage {
                        progress: context,
                        suggestion,
                        ..page.unwrap_or_else(|| page_of(&[], Some(&self.position)))
                    })
                }
                Some("batch" | "snapshot" | "reset") => match self.start_over().await {
                    Ok(page) => Some(page),
                    Err(_) => return Some((ConversationChange::Ended(TranscriptStreamEnd::Unreadable), None)),
                },
                Some("end") => {
                    if self.conversation.calls.is_closed() {
                        return Some((ConversationChange::Ended(TranscriptStreamEnd::Unreadable), None));
                    }
                    self.subscription = None;
                    tokio::time::sleep(RESUBSCRIBE_AFTER).await;
                    None
                }
                _ => None,
            };
            if let Some(page) = page {
                return Some((ConversationChange::Page(Box::new(page)), Some(self)));
            }
        }
    }

    /// 這個事件讓 context 用量變了才回新的進度;`contextUsage: null` 是即時讀數清掉,回頭讀存下的。
    async fn follow_context(&mut self, event: &Value) -> Option<ConversationProgress> {
        let usage = event.get("contextUsage")?;
        let before = self.context.context();
        if usage.is_null() {
            self.context = self.conversation.context().await;
        } else {
            self.context.merge(usage);
        }
        progress(&self.context).filter(|_| self.context.context() != before)
    }

    /// 這個事件換掉或拿掉了建議才有值。
    fn follow_suggestion(&mut self, event: &Value) -> Option<ConversationSuggestion> {
        let text = event.get("promptSuggestion")?["text"].as_str().map(redact);
        if text == self.suggestion {
            return None;
        }
        self.suggestion.clone_from(&text);
        Some(ConversationSuggestion { text })
    }

    /// 送出過的訊息被移除,或改成不送的安靜回覆。
    fn takes_back_a_message(&self, batch: &Value) -> bool {
        let mut removed = batch["removedItemIds"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let mut changed = batch["items"].as_array().into_iter().flatten();
        removed.any(|id| message_ids(id).iter().any(|id| self.sent.contains_key(id)))
            || changed.any(|item| is_withheld(item, self.bounds.agent_messages) && self.may_hold(item))
    }

    fn may_hold(&self, item: &Value) -> bool {
        let was_sent = item["itemId"].as_str().is_some_and(|id| self.sent.contains_key(id));
        was_sent
            || item["sequence"]
                .as_u64()
                .is_some_and(|sequence| self.resumed_from.is_some_and(|from| sequence <= from))
    }

    fn advance(&mut self, batch: &Value) -> Option<ConversationPage> {
        if let Some((sequence, _)) = place(&batch["cursor"]) {
            self.position.sequence = sequence.max(self.position.sequence);
        }
        let items = batch["items"].as_array().map(Vec::as_slice).unwrap_or_default();
        let mut messages = visible(items, self.position.floor, self.bounds.agent_messages);
        messages.retain(|message| self.sent.get(&message.id) != Some(&message.text));
        if messages.is_empty() {
            return None;
        }
        self.sent.extend(messages.iter().map(|message| (message.id.clone(), message.text.clone())));
        Some(page_of(&messages, Some(&self.position)))
    }

    async fn start_over(&mut self) -> Result<ConversationPage, SourceFailure> {
        self.subscription = None;
        let snapshot = self.conversation.latest(self.bounds).await?;
        self.sent = snapshot.messages.into_iter().map(|message| (message.id, message.text)).collect();
        self.position = snapshot.position;
        self.resumed_from = None;
        self.context = self.conversation.context().await;
        let mut page = snapshot.page;
        page.progress = progress(&self.context);
        page.suggestion = self.conversation.cleared_suggestion();
        self.suggestion = None;
        Ok(page)
    }
}

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream, unfold};
use serde_json::{Value, json};

use super::calls::{CallFailure, OrcaCalls, Subscription};
use super::messages::{Message, message_ids, messages};
use crate::agent_source::{ConversationChange, ReadAt, ReadRequest, SourceFailure};
use crate::conversation::{MAX_PAGE_MESSAGES, snapshot_max_bytes};
use crate::protocol::{ConversationPage, TranscriptStreamEnd};
use crate::transcript::TranscriptFailure;

const PAGE_ITEMS: usize = 200;
const LEAST_PAGE_ITEMS: usize = 20;
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
struct Position {
    sequence: u64,
    floor: u64,
    epoch: String,
}

impl Position {
    fn parse(cursor: &str) -> Option<Position> {
        let mut fields = cursor.splitn(3, '.');
        Some(Position {
            sequence: fields.next()?.parse().ok()?,
            floor: fields.next()?.parse().ok()?,
            epoch: fields.next()?.to_owned(),
        })
    }

    fn cursor(&self) -> String {
        format!("{}.{}.{}", self.sequence, self.floor, self.epoch)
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

fn entries(items: &[Value]) -> Vec<Entry> {
    let mut items: Vec<&Value> = items.iter().filter(|item| item["sequence"].is_u64()).collect();
    items.sort_by_key(|item| (item["sequence"].as_u64(), item["sequenceIndex"].as_u64()));
    let mut entries: Vec<Entry> = Vec::new();
    for item in items {
        let sequence = item["sequence"].as_u64().unwrap_or_default();
        match entries.last_mut() {
            Some(entry) if entry.sequence == sequence => entry.messages.extend(messages(item)),
            _ => entries.push(Entry {
                sequence,
                messages: messages(item),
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

#[derive(Debug, Clone, Copy)]
struct Bounds {
    limit: usize,
    max_bytes: u64,
}

#[derive(Clone)]
pub(super) struct Conversation {
    calls: OrcaCalls,
    session_id: String,
}

impl Conversation {
    pub fn new(calls: OrcaCalls, session_id: &str) -> Self {
        Conversation {
            calls,
            session_id: session_id.to_owned(),
        }
    }

    pub async fn read(self, request: ReadRequest) -> Result<(ConversationPage, BoxStream<'static, ConversationChange>), SourceFailure> {
        let bounds = Bounds {
            limit: request.limit.clamp(1, MAX_PAGE_MESSAGES),
            max_bytes: snapshot_max_bytes(request.max_bytes),
        };
        let snapshot = match request.at {
            ReadAt::Before(cursor) => {
                let page = match Position::parse(&cursor) {
                    Some(position) => self.older(position, bounds).await?,
                    None => None,
                };
                let page = match page {
                    Some(page) => page,
                    None => self.latest(bounds).await?.page,
                };
                return Ok((page, stream::empty().boxed()));
            }
            ReadAt::After(cursor) => match Position::parse(&cursor) {
                Some(position) => self.since(position, bounds).await?,
                None => None,
            },
            ReadAt::Latest => None,
        };
        let snapshot = match snapshot {
            Some(snapshot) => snapshot,
            None => self.latest(bounds).await?,
        };
        let updates = Updates {
            sent: snapshot.messages.into_iter().map(|message| (message.id, message.text)).collect(),
            position: snapshot.position,
            conversation: self,
            bounds,
            subscription: None,
        };
        let updates = unfold(Some(updates), |updates| async move { updates?.next().await });
        Ok((snapshot.page, updates.boxed()))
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
        let mut newest_first: Vec<Entry> = Vec::new();
        let mut count = 0;
        let mut bytes = 0;
        loop {
            for entry in entries(page["items"].as_array().map_or(&[], Vec::as_slice)).into_iter().rev() {
                let (messages, size) = (entry.messages.len(), entry.bytes());
                let is_full = count > 0 && messages > 0 && (count + messages > bounds.limit || bytes + size > bounds.max_bytes);
                if is_full {
                    return Ok(Some(Slice::new(newest_first, true)));
                }
                count += messages;
                bytes += size;
                newest_first.push(entry);
            }
            let has_older = page["hasOlder"] == true;
            if !has_older || count >= bounds.limit {
                return Ok(Some(Slice::new(newest_first, has_older)));
            }
            let next = page["window"]["nextCursor"].take();
            let Some((sequence, _)) = place(&next) else { return Ok(None) };
            if newest_first.last().is_some_and(|entry| sequence > entry.sequence) {
                return Ok(None);
            }
            page = match self.history("before", Some(next), page_items(bounds.limit - count)).await? {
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
        let messages = visible(&items, reached.floor);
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
        let params = json!({ "sessionId": self.session_id, "cursor": position.for_orca() });
        self.calls.subscribe("agentSession.subscribe", params, |id| {
            Some(("agentSession.unsubscribe", json!({ "sessionId": self.session_id, "subscriptionId": id })))
        })
    }
}

const UNREADABLE: SourceFailure = SourceFailure::Conversation(TranscriptFailure::Unreadable);

fn page_items(wanted: usize) -> usize {
    (wanted * 2).clamp(LEAST_PAGE_ITEMS, PAGE_ITEMS)
}

fn visible(items: &[Value], floor: u64) -> Vec<Message> {
    let shown = entries(items).into_iter().filter(|entry| entry.sequence >= floor);
    shown.flat_map(|entry| entry.messages).collect()
}

fn page_of(messages: &[Message], position: Option<&Position>) -> ConversationPage {
    ConversationPage {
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
    fn new(newest_first: Vec<Entry>, has_older: bool) -> Self {
        Slice {
            oldest: newest_first.last().map(|entry| entry.sequence),
            messages: newest_first.into_iter().rev().flat_map(|entry| entry.messages).collect(),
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
    bounds: Bounds,
    subscription: Option<Subscription>,
    sent: HashMap<String, String>,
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
                Some("batch") if !self.removes_a_message(&event["batch"]) => self.advance(&event["batch"]),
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

    fn removes_a_message(&self, batch: &Value) -> bool {
        let mut removed = batch["removedItemIds"].as_array().into_iter().flatten().filter_map(Value::as_str);
        removed.any(|id| message_ids(id).iter().any(|id| self.sent.contains_key(id)))
    }

    fn advance(&mut self, batch: &Value) -> Option<ConversationPage> {
        if let Some((sequence, _)) = place(&batch["cursor"]) {
            self.position.sequence = sequence.max(self.position.sequence);
        }
        let mut messages = visible(batch["items"].as_array().map_or(&[], Vec::as_slice), self.position.floor);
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
        Ok(snapshot.page)
    }
}

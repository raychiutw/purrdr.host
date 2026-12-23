use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::orca::secure_channel::answer_hello;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const SECRET: [u8; 32] = [0x22; 32];
pub const PUBLIC_KEY: &str = "D6poTtKIZ7l/Smot7l34zpdOdrcBjj8iocTPJnhXDyA=";

pub fn pairing_link(overrides: &Value) -> String {
    let mut offer = json!({
        "v": 2,
        "endpoint": "ws://127.0.0.1:6768",
        "deviceToken": TOKEN,
        "publicKeyB64": PUBLIC_KEY,
        "pairedDeviceId": "device-1",
        "scope": "mobile",
    });
    for (field, value) in overrides.as_object().unwrap() {
        if value.is_null() {
            offer.as_object_mut().unwrap().remove(field);
        } else {
            offer[field] = value.clone();
        }
    }
    format!("orca://pair?code={}", URL_SAFE_NO_PAD.encode(offer.to_string()))
}

pub fn recorded_status() -> Value {
    let path = super::package_directory().join("../../fixtures/orca-1.4.319/status.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    Normal,
    RefusesHandshake,
    HangsUp,
    GoesSilent,
}

pub fn recorded_chat(agent: &str) -> Vec<Value> {
    let path = super::package_directory().join(format!("../../fixtures/orca-1.4.319/chat.{agent}.jsonl"));
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

/// 錄到的核准或提問中,第 `index` 個等待中的項目。
pub fn recorded_request(agent: &str, kind: &str, index: usize) -> Value {
    let mut found: Vec<Value> = Vec::new();
    for item in recorded_chat(agent)
        .iter()
        .flat_map(|event| event["batch"]["items"].as_array().cloned().unwrap_or_default())
    {
        let is_waiting = item["body"]["kind"] == kind && item["body"]["resolution"]["state"] == "pending";
        if is_waiting && found.iter().all(|known| known["itemId"] != item["itemId"]) {
            found.push(item);
        }
    }
    found.swap_remove(index)
}

#[derive(Default)]
struct Journal {
    epoch: String,
    sequence: u64,
    items: HashMap<String, Value>,
    writes: Vec<(u64, String)>,
    removals: Vec<(u64, String)>,
    latest_turn: Option<(String, &'static str)>,
    turns: u64,
    loses_answers: bool,
    is_between_turns: bool,
    ignores_stops: bool,
    waiting_cards: u64,
}

impl Journal {
    fn cursor(&self, sequence: u64) -> Value {
        json!({ "epoch": self.epoch, "sequence": sequence })
    }

    fn write(&mut self, item: Value) {
        let id = item["itemId"].as_str().unwrap().to_owned();
        self.writes.push((self.sequence, id.clone()));
        self.items.insert(id, item);
    }

    fn ordered(&self) -> Vec<&Value> {
        let mut items: Vec<&Value> = self.items.values().collect();
        items.sort_by_key(|item| (item["sequence"].as_u64(), item["sequenceIndex"].as_u64()));
        items
    }

    fn page(&self, direction: &str, items: Vec<Value>, next: u64, has_older: bool, has_newer: bool, removed: Vec<&String>) -> Value {
        let edge = |item: Option<&Value>| item.map(|item| self.cursor(item["sequence"].as_u64().unwrap()));
        json!({
            "epoch": self.epoch, "direction": direction, "removedItemIds": removed,
            "window": { "oldest": edge(items.first()), "newest": edge(items.last()), "nextCursor": self.cursor(next) },
            "liveCursor": self.cursor(self.sequence), "hasOlder": has_older, "hasNewer": has_newer, "items": items,
            "latestTurn": self.latest_turn.as_ref().map(|(id, state)| json!({ "itemId": format!("orca:{id}"), "observedAt": 1_767_225_600_000_u64,
                "turn": { "turnId": id, "state": state } })),
            "working": self.is_working(),
        })
    }

    fn is_working(&self) -> bool {
        self.is_between_turns || self.running_turn().is_some()
    }

    fn running_turn(&self) -> Option<&str> {
        self.latest_turn.as_ref().filter(|(_, state)| *state == "running").map(|(id, _)| id.as_str())
    }

    fn begin_turn(&mut self) {
        self.turns += 1;
        self.is_between_turns = false;
        self.latest_turn = Some((format!("turn-{}", self.turns), "running"));
    }

    fn end_turn(&mut self) {
        self.is_between_turns = false;
        self.cancel_requests();
        if let Some((_, state)) = &mut self.latest_turn {
            *state = "completed";
        }
    }

    fn is_asking(&self) -> bool {
        !self.pending().is_empty()
    }

    fn pending(&self) -> Vec<Value> {
        let asks = |item: &&Value| matches!(item["body"]["kind"].as_str(), Some("approval" | "question")) && item["body"]["resolution"]["state"] == "pending";
        self.ordered().into_iter().filter(asks).cloned().collect()
    }

    fn cancel_requests(&mut self) {
        for item in self.pending() {
            self.resolve(item["itemId"].as_str().unwrap(), json!({ "state": "cancelled" }));
        }
    }

    fn resolve(&mut self, item_id: &str, resolution: Value) -> u64 {
        self.sequence += 1;
        let mut item = self.items[item_id].clone();
        let revision = item["revision"].as_u64().unwrap() + 1;
        item["revision"] = json!(revision);
        merge(&mut item["body"]["resolution"], resolution);
        self.write(item);
        revision
    }

    fn current_requests(&self, session: &str, params: &Value) -> Value {
        const PIECE: usize = 200;
        let requests: Vec<char> = json!(self.pending()).to_string().chars().collect();
        let version = format!("00000000-0000-4000-8000-{:012}", self.sequence + 1);
        let marker = json!({ "contract": "agent-session.current-requests.v1", "sessionId": session, "epoch": self.epoch, "publisher": "p",
            "revision": self.sequence + 1, "owner": "o", "version": version });
        if params["version"] != version.as_str() {
            return json!({ "marker": marker, "json": "", "nextCursor": 0, "restart": true });
        }
        let from = params["cursor"].as_u64().unwrap_or(0) as usize;
        let to = requests.len().min(from + PIECE);
        let next = if to == requests.len() { Value::Null } else { json!(to) };
        json!({ "marker": marker, "json": requests[from..to].iter().collect::<String>(), "nextCursor": next })
    }

    fn take_answer(&mut self, kind: &str, fields: &serde_json::Map<String, Value>) -> Result<Value, Value> {
        let gone = |reason: &str| refusal("agent_session_operation_invalid", reason, "拒絕的原因");
        let id = fields["itemId"].as_str().unwrap();
        let item = self.items.get(id).cloned().ok_or_else(|| gone("promptGone"))?;
        let body = &item["body"];
        if body["kind"] != kind {
            return Err(gone("promptGone"));
        }
        let given = if kind == "approval" {
            let option = body["options"].as_array().unwrap().iter().find(|option| option["id"] == fields["optionId"]);
            let takes_words = fields
                .get("feedback")
                .is_none_or(|_| body["declineFeedback"] == true && option.is_some_and(|option| option["intent"] == "reject_once"));
            let mut given = json!({ "selectedOptionId": option.filter(|_| takes_words).ok_or_else(|| gone("optionRejected"))?["id"] });
            if let Some(feedback) = fields.get("feedback") {
                given["feedback"] = feedback.clone();
            }
            given
        } else {
            let questions = body["questions"].as_array().cloned().unwrap_or_else(|| {
                let mut question = body.clone();
                question["id"] = body.get("freeTextQuestionId").cloned().unwrap_or(json!("q1"));
                vec![question]
            });
            let answers = fields["answers"].as_array().unwrap();
            let is_valid = answers.len() == questions.len()
                && questions.iter().all(|question| {
                    answers.iter().any(|answer| {
                        let chosen = answer["optionIds"].as_array().unwrap();
                        let offered = question["options"].as_array().unwrap();
                        let count = chosen.len() + usize::from(answer["other"].is_string());
                        answer["questionId"] == question["id"]
                            && chosen.iter().all(|id| offered.iter().any(|option| option["id"] == *id))
                            && (answer.get("other").is_none() || question["freeTextQuestionId"].is_string())
                            && (count == 1 || question["multiSelect"] == true && count > 0)
                    })
                });
            if !is_valid {
                return Err(gone("optionRejected"));
            }
            json!({ "selectedOptionId": "packed", "answers": answers })
        };
        let resolution = &body["resolution"];
        if item["revision"] != fields["expectedRevision"] || resolution["state"] != "pending" {
            let is_same = resolution["state"] == "resolved" && given.as_object().unwrap().iter().all(|(field, value)| resolution[field] == *value);
            if is_same {
                return Ok(json!({ "itemId": id, "revision": item["revision"], "resolution": resolution }));
            }
            let is_moved = item["revision"] != fields["expectedRevision"];
            let (code, reason) = if is_moved {
                ("agent_session_item_revision_stale", "promptMoved")
            } else {
                ("agent_session_already_resolved", "promptAlreadyResolved")
            };
            let mut refused = refusal(code, reason, "拒絕的原因");
            refused["refusal"]["details"]["currentRevision"] = item["revision"].clone();
            refused["refusal"]["details"]["resolution"] = resolution.clone();
            return Err(refused);
        }
        let mut resolved =
            json!({ "state": "resolved", "resolvedBy": "device-1", "resolvedAt": 1_767_225_662_526_u64, "resolvedByDevice": { "kind": "current" } });
        merge(&mut resolved, given);
        let revision = self.resolve(id, resolved);
        let resolution = self.items[id]["body"]["resolution"].clone();
        if self.loses_answers {
            self.sequence += 1;
            let status = format!("{id}#delivery").replace('%', "%25").replace(':', "%3A").replace('#', "%23");
            self.write(json!({ "itemId": format!("orca:{status}"), "revision": 1, "sequence": self.sequence, "body": { "kind": "status", "text": "Orca could not confirm the answer." } }));
        } else if kind == "question" {
            self.resolve(id, json!({ "delivered": true }));
        }
        Ok(json!({ "itemId": id, "revision": revision, "resolution": resolution }))
    }

    fn backwards(&self, direction: &str, before: u64, limit: usize) -> Value {
        let older: Vec<Value> = self
            .ordered()
            .into_iter()
            .filter(|item| item["sequence"].as_u64().unwrap() < before)
            .cloned()
            .collect();
        let items = older[older.len().saturating_sub(limit)..].to_vec();
        let next = items.first().map_or(before.min(self.sequence), |item| item["sequence"].as_u64().unwrap());
        self.page(direction, items.clone(), next, older.len() > items.len(), false, Vec::new())
    }

    fn forwards(&self, after: u64, limit: u64) -> Value {
        let through = self.sequence.min(after + limit);
        let window = |sequence: &u64| *sequence > after && *sequence <= through;
        let touched: Vec<&String> = self.writes.iter().filter(|(sequence, _)| window(sequence)).map(|(_, id)| id).collect();
        let removed = self.removals.iter().filter(|(sequence, _)| window(sequence)).map(|(_, id)| id).collect();
        let items = self
            .ordered()
            .into_iter()
            .filter(|item| touched.iter().any(|id| item["itemId"] == id.as_str()))
            .cloned()
            .collect();
        self.page("after", items, through, after > 0, through < self.sequence, removed)
    }

    fn history(&self, params: &Value) -> Value {
        let limit = params["limit"].as_u64().unwrap_or(40);
        assert!((1..=200).contains(&limit), "{params}");
        let cursor = &params["cursor"];
        let direction = params["direction"].as_str().unwrap();
        let sequence = cursor["sequence"].as_u64();
        if direction != "tail" && (cursor["epoch"] != self.epoch || sequence.is_none_or(|sequence| sequence > self.sequence)) {
            return json!({ "ok": false, "reset": "epoch_mismatch", "page": self.backwards("tail", u64::MAX, limit as usize) });
        }
        let page = match direction {
            "tail" => self.backwards("tail", u64::MAX, limit as usize),
            "before" => self.backwards("before", sequence.unwrap(), limit as usize),
            _ => self.forwards(sequence.unwrap(), limit),
        };
        json!({ "ok": true, "page": page })
    }
}

#[derive(Default)]
struct Chats {
    rows: Vec<Value>,
    summaries: BTreeMap<String, Value>,
    journals: HashMap<String, Journal>,
    operations: HashMap<String, (String, Value)>,
}

pub enum Answer {
    HangsUp,
    Result(Value),
    Error(Value),
}

fn refusal(code: &str, reason: &str, message: &str) -> Value {
    json!({ "ok": false, "refusal": { "code": code, "message": message, "details": { "reason": reason } } })
}

fn canonical(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let fields: BTreeMap<&String, &Value> = fields.iter().collect();
            let fields: Vec<String> = fields.into_iter().map(|(key, value)| format!("{}:{}", json!(key), canonical(value))).collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(values) => format!("[{}]", values.iter().map(canonical).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

impl Chats {
    fn mutate(&mut self, method: &str, params: &Value) -> Result<Value, &'static str> {
        let mut fields = params.as_object().unwrap().clone();
        let envelope = fields.remove("envelope").ok_or("invalid_argument")?;
        let (allowed, signed_method): (&[&str], _) = match method {
            "agentSession.send" => (&["body", "delivery"], method),
            "agentSession.cancel" => (&["turnId"], method),
            "agentSession.respondToApproval" => (&["itemId", "expectedRevision", "optionId", "feedback"], "agentSession.respondTo:approval"),
            _ => (&["itemId", "expectedRevision", "answers"], "agentSession.respondTo:question"),
        };
        let id = envelope["clientOperationId"].as_str().ok_or("invalid_argument")?.to_owned();
        let session = envelope["sessionId"].as_str().ok_or("invalid_argument")?.to_owned();
        if !fields.keys().all(|field| allowed.contains(&field.as_str())) || envelope.as_object().unwrap().len() != 4 {
            return Err("invalid_argument");
        }
        let signed = canonical(&json!({ "method": signed_method, "sessionId": session, "fields": fields }));
        let fingerprint: String = Sha256::digest(signed).iter().map(|byte| format!("{byte:02x}")).collect();
        if envelope["payloadFingerprint"] != fingerprint.as_str() {
            return Ok(refusal(
                "agent_session_operation_conflict",
                "fingerprintMismatch",
                "The payload does not match.",
            ));
        }
        let is_well_formed = id.split_once('-').is_some_and(|(time, entropy)| {
            time.len() == 13 && time.bytes().all(|byte| byte.is_ascii_digit()) && entropy.len() == 32 && entropy.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if !is_well_formed {
            return Ok(refusal(
                "agent_session_operation_invalid",
                "operationIdInvalid",
                "The operation id is not valid.",
            ));
        }
        let accepted =
            |value: Value, replayed: bool| json!({ "ok": true, "replayed": replayed, "fence": 1, "cursor": { "epoch": "e", "sequence": 1 }, "value": value });
        if let Some((known, value)) = self.operations.get(&id) {
            return Ok(if *known == fingerprint {
                accepted(value.clone(), true)
            } else {
                refusal("agent_session_operation_conflict", "operationIdReused", "The operation id was reused.")
            });
        }
        let Some(journal) = self.journals.get_mut(&session) else {
            return Ok(refusal(
                "agent_session_ownership_unknown",
                "sessionNotAttached",
                "This host holds no attached session by that id.",
            ));
        };
        let (value, replayed_value) = if method == "agentSession.send" {
            let value = journal.receive(&id, &fingerprint);
            (value.clone(), value)
        } else if let Some(kind) = signed_method.strip_prefix("agentSession.respondTo:") {
            match journal.take_answer(kind, &fields) {
                Ok(value) => (value.clone(), value),
                Err(refused) => return Ok(refused),
            }
        } else {
            let turn = fields.get("turnId");
            let reaches = turn.map_or(journal.is_working(), |turn| journal.running_turn() == turn.as_str());
            if reaches && !journal.ignores_stops {
                journal.end_turn();
            }
            let answer = |cancelled: bool| {
                let mut value = json!({ "cancelled": cancelled });
                if let Some(turn) = turn {
                    value["turnId"] = turn.clone();
                }
                value
            };
            (answer(reaches), answer(false))
        };
        self.summarize(&session);
        self.operations.insert(id, (fingerprint, replayed_value));
        Ok(accepted(value, false))
    }

    fn summarize(&mut self, session: &str) {
        let journal = &self.journals[session];
        if let Some(summary) = self.summaries.get_mut(session) {
            summary["status"] = json!(match (journal.is_asking(), journal.is_working()) {
                (true, _) => "attention",
                (false, true) => "working",
                (false, false) => "idle",
            });
        }
    }
}

impl Journal {
    fn receive(&mut self, id: &str, fingerprint: &str) -> Value {
        if self.is_working() {
            self.waiting_cards += 1;
            return json!({ "clientMessageId": id, "queued": { "messageId": id, "position": self.waiting_cards, "state": "waiting" } });
        }
        self.begin_turn();
        json!({ "clientMessageId": id, "submission": { "clientMessageId": id, "fence": 1, "payloadFingerprint": fingerprint,
            "dispatchState": "pending", "providerItemId": null, "reason": null, "submittedAt": 1_767_225_600_000_u64, "resolvedAt": null,
            "submittedSequence": 1, "handoverRecorded": true, "origin": "client", "source": { "kind": "user" } } })
    }
}

enum Subscribed {
    Statuses(BTreeMap<String, Value>),
    Chat { session: String, after: u64 },
}

impl Subscribed {
    fn news(&mut self, chats: &Chats) -> Vec<Value> {
        match self {
            Subscribed::Statuses(sent) => {
                let removed: Vec<String> = sent.keys().filter(|id| !chats.summaries.contains_key(*id)).cloned().collect();
                let changed = chats.summaries.iter().filter(|(id, summary)| sent.get(*id) != Some(summary));
                let mut events: Vec<Value> = changed.map(|(_, session)| json!({ "type": "status", "session": session })).collect();
                if !removed.is_empty() {
                    events.push(json!({ "type": "removed", "sessionIds": removed }));
                }
                *sent = chats.summaries.clone();
                events
            }
            Subscribed::Chat { session, after } => {
                let journal = &chats.journals[session.as_str()];
                if journal.sequence <= *after {
                    return Vec::new();
                }
                let page = journal.forwards(*after, u64::from(u32::MAX));
                *after = journal.sequence;
                vec![json!({ "type": "batch", "sessionId": session, "fence": 1,
                    "batch": { "cursor": page["window"]["nextCursor"], "items": page["items"], "removedItemIds": page["removedItemIds"], "submissions": [] } })]
            }
        }
    }
}

struct Shared {
    chats: Mutex<Chats>,
    chats_changed: tokio::sync::watch::Sender<()>,
    refused_method: Mutex<Option<&'static str>>,
    action_answer: Mutex<Option<Answer>>,
    first: Mutex<Option<(String, Value)>>,
    behavior: Mutex<Behavior>,
    status: Mutex<Value>,
    paired: Mutex<bool>,
    dials: Mutex<Vec<Instant>>,
    received: Mutex<Vec<Value>>,
    revoked: tokio::sync::Notify,
}

pub struct FakeOrca {
    shared: Arc<Shared>,
    address: SocketAddr,
    server: Option<JoinHandle<()>>,
}

impl FakeOrca {
    pub async fn start() -> Self {
        let mut orca = FakeOrca {
            shared: Arc::new(Shared {
                chats: Mutex::default(),
                chats_changed: tokio::sync::watch::channel(()).0,
                refused_method: Mutex::new(None),
                action_answer: Mutex::new(None),
                first: Mutex::new(None),
                behavior: Mutex::new(Behavior::Normal),
                status: Mutex::new(recorded_status()),
                paired: Mutex::new(true),
                dials: Mutex::default(),
                received: Mutex::default(),
                revoked: tokio::sync::Notify::new(),
            }),
            address: "127.0.0.1:0".parse().unwrap(),
            server: None,
        };
        orca.listen().await;
        orca
    }

    pub async fn listen(&mut self) {
        let listener = TcpListener::bind(self.address).await.unwrap();
        self.address = listener.local_addr().unwrap();
        let shared = self.shared.clone();
        self.server = Some(tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                shared.dials.lock().unwrap().push(Instant::now());
                let shared = shared.clone();
                connections.spawn(async move {
                    let _ = serve(stream, &shared).await;
                });
            }
        }));
    }

    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
    }

    pub fn link(&self) -> String {
        pairing_link(&json!({ "endpoint": format!("ws://{}", self.address) }))
    }

    pub fn behave(&self, behavior: Behavior) {
        *self.shared.behavior.lock().unwrap() = behavior;
    }

    pub fn set_status(&self, change: impl FnOnce(&mut Value)) {
        change(&mut self.shared.status.lock().unwrap());
    }

    pub fn revoke(&self) {
        *self.shared.paired.lock().unwrap() = false;
        self.shared.revoked.notify_waiters();
    }

    fn change_chats<T>(&self, change: impl FnOnce(&mut Chats) -> T) -> T {
        let changed = change(&mut self.shared.chats.lock().unwrap());
        self.shared.chats_changed.send_replace(());
        changed
    }

    pub fn open_chat(&self, root: &str, session: &str) {
        self.change_chats(|chats| {
            chats.rows.retain(|row| row["orcaSessionId"] != root);
            chats.rows.push(json!({
                "orcaSessionId": root, "kind": "chat", "agent": "claude", "state": "done",
                "worktreeId": "00000000-0000-4000-8000-0000000000aa::/Users/demo/Projects/seed-list", "workspace": "seed-list", "hostId": "local",
                "paneKey": format!("structured-agent-session-{session}:00000000-0000-4000-8000-0000000000bb"),
                "title": format!("對話 {root}"), "lastAssistantMessage": null, "updatedAt": 1_767_225_600_000_u64,
            }));
            chats.summaries.insert(
                session.to_owned(),
                json!({ "sessionId": session, "workspaceId": "00000000-0000-4000-8000-0000000000aa::/Users/demo/Projects/seed-list",
                    "agent": "claude", "status": "idle", "latestPrompt": "", "updatedAt": 1_767_225_600_000_u64 }),
            );
            chats.journals.entry(session.to_owned()).or_insert_with(|| Journal {
                epoch: format!("epoch-{session}"),
                ..Journal::default()
            });
        });
    }

    pub fn close_chat(&self, root: &str) {
        self.change_chats(|chats| chats.rows.retain(|row| row["orcaSessionId"] != root));
    }

    pub fn change_row(&self, root: &str, fields: Value) {
        self.change_chats(|chats| merge(chats.rows.iter_mut().find(|row| row["orcaSessionId"] == root).unwrap(), fields));
    }

    pub fn add_row(&self, row: Value) {
        self.change_chats(|chats| chats.rows.push(row));
    }

    pub fn change_summary(&self, session: &str, fields: Value) {
        self.change_chats(|chats| merge(chats.summaries.get_mut(session).unwrap(), fields));
    }

    pub fn forget_summary(&self, session: &str) {
        self.change_chats(|chats| chats.summaries.remove(session));
    }

    pub fn say(&self, session: &str, role: &str, text: &str) {
        let recorded = recorded_chat("claude");
        let mut item = recorded
            .iter()
            .flat_map(|event| event["batch"]["items"].as_array().cloned().unwrap_or_default())
            .find(|item| item["body"]["role"] == role)
            .unwrap();
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            journal.sequence += 1;
            item["itemId"] = json!(format!("orca:{session}-{}", journal.sequence));
            item["sequence"] = json!(journal.sequence);
            item["body"]["blocks"][0]["text"] = json!(text);
            journal.write(item);
        });
    }

    pub fn replay(&self, session: &str, event: &Value) {
        let (cursor, items) = match event["type"].as_str() {
            Some("batch") => (&event["batch"]["cursor"], &event["batch"]["items"]),
            _ => (&event["page"]["liveCursor"], &event["page"]["items"]),
        };
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            let sequence = cursor["sequence"].as_u64().unwrap();
            journal.sequence = sequence.max(journal.sequence + u64::from(!items.as_array().unwrap().is_empty()));
            for item in items.as_array().unwrap() {
                journal.write(item.clone());
            }
        });
    }

    pub fn write_item(&self, session: &str, mut item: Value) {
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            journal.sequence += 1;
            if item["sequence"].is_null() {
                item["sequence"] = json!(journal.sequence);
            }
            journal.write(item);
        });
    }

    pub fn remove_item(&self, session: &str, item_id: &str) {
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            journal.sequence += 1;
            journal.items.remove(item_id);
            journal.removals.push((journal.sequence, item_id.to_owned()));
        });
    }

    pub fn renew_journal(&self, session: &str) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().epoch.push_str("-new"));
    }

    pub fn refuse(&self, method: Option<&'static str>) {
        *self.shared.refused_method.lock().unwrap() = method;
    }

    pub fn begin_turn(&self, session: &str) {
        self.change_chats(|chats| {
            chats.journals.get_mut(session).unwrap().begin_turn();
            chats.summaries.get_mut(session).unwrap()["status"] = json!("working");
        });
    }

    pub fn wait_for_a_turn(&self, session: &str) {
        self.change_chats(|chats| {
            chats.journals.get_mut(session).unwrap().is_between_turns = true;
            chats.summaries.get_mut(session).unwrap()["status"] = json!("working");
        });
    }

    /// Agent 開始一輪並等這個項目的回答。
    pub fn ask(&self, session: &str, mut item: Value) {
        self.begin_turn(session);
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            journal.sequence += 1;
            item["sequence"] = json!(journal.sequence);
            journal.write(item);
            chats.summarize(session);
        });
    }

    /// 改變等待中的項目,版本加一。
    pub fn revise(&self, session: &str, item_id: &str, body: Value) {
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            merge(&mut journal.items.get_mut(item_id).unwrap()["body"], body);
            journal.resolve(item_id, json!({}));
        });
    }

    /// 在 Orca 上結束等待中的項目。
    pub fn resolve(&self, session: &str, item_id: &str, resolution: Value) {
        self.change_chats(|chats| {
            chats.journals.get_mut(session).unwrap().resolve(item_id, resolution);
            chats.summarize(session);
        });
    }

    /// 回答送到時,Orca 上剛好先做了這件事。
    pub fn resolve_before_the_next_answer(&self, item_id: &str, resolution: Value) {
        *self.shared.first.lock().unwrap() = Some((item_id.to_owned(), resolution));
    }

    pub fn lose_answers(&self, session: &str) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().loses_answers = true);
    }

    pub fn ignore_stops(&self) {
        self.change_chats(|chats| chats.journals.values_mut().for_each(|journal| journal.ignores_stops = true));
    }

    pub fn is_asking(&self, session: &str) -> bool {
        self.shared.chats.lock().unwrap().journals[session].is_asking()
    }

    /// 送訊息、停止與回答照做,但改回這個答案。
    pub fn answer_actions(&self, answer: Option<Answer>) {
        *self.shared.action_answer.lock().unwrap() = answer;
    }

    pub fn actions(&self) -> Vec<Value> {
        let is_action = |request: &Value| matches!(request["method"].as_str(), Some(method) if ACTIONS.contains(&method));
        self.received().into_iter().filter(is_action).collect()
    }

    pub fn requests(&self, method: &str) -> Vec<Value> {
        self.received().into_iter().filter(|request| request["method"] == method).collect()
    }

    pub fn dials(&self) -> Vec<Instant> {
        self.shared.dials.lock().unwrap().clone()
    }

    pub fn received(&self) -> Vec<Value> {
        self.shared.received.lock().unwrap().clone()
    }
}

impl Drop for FakeOrca {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

fn merge(target: &mut Value, fields: Value) {
    for (field, value) in fields.as_object().unwrap() {
        if value.is_null() {
            target.as_object_mut().unwrap().remove(field);
        } else {
            target[field] = value.clone();
        }
    }
}

const ACTIONS: [&str; 4] = [
    "agentSession.send",
    "agentSession.cancel",
    "agentSession.respondToApproval",
    "agentSession.respondToQuestion",
];
const STRUCTURED: &str = "agent-session.structured.v1";

fn respond(request: &Value, shared: &Shared, capabilities: &[Value], subscriptions: &mut HashMap<String, Subscribed>) -> Result<Value, &'static str> {
    let method = request["method"].as_str().unwrap();
    let id = request["id"].as_str().unwrap().to_owned();
    let params = &request["params"];
    if *shared.refused_method.lock().unwrap() == Some(method) {
        return Err("method_not_found");
    }
    if method.starts_with("agentSession.") && !capabilities.contains(&json!(STRUCTURED)) {
        return Err("unsupported_client");
    }
    let mut chats = shared.chats.lock().unwrap();
    match method {
        "agentSession.currentRequests" => {
            if !capabilities.contains(&json!("agent-session.current-requests.v1")) {
                return Err("structured_agent_session_unsupported");
            }
            let session = params["sessionId"].as_str().unwrap();
            Ok(chats.journals.get(session).ok_or("session_not_found")?.current_requests(session, params))
        }
        "agentSession.item" => {
            let journal = chats.journals.get(params["sessionId"].as_str().unwrap()).ok_or("session_not_found")?;
            Ok(json!({ "item": journal.items.get(params["itemId"].as_str().unwrap()) }))
        }
        method if ACTIONS.contains(&method) => {
            let first = shared.first.lock().unwrap().take_if(|_| method.starts_with("agentSession.respondTo"));
            if let Some((item, resolution)) = first {
                let session = params["envelope"]["sessionId"].as_str().unwrap();
                chats.journals.get_mut(session).unwrap().resolve(&item, resolution);
            }
            let answer = chats.mutate(method, params);
            drop(chats);
            shared.chats_changed.send_replace(());
            answer
        }
        "status.get" => Ok(shared.status.lock().unwrap().clone()),
        "agent.list" => Ok(json!({ "agents": chats.rows, "truncated": false })),
        "agentSession.subscribeStatus" => {
            subscriptions.insert(id, Subscribed::Statuses(chats.summaries.clone()));
            Ok(json!({ "type": "snapshot", "sessions": chats.summaries.values().collect::<Vec<_>>() }))
        }
        "agentSession.history" => {
            let journal = chats.journals.get(params["sessionId"].as_str().unwrap()).ok_or("session_not_found")?;
            Ok(journal.history(params))
        }
        "agentSession.subscribe" => {
            let session = params["sessionId"].as_str().unwrap().to_owned();
            let journal = chats.journals.get(&session).ok_or("session_not_found")?;
            let history = journal.history(&json!({ "direction": "after", "cursor": params["cursor"], "limit": 200 }));
            let page = &history["page"];
            subscriptions.insert(
                id,
                Subscribed::Chat {
                    session: session.clone(),
                    after: journal.sequence,
                },
            );
            Ok(if history["ok"] == false {
                json!({ "type": "reset", "sessionId": session, "reset": "epoch_mismatch", "page": page, "fence": 1 })
            } else {
                json!({ "type": "batch", "sessionId": session, "fence": 1, "batch": { "cursor": page["window"]["nextCursor"],
                    "items": page["items"], "removedItemIds": page["removedItemIds"], "submissions": [] } })
            })
        }
        "agentSession.unsubscribe" => {
            subscriptions.remove(params["subscriptionId"].as_str().unwrap());
            Ok(json!({ "unsubscribed": true }))
        }
        _ => Err("method_not_found"),
    }
}

async fn serve(stream: TcpStream, shared: &Shared) -> Option<()> {
    let behavior = *shared.behavior.lock().unwrap();
    if behavior == Behavior::HangsUp {
        return None;
    }
    let mut socket = tokio_tungstenite::accept_async(stream).await.ok()?;
    let refuse = |reason: &'static str| CloseFrame {
        code: 4001.into(),
        reason: reason.into(),
    };
    let Message::Text(hello) = socket.next().await?.ok()? else { return None };
    let answer = answer_hello(&hello, SECRET, rand_bytes()).filter(|_| behavior != Behavior::RefusesHandshake);
    let Some((ready, mut channel)) = answer else {
        let _ = socket.close(Some(refuse("Invalid e2ee_hello v2"))).await;
        return None;
    };
    socket.send(Message::text(ready)).await.ok()?;

    let Message::Text(auth) = socket.next().await?.ok()? else { return None };
    let auth: Value = serde_json::from_str(&channel.open(&auth)?).unwrap();
    shared.received.lock().unwrap().push(auth.clone());
    let paired = *shared.paired.lock().unwrap();
    let hash = channel.transcript_hash().to_owned();
    let mut identity = auth.clone();
    let capabilities = identity.as_object_mut().unwrap().remove("clientCapabilities");
    let capabilities = capabilities.map(|list| list.as_array().unwrap().clone()).unwrap_or_default();
    if !paired || identity != json!({ "type": "e2ee_auth", "v": 2, "transcriptHashB64": hash, "deviceToken": TOKEN }) {
        let error = json!({ "type": "e2ee_error", "error": { "code": "unauthorized" } });
        socket.send(Message::text(channel.seal(&error.to_string()))).await.ok()?;
        let _ = socket.close(Some(refuse("Unauthorized"))).await;
        return None;
    }
    let authenticated = json!({ "type": "e2ee_authenticated", "v": 2, "transcriptHashB64": hash });
    socket.send(Message::text(channel.seal(&authenticated.to_string()))).await.ok()?;

    let mut subscriptions: HashMap<String, Subscribed> = HashMap::new();
    let mut chats_changed = shared.chats_changed.subscribe();
    loop {
        let message = tokio::select! {
            message = socket.next() => message?.ok()?,
            () = shared.revoked.notified() => return None,
            _ = chats_changed.changed() => {
                let mut frames = Vec::new();
                for (id, subscribed) in &mut subscriptions {
                    for event in subscribed.news(&shared.chats.lock().unwrap()) {
                        frames.push(json!({ "id": id, "ok": true, "result": event, "streaming": true, "_meta": { "runtimeId": "runtime" } }));
                    }
                }
                for frame in frames {
                    socket.send(Message::text(channel.seal(&frame.to_string()))).await.ok()?;
                }
                continue;
            }
        };
        let Message::Text(request) = message else { continue };
        let request: Value = serde_json::from_str(&channel.open(&request)?).unwrap();
        shared.received.lock().unwrap().push(request.clone());
        let keepalive = channel.seal(&json!({ "_keepalive": true }).to_string());
        socket.send(Message::text(keepalive)).await.ok()?;
        let answer = respond(&request, shared, &capabilities, &mut subscriptions);
        let is_action = ACTIONS.contains(&request["method"].as_str().unwrap());
        let mut error = None;
        let answer = match &*shared.action_answer.lock().unwrap() {
            Some(Answer::HangsUp) if is_action => return None,
            Some(Answer::Result(result)) if is_action => Ok(result.clone()),
            Some(Answer::Error(given)) if is_action => {
                error = Some(given.clone());
                answer
            }
            _ => answer,
        };
        let reply = match answer {
            _ if error.is_some() => json!({ "id": request["id"], "ok": false, "error": error }),
            Ok(result) => json!({ "id": request["id"], "ok": true, "result": result, "_meta": { "runtimeId": "runtime" } }),
            Err(code) => json!({ "id": request["id"], "ok": false, "error": { "code": code, "message": "" } }),
        };
        socket.send(Message::text(channel.seal(&reply.to_string()))).await.ok()?;
        if behavior == Behavior::GoesSilent {
            std::future::pending::<()>().await;
        }
    }
}

fn rand_bytes() -> [u8; 32] {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

pub fn another_public_key() -> String {
    STANDARD.encode([9u8; 32])
}

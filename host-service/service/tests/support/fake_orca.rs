use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::orca::secure_channel::{SecureChannel, answer_hello};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::WebSocketStream;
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

/// Codex `request_user_input_async` 的項目(2026-12-28 對 Orca 1.4.306 走查到的形狀)。
pub fn async_question(id: &str, questions: Value) -> Value {
    json!({ "itemId": id, "revision": 1, "observedAt": 1_767_225_600_000_u64, "body": { "kind": "message", "role": "assistant",
        "blocks": [{ "type": "tool-call", "name": "request_user_input_async", "callId": "call-question", "input": { "questions": questions } }] } })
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
    holds_steers: bool,
    waiting_cards: u64,
    submissions: Vec<Value>,
    /// (序號, 值):回合中即時送出的 context 用量。
    context_frame: Option<(u64, Value)>,
    /// 建議提示詞現在的值;不寫進 journal,也不改變序號。
    suggestion: Value,
    /// Orca 結束過幾次這個對話的訂閱。
    ended: usize,
    /// `None` 是舊版 Orca 沒有的欄位。
    background: Option<Value>,
    background_after_stop: Option<Value>,
    /// 沒有在進行的一輪時還會回幾次對話內容,之後都失敗。
    pages_at_rest: Option<usize>,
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
            "submissions": self.submissions,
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
    holds_terminal_events: bool,
    rows: Vec<Value>,
    summaries: BTreeMap<String, Value>,
    journals: HashMap<String, Journal>,
    operations: HashMap<String, (String, Value)>,
    terminals: BTreeMap<String, Terminal>,
    tabs: BTreeMap<String, Value>,
    transcripts: BTreeMap<String, Transcript>,
    cleared_after_list: Option<(String, String)>,
    namings: usize,
    bots: Vec<Value>,
    bot_items: Vec<Value>,
    item_comments: Vec<Value>,
    item_events: Vec<Value>,
    groups: Vec<Value>,
    posts: Vec<Value>,
    attachments: Vec<Attachment>,
    changes_group_before_post: Option<Value>,
    options: HashMap<String, Value>,
    applies_options: bool,
}

/// 照 Orca 1.4.326 原始碼的 `agentSession.options` 組出來的,只留主機看的欄位。
pub fn recorded_options() -> Value {
    json!({
        "models": [
            { "id": "claude-opus-5-5", "label": "Opus 5.5", "isDefault": true, "supportsAutoMode": true,
              "efforts": [{ "value": "low", "label": "Low" }, { "value": "medium", "label": "Medium" }, { "value": "high", "label": "High" }] },
            { "id": "claude-haiku-5-5", "label": "Haiku 5.5", "isDefault": false, "efforts": [] },
            { "id": "claude-opus-4-1", "label": "Opus 4.1", "isDefault": false, "hidden": true, "efforts": [] },
        ],
        "current": { "model": "claude-opus-5-5", "effort": "medium", "interactionMode": "default", "permissionMode": "ask",
                     "confirmed": ["model", "effort"] },
    })
}

impl Chats {
    fn owner_comment(&mut self, uid: &str, text: &str) {
        let id = format!("e{}", 100 + self.item_events.len());
        self.item_events
            .push(json!({ "item": uid, "id": id, "kind": "commented", "actor": { "kind": "owner" }, "data": { "text": text } }));
    }

    /// 照 Orca 1.4.326:先記下選擇;Agent 立刻回報時才放進 `confirmed`。
    fn set_option(&mut self, session: &str, key: &str, value: &Value) -> Value {
        let options = self.options.get_mut(session).unwrap();
        let known = match key {
            "model" => options["models"].as_array().unwrap().iter().any(|model| model["id"] == *value),
            "permissionMode" => ["ask", "accept-edits", "auto", "full-access"].iter().any(|mode| value == mode),
            "effort" | "interactionMode" => true,
            _ => false,
        };
        if !known {
            return refusal("agent_session_operation_invalid", "optionRejected", "claude has no such option");
        }
        options["current"][key] = value.clone();
        let mut confirmed: Vec<Value> = options["current"]["confirmed"].as_array().cloned().unwrap_or_default();
        confirmed.retain(|known| known != key);
        if self.applies_options && key == "permissionMode" {
            self.summaries.get_mut(session).unwrap()["runningPermissionMode"] = value.clone();
        } else if self.applies_options {
            confirmed.push(json!(key));
        }
        options["current"]["confirmed"] = json!(confirmed);
        json!({ "ok": true, "value": { "key": key, "value": value, "options": { key: value } } })
    }

    /// 照 Orca 1.4.324 實測:先認識別碼,再比版本。
    fn post(&mut self, params: &Value) -> Result<Value, Value> {
        let failure = |code: &str| json!({ "code": "runtime_error", "message": "", "data": { "botFailure": { "code": code } } });
        if let Some(changed) = self.changes_group_before_post.take() {
            self.groups = vec![changed];
        }
        if let Some(known) = self.posts.iter().find(|post| post["id"] == params["messageId"]) {
            let is_same = known["text"].as_str() == params["text"].as_str().map(str::trim) && known["groupId"] == params["groupId"];
            return if is_same {
                Ok(json!({ "message": known }))
            } else {
                Err(failure("groupMessageIdReused"))
            };
        }
        let group = self.groups.iter_mut().find(|group| group["id"] == params["groupId"]);
        let group = group.ok_or_else(|| json!({ "code": "runtime_error", "message": "Group not found." }))?;
        if group["revision"] != params["revision"] {
            return Err(failure("groupChangedBeforeSend"));
        }
        let text = params["text"].as_str().unwrap().trim();
        let post = json!({ "id": params["messageId"], "groupId": group["id"], "threadId": params["threadId"], "text": text,
            "sequence": self.posts.len() + 1, "author": { "kind": "owner" }, "turns": [] });
        group["latest"] = json!({ "authorName": null, "text": text, "at": 1_767_225_600_000_u64 });
        self.posts.push(post.clone());
        Ok(json!({ "message": post }))
    }

    fn clear(&mut self, pane_key: &str, root: &str) {
        let row = self.rows.iter_mut().find(|row| row["paneKey"] == pane_key).unwrap();
        row["orcaSessionId"] = json!(root);
        self.name_conversation(pane_key);
    }

    fn name_conversation(&mut self, pane_key: &str) {
        let row = self.rows.iter().find(|row| row["paneKey"] == pane_key).unwrap();
        let provider = format!("provider-{}", row["orcaSessionId"].as_str().unwrap());
        let (tab, leaf) = pane_key.split_once(':').unwrap();
        let shown = json!({ "type": "terminal", "id": tab, "parentTabId": tab, "leafId": leaf, "title": "終端機", "isActive": true,
            "status": "ready", "terminal": "term_1",
            "agentStatus": { "state": "working", "prompt": "", "updatedAt": 1_767_225_600_000_u64, "stateStartedAt": 1_767_225_600_000_u64,
                "stateHistory": [], "paneKey": pane_key, "agentType": row["agent"], "orcaSessionId": row["orcaSessionId"],
                "providerSession": { "key": "session_id", "id": provider, "transcriptPath": Transcript::file(&provider) } } });
        self.tabs.insert(pane_key.to_owned(), shown);
    }
}

#[derive(Default)]
struct Transcript {
    messages: Vec<Value>,
    pushed: Vec<Value>,
    length: u64,
    rewrites: usize,
    is_named_differently: bool,
}

impl Transcript {
    fn file(provider: &str) -> String {
        format!("/Users/demo/.claude/projects/seed-list/{provider}.jsonl")
    }

    fn append(&mut self, mut message: Value) {
        message["transcriptOrder"] = json!(self.length);
        self.length += 400;
        self.pushed.push(message.clone());
        self.messages.push(message);
    }

    fn tail(&self, params: &Value) -> Value {
        assert_eq!(params["capabilities"]["transcriptSourceOrder"], 1, "{params}");
        let limit = params["limit"].as_u64().unwrap() as usize;
        let end = params["beforeOffset"].as_u64().unwrap_or(self.length);
        let older = self.messages.iter().filter(|message| message["transcriptOrder"].as_u64().unwrap() < end);
        let older: Vec<&Value> = older.collect();
        let shown = &older[older.len().saturating_sub(limit)..];
        json!({ "messages": shown, "hasMore": older.len() > shown.len(),
            "beforeOffset": shown.first().map_or(json!(end), |message| message["transcriptOrder"].clone()) })
    }

    fn snapshot(&self, params: &Value) -> Value {
        let mut page = self.tail(params);
        page["type"] = json!("snapshot");
        let after = &params["resumeAfter"];
        let messages = page["messages"].as_array().unwrap().clone();
        let held = messages.iter().position(|message| {
            !after.is_null()
                && message["id"] == after["id"]
                && message["transcriptOrder"] == after["transcriptOrder"]
                && message["timestamp"] == after["timestamp"]
        });
        if let Some(held) = held {
            page["messages"] = json!(messages[held..]);
            page["resumed"] = json!(true);
        }
        page
    }
}

impl Chats {
    fn transcript(&self, params: &Value) -> Option<(&String, &Transcript)> {
        let (provider, transcript) = self.transcripts.get_key_value(params["sessionId"].as_str().unwrap())?;
        let is_found = !transcript.is_named_differently || params["transcriptPath"] == Transcript::file(provider);
        is_found.then_some((provider, transcript))
    }
}

#[derive(Default)]
struct Terminal {
    handle: String,
    size: (u64, u64),
    printed: String,
    happened: Vec<Happened>,
    typed: String,
    is_gone: bool,
    viewers: Vec<(String, bool)>,
    /// 手機訂閱報的尺寸,依訂閱。
    viewports: BTreeMap<String, (u64, u64)>,
    /// 排成手機尺寸前的電腦尺寸;`None` 是沒有排過。
    desktop_size: Option<(u64, u64)>,
    mode: DisplayMode,
    is_disconnected: bool,
    reactions: Vec<(String, String)>,
}

/// 照 Orca 1.4.326 的顯示模式:`Held` 是電腦收回控制之後,手機要明確打開才解除。
#[derive(Default, Clone, Copy, PartialEq)]
enum DisplayMode {
    #[default]
    Auto,
    Desktop,
    Held,
}

#[derive(Clone)]
enum Happened {
    Printed(String),
    Resized,
    Restreamed,
    Ended,
}

impl Terminal {
    fn resize(&mut self, size: (u64, u64)) {
        self.size = size;
        self.happened.push(Happened::Resized);
    }

    fn shown_mode(&self) -> &'static str {
        if self.mode == DisplayMode::Auto { "auto" } else { "desktop" }
    }

    fn fit(&mut self, size: (u64, u64)) {
        self.desktop_size.get_or_insert(self.size);
        self.resize(size);
    }

    fn give_back(&mut self) {
        if let Some(size) = self.desktop_size.take() {
            self.resize(size);
        }
    }

    fn refit(&mut self) {
        let viewport = self.viewports.values().next_back().copied();
        if let (None, Some(viewport)) = (self.desktop_size, viewport) {
            self.fit(viewport);
        }
    }

    fn snapshot(&self, stream: u32, kind: &str) -> Vec<Sent> {
        let meta = json!({ "kind": kind, "cols": self.size.0, "rows": self.size.1, "displayMode": self.shown_mode(), "seq": self.printed.len(),
            "truncated": false, "truncatedByByteBudget": false });
        let chunks = self.printed.as_bytes().chunks(48 * 1024);
        let mut frames = vec![frame(stream, 2, meta.to_string().as_bytes())];
        frames.extend(chunks.map(|chunk| frame(stream, 3, chunk)));
        frames.push(frame(stream, 4, b""));
        frames
    }
}

enum Sent {
    Event(Value),
    Binary(Vec<u8>),
}

fn viewport(params: &Value) -> Option<(u64, u64)> {
    params["viewport"]["cols"].as_u64().zip(params["viewport"]["rows"].as_u64())
}

fn drawn(screen: &str) -> String {
    let screen = screen.trim_end_matches('\n').replace("\r\n", "\n").replace('\n', "\r\n");
    format!("\u{1b}[?2004h\u{1b}[0m\u{1b}[2J\u{1b}[H{screen}")
}

fn frame(stream: u32, opcode: u8, payload: &[u8]) -> Sent {
    let mut bytes = vec![0x74, 1, opcode, 0];
    bytes.extend(stream.to_le_bytes());
    bytes.extend([0; 8]);
    bytes.extend(payload);
    Sent::Binary(bytes)
}

pub enum Answer {
    HangsUp,
    Result(Value),
    Error(Value),
}

/// Orca 命名對話時廣播、訂閱時也最先送的快照:沒有任何對話的狀態。
fn naming_snapshot() -> Value {
    json!({ "type": "snapshot", "sessions": [], "namingActiveSessionIds": [], "conversationNames": [{ "sessionId": "session-a", "conversationName": "種子清單", "agent": "claude" }] })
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
            "agentSession.setOption" => (&["key", "value"], method),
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
        if method == "agentSession.setOption" {
            let set = self.set_option(&session, fields["key"].as_str().ok_or("invalid_argument")?, &fields["value"]);
            if set["ok"] == false {
                return Ok(set);
            }
            self.operations.insert(id, (fingerprint, set["value"].clone()));
            return Ok(accepted(set["value"].clone(), false));
        }
        let Some(journal) = self.journals.get_mut(&session) else {
            return Ok(refusal(
                "agent_session_ownership_unknown",
                "sessionNotAttached",
                "This host holds no attached session by that id.",
            ));
        };
        let (value, replayed_value) = if method == "agentSession.send" {
            let steers = !fields.contains_key("delivery");
            let value = journal.receive(&id, &fingerprint, steers);
            if steers {
                let summary = self.summaries.get_mut(&session).unwrap().as_object_mut().unwrap();
                summary.remove("awaitsAnswer");
                summary.remove("awaitsQuestion");
            }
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
                if let Some(left) = journal.background_after_stop.take() {
                    journal.background = Some(left);
                }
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
    fn receive(&mut self, id: &str, fingerprint: &str, steers: bool) -> Value {
        if self.is_working() {
            self.waiting_cards += 1;
            if steers {
                self.hand_over(id, if self.holds_steers { "pending" } else { "accepted" });
            }
            return json!({ "clientMessageId": id, "queued": { "messageId": id, "position": self.waiting_cards, "state": "waiting" } });
        }
        if !self.is_working() {
            self.begin_turn();
        }
        json!({ "clientMessageId": id, "submission": { "clientMessageId": id, "fence": 1, "payloadFingerprint": fingerprint,
            "dispatchState": "pending", "providerItemId": null, "reason": null, "submittedAt": 1_767_225_600_000_u64, "resolvedAt": null,
            "submittedSequence": 1, "handoverRecorded": true, "origin": "client", "source": { "kind": "user" } } })
    }

    /// 排隊的訊息交給 Agent 時,Orca 換一個識別,原本的留在 `queuedMessageId`。
    fn hand_over(&mut self, id: &str, state: &str) {
        self.submissions.push(
            json!({ "clientMessageId": format!("handed-over-{id}"), "queuedMessageId": id, "fence": 1, "dispatchState": state,
            "reason": null, "submittedSequence": self.sequence + 1, "origin": "host", "source": { "kind": "user" } }),
        );
    }
}

enum Subscribed {
    Statuses {
        /// `None` 是只送了命名快照,真正的快照還沒送。
        sent: Option<BTreeMap<String, Value>>,
        namings: usize,
    },
    Chat {
        session: String,
        after: u64,
        /// 要求了建議的訂閱上次收到的值;`None` 是還沒收到。
        suggestion: Option<Option<Value>>,
        ended: usize,
    },
    Transcript {
        params: Value,
        seen: Option<(usize, usize)>,
    },
    Terminal {
        pane_key: String,
        handle: String,
        subscription: String,
        is_mobile: bool,
        stream: u32,
        /// `None` 是快照還沒送。
        after: Option<usize>,
    },
}

impl Subscribed {
    fn news(&mut self, chats: &Chats) -> Vec<Sent> {
        let events = match self {
            Subscribed::Terminal {
                pane_key,
                handle,
                stream,
                after,
                ..
            } => {
                let terminal = &chats.terminals[pane_key.as_str()];
                if terminal.handle != *handle {
                    return Vec::new();
                }
                if chats.holds_terminal_events && after.is_some() {
                    return Vec::new();
                }
                let Some(seen) = after.replace(terminal.happened.len()) else {
                    return terminal.snapshot(*stream, "scrollback");
                };
                let mut sent = Vec::new();
                for happened in &terminal.happened[seen..] {
                    match happened {
                        Happened::Printed(text) => sent.extend(text.as_bytes().chunks(48 * 1024).map(|chunk| frame(*stream, 1, chunk))),
                        Happened::Resized => {
                            let resized = json!({ "cols": terminal.size.0, "rows": terminal.size.1, "displayMode": terminal.shown_mode(), "reason": "resize" });
                            sent.push(frame(*stream, 5, resized.to_string().as_bytes()));
                        }
                        Happened::Restreamed => sent.extend(terminal.snapshot(*stream, "resized")),
                        Happened::Ended => sent.push(Sent::Event(json!({ "type": "end" }))),
                    }
                }
                return sent;
            }
            Subscribed::Transcript { params, seen } => {
                let Some((_, transcript)) = chats.transcript(params) else { return Vec::new() };
                let now = (transcript.pushed.len(), transcript.rewrites);
                match seen.replace(now) {
                    None => vec![transcript.snapshot(params)],
                    Some((_, rewrites)) if rewrites != now.1 => {
                        let mut page = transcript.tail(params);
                        page["type"] = json!("replacement");
                        vec![page]
                    }
                    Some((sent, _)) if sent < now.0 => vec![json!({ "type": "appended", "messages": transcript.pushed[sent..] })],
                    Some(_) => Vec::new(),
                }
            }
            Subscribed::Statuses { sent, namings } => {
                let Some(sent) = sent else {
                    *sent = Some(chats.summaries.clone());
                    let snapshot = json!({ "type": "snapshot", "sessions": chats.summaries.values().collect::<Vec<_>>() });
                    return vec![Sent::Event(snapshot)];
                };
                let removed: Vec<String> = sent.keys().filter(|id| !chats.summaries.contains_key(*id)).cloned().collect();
                let changed = chats.summaries.iter().filter(|(id, summary)| sent.get(*id) != Some(summary));
                let mut events: Vec<Value> = changed.map(|(_, session)| json!({ "type": "status", "session": session })).collect();
                if !removed.is_empty() {
                    events.push(json!({ "type": "removed", "sessionIds": removed }));
                }
                *sent = chats.summaries.clone();
                if std::mem::replace(namings, chats.namings) != chats.namings {
                    events.push(naming_snapshot());
                }
                events
            }
            Subscribed::Chat {
                session,
                after,
                suggestion,
                ended,
            } => {
                let journal = &chats.journals[session.as_str()];
                if std::mem::replace(ended, journal.ended) != journal.ended {
                    *after = u64::MAX;
                    *suggestion = None;
                    return vec![Sent::Event(json!({ "type": "end" }))];
                }
                let told = suggestion.as_mut().filter(|told| told.as_ref() != Some(&journal.suggestion));
                let suggested = told.map(|told| {
                    *told = Some(journal.suggestion.clone());
                    json!({ "type": "batch", "sessionId": session, "fence": 1, "promptSuggestion": journal.suggestion,
                        "batch": { "cursor": journal.cursor(*after), "items": [], "removedItemIds": [], "submissions": [] } })
                });
                if journal.sequence <= *after {
                    return suggested.into_iter().map(Sent::Event).collect();
                }
                let page = journal.forwards(*after, u64::from(u32::MAX));
                let context = journal.context_frame.as_ref().filter(|(at, _)| *at > *after).map(|(_, usage)| usage.clone());
                *after = journal.sequence;
                let mut batch = json!({ "type": "batch", "sessionId": session, "fence": 1,
                    "batch": { "cursor": page["window"]["nextCursor"], "items": page["items"], "removedItemIds": page["removedItemIds"], "submissions": [] } });
                if let Some(context) = context {
                    batch["contextUsage"] = context;
                }
                suggested.into_iter().chain([batch]).collect()
            }
        };
        events.into_iter().map(Sent::Event).collect()
    }
}

/// 傳進 Orca 附件庫的一個檔案。
#[derive(Debug, Clone)]
pub struct Attachment {
    id: String,
    pub session: String,
    pub name: String,
    length: u64,
    pub bytes: Vec<u8>,
    pub is_committed: bool,
}

impl Attachment {
    /// Orca 存好之後給的路徑。
    pub fn path(&self) -> String {
        format!("/orca/agent-session-attachments/{}/{}", self.id, self.name)
    }
}

struct Shared {
    chats: Mutex<Chats>,
    chats_changed: tokio::sync::watch::Sender<()>,
    refused_method: Mutex<Option<(&'static str, &'static str)>>,
    action_answer: Mutex<Option<Answer>>,
    confirms_after: Mutex<Option<Duration>>,
    first: Mutex<Option<(String, Value)>>,
    behavior: Mutex<Behavior>,
    status: Mutex<Value>,
    paired: Mutex<bool>,
    dials: Mutex<Vec<Instant>>,
    received: Mutex<Vec<Value>>,
    revoked: tokio::sync::Notify,
    /// 這個方法只拒絕一次。
    refused_once: Mutex<Option<&'static str>>,
    /// 這個方法的回覆先扣著(效果照常發生),`release` 之後才送出。
    held_method: Mutex<Option<&'static str>>,
    held_once: Mutex<Option<&'static str>>,
    /// 要放出哪個方法的回覆;`None` 是全部。
    released: tokio::sync::watch::Sender<Option<&'static str>>,
    truncates_terminal_list: Mutex<bool>,
    /// 這些方法直接回指定的結果。
    canned: Mutex<HashMap<String, Value>>,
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
                confirms_after: Mutex::new(None),
                first: Mutex::new(None),
                behavior: Mutex::new(Behavior::Normal),
                status: Mutex::new({
                    let mut status = recorded_status();
                    status["floatingWorkspaceEnabled"] = json!(true);
                    status
                }),
                paired: Mutex::new(true),
                refused_once: Mutex::new(None),
                held_method: Mutex::new(None),
                held_once: Mutex::new(None),
                released: tokio::sync::watch::channel(None).0,
                truncates_terminal_list: Mutex::new(false),
                canned: Mutex::default(),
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

    pub fn answers(&self, method: &str, result: Value) {
        self.shared.canned.lock().unwrap().insert(method.to_owned(), result);
    }

    /// 回合中的即時 context 用量:訂閱者收到一個帶 `contextUsage` 的 batch。
    pub fn push_context(&self, session: &str, usage: Value) {
        self.change_chats(|chats| {
            let journal = chats.journals.get_mut(session).unwrap();
            journal.sequence += 1;
            journal.context_frame = Some((journal.sequence, usage));
        });
    }

    /// 像沒有這項能力的舊版 Orca。
    pub fn forget(&self, capability: &str) {
        self.set_status(|status| status["capabilities"].as_array_mut().unwrap().retain(|known| known != capability));
    }

    /// Orca 結束這個對話現有的訂閱,對話還在。
    pub fn end_chat_subscriptions(&self, session: &str) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().ended += 1);
    }

    /// Agent 建議的下一句換成這一句;`None` 是拿掉。
    pub fn suggest(&self, session: &str, text: Option<&str>) {
        let suggestion = text.map_or(Value::Null, |text| json!({ "id": format!("suggestion of {text}"), "text": text }));
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().suggestion = suggestion);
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

    pub fn set_options(&self, session: &str, options: Value) {
        self.change_chats(|chats| _ = chats.options.insert(session.to_owned(), options));
    }

    pub fn change_current_options(&self, session: &str, fields: Value) {
        self.change_chats(|chats| merge(&mut chats.options.get_mut(session).unwrap()["current"], fields));
    }

    /// Agent 一收到選擇就回報生效,不等下一輪。
    pub fn apply_options_at_once(&self) {
        self.change_chats(|chats| chats.applies_options = true);
    }

    /// 一個 bot 群組;成員是(名字, 對話)。成員的對話已經在,說過話(`open_chat`)才會出現在 `agent.list`。
    pub fn open_group(&self, name: &str, members: &[(&str, &str)]) {
        let members = |chats: &mut Chats| {
            let listed: Vec<Value> = members
                .iter()
                .map(|(bot, session)| json!({ "botId": format!("bot-{bot}"), "sessionId": session }))
                .collect();
            chats.bots = members
                .iter()
                .map(|(bot, _)| json!({ "id": format!("bot-{bot}"), "name": bot, "agent": "claude" }))
                .collect();
            for (_, session) in members {
                chats.journals.entry((*session).to_owned()).or_insert_with(|| Journal {
                    epoch: format!("epoch-{session}"),
                    ..Journal::default()
                });
            }
            chats.groups = vec![json!({ "id": "group-1", "name": name, "revision": 1, "members": listed,
                "replyMode": { "kind": "bot", "botId": chats.bots[0]["id"] } })];
        };
        self.change_chats(members);
    }

    /// 一個有自己資料夾工作區的 Bot(Orca 1.4.326:`bots.list` 的 `folderWorkspaceId`)。
    pub fn add_bot(&self, name: &str, workspace: &str) {
        self.change_chats(|chats| {
            chats
                .bots
                .push(json!({ "id": format!("bot-{name}"), "name": name, "folderWorkspaceId": workspace }))
        });
    }

    pub fn remove_bot(&self, name: &str) {
        self.change_chats(|chats| chats.bots.retain(|bot| bot["name"] != name));
    }

    pub fn delete_groups(&self) {
        self.change_chats(|chats| chats.groups.clear());
    }

    /// 有 Bot 項目介面的 Orca(1.4.329 的 `bots.items.v1` 與 `questionId`、`requestId`)。
    pub fn has_bot_items(&self) {
        self.set_status(|status| {
            let known = status["capabilities"].as_array_mut().unwrap();
            let added = ["bots.items.v1", "bots.item-comment-question-id.v1", "bots.item-comment-request-id.v1"];
            known.extend(added.map(|capability| json!(capability)));
        });
    }

    /// `bot` 的「需要你」項目,掛在 `chat` 這段對話上;`decisions` 是 `(題目, 選項, 建議的序號, 複選)`。
    pub fn put_item_question(&self, uid: &str, bot: &str, chat: &str, event: &str, decisions: Value) {
        self.change_chats(|chats| {
            chats.bot_items.retain(|item| item["uid"] != uid);
            let number = chats.bot_items.len() + 1;
            chats.bot_items.push(json!({ "uid": uid, "number": number, "title": "Release 1.2", "status": "needs_you", "snoozedUntil": null,
                "owner": { "botId": format!("bot-{bot}"), "name": bot }, "chat": { "id": chat },
                "question": { "eventId": event, "text": "Two things to decide.", "gist": "Two things to decide.", "decisions": decisions } }));
        });
    }

    pub fn change_item(&self, uid: &str, change: impl FnOnce(&mut Value)) {
        self.change_chats(|chats| change(chats.bot_items.iter_mut().find(|item| item["uid"] == uid).unwrap()));
    }

    /// 擁有者在別處回覆了這個項目。
    pub fn comment_elsewhere(&self, uid: &str, text: &str) {
        self.change_chats(|chats| chats.owner_comment(uid, text));
        self.change_item(uid, |item| item["status"] = json!("working"));
    }

    /// 主機送出的項目回覆,依送出順序。
    pub fn item_comments(&self) -> Vec<Value> {
        self.shared.chats.lock().unwrap().item_comments.clone()
    }

    pub fn requests_for(&self, prefix: &str) -> usize {
        self.received().iter().filter(|call| call["method"].as_str().is_some_and(|method| method.starts_with(prefix))).count()
    }

    /// 開在資料夾工作區裡的對話;`agent.list` 的 `worktreeId` 是 `folder:<id>`。
    pub fn open_folder_chat(&self, root: &str, session: &str, workspace: &str) {
        self.open_chat(root, session);
        self.change_row(root, json!({ "worktreeId": format!("folder:{workspace}"), "workspace": workspace }));
    }

    pub fn change_group(&self, change: impl FnOnce(&mut Value)) {
        self.change_chats(|chats| change(&mut chats.groups[0]));
    }

    /// 主機讀過群組之後、發言之前,群組變了。
    pub fn change_group_before_post(&self, change: impl FnOnce(&mut Value)) {
        self.change_chats(|chats| {
            let mut group = chats.groups[0].clone();
            change(&mut group);
            chats.changes_group_before_post = Some(group);
        });
    }

    pub fn attachments(&self) -> Vec<Attachment> {
        self.shared.chats.lock().unwrap().attachments.clone()
    }

    pub fn posts(&self) -> Vec<Value> {
        self.shared.chats.lock().unwrap().posts.clone()
    }

    /// 一個 40x6、沒有歷史的終端機,裡面跑著 Agent。
    pub fn open_terminal(&self, pane_key: &str, root: &str) {
        self.add_row(json!({
            "orcaSessionId": root, "kind": "terminal", "agent": "codex", "state": "working",
            "worktreeId": "00000000-0000-4000-8000-0000000000aa::/Users/demo/Projects/seed-list", "workspace": "seed-list", "hostId": "local",
            "paneKey": pane_key, "terminalHandle": "term_1", "title": "終端機", "lastAssistantMessage": null, "updatedAt": 1_767_225_600_000_u64,
        }));
        self.change_chats(|chats| {
            chats.terminals.insert(
                pane_key.to_owned(),
                Terminal {
                    handle: "term_1".to_owned(),
                    size: (40, 6),
                    ..Terminal::default()
                },
            )
        });
    }

    pub fn open_agent_terminal(&self, pane_key: &str, root: &str, agent: &str, screen: &str) {
        self.open_terminal(pane_key, root);
        self.change_row(root, json!({"agent": agent}));
        self.change_terminal(pane_key, |terminal| terminal.size = (170, 50));
        self.show(pane_key, screen);
    }

    pub fn show(&self, pane_key: &str, screen: &str) {
        self.print(pane_key, &drawn(screen));
    }

    pub fn react(&self, pane_key: &str, typed: &str, screen: &str) {
        self.change_terminal(pane_key, |terminal| {
            terminal.reactions.retain(|(known, _)| known != typed);
            terminal.reactions.push((typed.to_owned(), drawn(screen)));
        });
    }

    pub fn stop_reacting(&self, pane_key: &str) {
        self.change_terminal(pane_key, |terminal| terminal.reactions.clear());
    }

    pub fn typed_pieces(&self) -> Vec<String> {
        let sent = self.requests("terminal.send");
        sent.iter().map(|request| request["params"]["text"].as_str().unwrap().to_owned()).collect()
    }

    pub fn name_conversation(&self, pane_key: &str) {
        self.change_chats(|chats| chats.name_conversation(pane_key));
    }

    pub fn change_agent_status(&self, pane_key: &str, fields: Value) {
        self.change_chats(|chats| merge(&mut chats.tabs.get_mut(pane_key).unwrap()["agentStatus"], fields));
    }

    pub fn duplicate_tab(&self, pane_key: &str) {
        self.change_chats(|chats| {
            let tab = chats.tabs[pane_key].clone();
            chats.tabs.insert(format!("{pane_key}-copy"), tab);
        });
    }

    pub fn write_transcript(&self, root: &str, message: Value) {
        self.change_chats(|chats| chats.transcripts.entry(format!("provider-{root}")).or_default().append(message));
    }

    pub fn say_in_terminal(&self, root: &str, role: &str, text: &str) {
        let number = self
            .shared
            .chats
            .lock()
            .unwrap()
            .transcripts
            .values()
            .map(|known| known.messages.len())
            .sum::<usize>();
        self.write_transcript(
            root,
            json!({ "id": format!("message-{number}"), "role": role, "blocks": [{ "type": "text", "text": text }],
                "timestamp": 1_767_225_600_000_u64 + number as u64, "source": "transcript" }),
        );
    }

    pub fn rewind_transcript(&self, root: &str, kept: usize) {
        self.change_chats(|chats| {
            let transcript = chats.transcripts.get_mut(&format!("provider-{root}")).unwrap();
            transcript.messages.truncate(kept);
            transcript.rewrites += 1;
        });
    }

    pub fn say_too_much_in_terminal(&self, root: &str, message: Value) {
        self.change_chats(|chats| {
            let transcript = chats.transcripts.get_mut(&format!("provider-{root}")).unwrap();
            transcript.append(message);
            let pushed = transcript.pushed.last_mut().unwrap();
            pushed["role"] = json!("system");
            pushed["blocks"] = json!([{ "type": "text", "text": "This part of the chat was too large to show.", "presentation": "history-item-too-large" }]);
        });
    }

    pub fn revise_in_terminal(&self, root: &str, index: usize, text: &str) {
        self.change_chats(|chats| {
            let transcript = chats.transcripts.get_mut(&format!("provider-{root}")).unwrap();
            transcript.messages[index]["blocks"][0]["text"] = json!(text);
            transcript.pushed.push(transcript.messages[index].clone());
        });
    }

    pub fn rename_transcript(&self, root: &str) {
        self.change_chats(|chats| chats.transcripts.get_mut(&format!("provider-{root}")).unwrap().is_named_differently = true);
    }

    pub fn clear_terminal(&self, pane_key: &str, root: &str) {
        self.change_chats(|chats| chats.clear(pane_key, root));
    }

    pub fn clear_terminal_after_the_next_list(&self, pane_key: &str, root: &str) {
        self.change_chats(|chats| chats.cleared_after_list = Some((pane_key.to_owned(), root.to_owned())));
    }

    pub fn close_terminal(&self, pane_key: &str) {
        self.change_chats(|chats| {
            chats.rows.retain(|row| row["paneKey"] != pane_key);
            chats.tabs.remove(pane_key);
        });
    }

    pub fn transcript_viewers(&self) -> usize {
        let count = |method: &str| {
            self.requests(method)
                .iter()
                .filter(|request| request["params"]["subscriptionId"] != "purrdr-probe")
                .count()
        };
        count("nativeChat.subscribe") - count("nativeChat.unsubscribe")
    }

    fn change_terminal(&self, pane_key: &str, change: impl FnOnce(&mut Terminal)) {
        self.change_chats(|chats| change(chats.terminals.get_mut(pane_key).unwrap()));
    }

    /// 程式輸出一段文字。
    pub fn print(&self, pane_key: &str, text: &str) {
        self.change_terminal(pane_key, |terminal| {
            terminal.printed.push_str(text);
            terminal.happened.push(Happened::Printed(text.to_owned()));
        });
    }

    pub fn resize_terminal(&self, pane_key: &str, columns: u64, rows: u64) {
        self.change_terminal(pane_key, |terminal| terminal.resize((columns, rows)));
    }

    /// Orca 重送整個畫面(手機訂閱遇到寬度改變時)。
    pub fn restream(&self, pane_key: &str, text: &str) {
        self.change_terminal(pane_key, |terminal| {
            terminal.printed = text.to_owned();
            terminal.happened.push(Happened::Restreamed);
        });
    }

    /// 終端機裡的程式結束,Orca 的清單也不再有它。
    pub fn exit_terminal(&self, pane_key: &str) {
        self.change_chats(|chats| {
            chats.terminals.get_mut(pane_key).unwrap().happened.push(Happened::Ended);
            chats.terminals.get_mut(pane_key).unwrap().is_gone = true;
        });
    }

    /// Orca 重啟後,同一個終端機換了 handle。
    pub fn renew_handle(&self, pane_key: &str, handle: &str) {
        self.change_terminal(pane_key, |terminal| terminal.handle = handle.to_owned());
        self.change_chats(|chats| {
            let row = chats.rows.iter_mut().find(|row| row["paneKey"] == pane_key).unwrap();
            row["terminalHandle"] = json!(handle);
        });
    }

    /// Orca 結束現有的訂閱,終端機還在。
    pub fn end_subscriptions(&self, pane_key: &str) {
        self.change_terminal(pane_key, |terminal| terminal.happened.push(Happened::Ended));
    }

    pub fn typed(&self, pane_key: &str) -> String {
        self.shared.chats.lock().unwrap().terminals[pane_key].typed.clone()
    }

    pub fn terminal_size(&self, pane_key: &str) -> (u64, u64) {
        self.shared.chats.lock().unwrap().terminals[pane_key].size
    }

    /// 目前有幾條訂閱在看,其中幾條有輸入資格。
    pub fn terminal_viewers(&self, pane_key: &str) -> (usize, usize) {
        let chats = self.shared.chats.lock().unwrap();
        let viewers = &chats.terminals[pane_key].viewers;
        (viewers.len(), viewers.iter().filter(|(_, is_mobile)| *is_mobile).count())
    }

    /// 使用者在電腦上收回控制:尺寸還原,手機之後的調整不再生效。
    pub fn take_back(&self, pane_key: &str) {
        self.change_terminal(pane_key, |terminal| {
            terminal.mode = DisplayMode::Held;
            terminal.give_back();
            terminal.happened.push(Happened::Resized);
        });
    }

    /// 終端機的行程結束了:`terminal.list` 說沒有連著。
    pub fn disconnect_terminal(&self, pane_key: &str) {
        self.change_terminal(pane_key, |terminal| terminal.is_disconnected = true);
    }

    /// 1.4.324 起 `agent.list` 只在終端機活著時帶 `terminalHandle`。
    pub fn drop_terminal_handle(&self, pane_key: &str) {
        self.change_chats(|chats| {
            let row = chats.rows.iter_mut().find(|row| row["paneKey"] == pane_key).unwrap();
            row.as_object_mut().unwrap().remove("terminalHandle");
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

    pub fn name_a_chat(&self) {
        self.change_chats(|chats| chats.namings += 1);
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

    pub fn items_written(&self, session: &str) -> usize {
        self.change_chats(|chats| chats.journals[session].writes.len())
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
        *self.shared.refused_method.lock().unwrap() = method.map(|method| (method, "method_not_found"));
    }

    pub fn refuse_with(&self, method: &'static str, code: &'static str) {
        *self.shared.refused_method.lock().unwrap() = Some((method, code));
    }

    pub fn refuse_once(&self, method: &'static str) {
        *self.shared.refused_once.lock().unwrap() = Some(method);
    }

    pub fn hold_replies(&self, method: &'static str) {
        *self.shared.held_method.lock().unwrap() = Some(method);
    }

    /// 只扣下一個。
    pub fn hold_next_reply(&self, method: &'static str) {
        *self.shared.held_once.lock().unwrap() = Some(method);
    }

    /// 放出扣著的回覆,之後的照樣扣。
    pub fn release_held_replies(&self) {
        self.shared.released.send_replace(None);
    }

    /// 快照之後的終端機變化(`Resized` 等)先不送給任何訂閱。
    /// 只放出這個方法扣著的回覆。
    pub fn release_held(&self, method: &'static str) {
        self.shared.released.send_replace(Some(method));
    }

    pub fn hold_terminal_events(&self) {
        self.change_chats(|chats| chats.holds_terminal_events = true);
    }

    pub fn release_replies(&self) {
        *self.shared.held_method.lock().unwrap() = None;
        self.shared.released.send_replace(None);
    }

    /// `terminal.list` 只回一部分(`truncated`)。
    pub fn truncate_terminal_list(&self, is_truncated: bool) {
        *self.shared.truncates_terminal_list.lock().unwrap() = is_truncated;
    }

    pub fn begin_turn(&self, session: &str) {
        self.change_chats(|chats| {
            chats.journals.get_mut(session).unwrap().begin_turn();
            chats.summaries.get_mut(session).unwrap()["status"] = json!("working");
        });
    }

    /// 對話的背景工作換成這一份;狀態事件只帶還在跑的,沒有時不帶。
    pub fn run_in_background(&self, session: &str, tasks: Value) {
        self.change_chats(|chats| {
            let live: Vec<Value> = tasks["children"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|child| child["membership"] == "live")
                .cloned()
                .collect();
            let summary = chats.summaries.get_mut(session).unwrap().as_object_mut().unwrap();
            match live.is_empty() {
                true => _ = summary.remove("children"),
                false => _ = summary.insert("children".to_owned(), json!(live)),
            }
            chats.journals.get_mut(session).unwrap().background = Some(tasks);
        });
    }

    pub fn lose_history_at_rest_after(&self, session: &str, pages: usize) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().pages_at_rest = Some(pages));
    }

    /// 停止這一輪之後剩下的背景工作。
    pub fn leave_in_background_after_stop(&self, session: &str, tasks: Value) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().background_after_stop = Some(tasks));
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

    /// 在 Orca 上送了一則訊息;狀態事件還沒到。
    pub fn send_from_orca(&self, session: &str, state: &str) {
        self.change_chats(|chats| chats.journals.get_mut(session).unwrap().hand_over("from-orca", state));
    }

    /// 插進這一輪的訊息 Agent 還沒收到,而 Orca 已經不等那個提問(例如在桌面略過)。
    pub fn hold_steers(&self) {
        self.change_chats(|chats| chats.journals.values_mut().for_each(|journal| journal.holds_steers = true));
    }

    /// Codex 在進行中的一輪裡提問,不停下來等。
    pub fn ask_without_stopping(&self, session: &str, questions: Value) -> String {
        let id = "orca:codex-item%3Athread%3Acall-question".to_owned();
        self.begin_turn(session);
        self.write_item(session, async_question(&id, questions));
        self.change_summary(session, json!({ "awaitsAnswer": true, "awaitsQuestion": { "itemId": id, "text": "題目" } }));
        id
    }

    pub fn is_asking(&self, session: &str) -> bool {
        self.shared.chats.lock().unwrap().journals[session].is_asking()
    }

    /// 送訊息、停止與回答照做,但改回這個答案。
    pub fn answer_actions(&self, answer: Option<Answer>) {
        *self.shared.action_answer.lock().unwrap() = answer;
    }

    /// 回答生效後先送狀態事件,回覆與之後的讀回都晚這麼久。
    pub fn confirm_answers_after(&self, delay: Duration) {
        *self.shared.confirms_after.lock().unwrap() = Some(delay);
    }

    pub fn actions(&self) -> Vec<Value> {
        let is_action = |request: &Value| matches!(request["method"].as_str(), Some(method) if ACTIONS.contains(&method) || method == GROUP_POST);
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

const ACTIONS: [&str; 5] = [
    "agentSession.send",
    "agentSession.cancel",
    "agentSession.respondToApproval",
    "agentSession.respondToQuestion",
    "agentSession.setOption",
];
const GROUP_POST: &str = "bots.groups.send";
const STRUCTURED: &str = "agent-session.structured.v1";
pub const SUGGESTIONS: &str = "agent-session.prompt-suggestions.v1";

/// 連線沒說看得懂的背景工作,Orca 不給:不能逐一停的整份變成沒有,個別的清單拿掉。
fn shown_background(background: &Value, capabilities: &[Value]) -> Value {
    let knows = |name: &str| capabilities.contains(&json!(format!("agent-session.background-task-{name}.v1")));
    if !knows("stop") || !knows("row-stop") {
        return Value::Null;
    }
    let mut shown = background.clone();
    if let Some(shown) = shown.as_object_mut().filter(|_| !knows("child-views")) {
        shown.remove("children");
    }
    shown
}

fn respond(request: &Value, shared: &Shared, capabilities: &[Value], subscriptions: &mut HashMap<String, Subscribed>) -> Result<Value, &'static str> {
    let method = request["method"].as_str().unwrap();
    let id = request["id"].as_str().unwrap().to_owned();
    let params = &request["params"];
    if let Some((_, code)) = shared.refused_method.lock().unwrap().filter(|(refused, _)| *refused == method) {
        return Err(code);
    }
    if shared.refused_once.lock().unwrap().take_if(|refused| *refused == method).is_some() {
        return Err("runtime_error");
    }
    if method.starts_with("agentSession.") && !capabilities.contains(&json!(STRUCTURED)) {
        return Err("unsupported_client");
    }
    if let Some(answer) = shared.canned.lock().unwrap().get(method) {
        return Ok(answer.clone());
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
        "agentSession.options" => Ok(chats.options.get(params["sessionId"].as_str().unwrap()).ok_or("session_not_found")?.clone()),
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
        "agent.list" => {
            let list = json!({ "agents": chats.rows, "truncated": false });
            if let Some((pane_key, root)) = chats.cleared_after_list.take() {
                chats.clear(&pane_key, &root);
            }
            Ok(list)
        }
        "agentSessionAttachment.uploadStart" => {
            let (Some(session), Some(name), Some(length), 3) = (
                params["sessionId"].as_str(),
                params["name"].as_str(),
                params["byteLength"].as_u64(),
                params.as_object().unwrap().len(),
            ) else {
                return Err("invalid_argument");
            };
            if !chats.journals.contains_key(session) {
                return Err("runtime_error");
            }
            let id = format!("00000000-0000-4000-8000-{:012}", chats.attachments.len() + 1);
            chats.attachments.push(Attachment {
                id: id.clone(),
                session: session.to_owned(),
                name: name.to_owned(),
                length,
                bytes: Vec::new(),
                is_committed: false,
            });
            Ok(json!({ "uploadId": id }))
        }
        "agentSessionAttachment.uploadAppend" => {
            let content = params["contentBase64"]
                .as_str()
                .filter(|content| content.len() <= 512 * 1024)
                .ok_or("invalid_argument")?;
            let chunk = STANDARD.decode(content).map_err(|_| "invalid_argument")?;
            let attachment = chats
                .attachments
                .iter_mut()
                .find(|known| known.id == params["uploadId"])
                .ok_or("runtime_error")?;
            if params["offset"].as_u64() != Some(attachment.bytes.len() as u64) {
                return Err("runtime_error");
            }
            attachment.bytes.extend(chunk);
            Ok(json!({ "receivedBytes": attachment.bytes.len() }))
        }
        "agentSessionAttachment.uploadCommit" => {
            let attachment = chats
                .attachments
                .iter_mut()
                .find(|known| known.id == params["uploadId"])
                .ok_or("runtime_error")?;
            if attachment.bytes.len() as u64 != attachment.length {
                return Err("runtime_error");
            }
            attachment.is_committed = true;
            Ok(json!({ "path": attachment.path(), "name": attachment.name, "byteLength": attachment.length }))
        }
        "agentSessionAttachment.uploadAbort" => {
            chats.attachments.retain(|known| known.id != params["uploadId"]);
            Ok(json!({ "aborted": true }))
        }
        "bots.list" => Ok(json!({ "bots": chats.bots })),
        "bots.items.owner.list" => {
            let wanted = |item: &&Value| item["owner"]["botId"] == params["botId"] && (params["needsYouOnly"] != true || item["status"] == "needs_you");
            let items: Vec<&Value> = chats.bot_items.iter().filter(wanted).collect();
            Ok(json!({ "items": items, "counts": {}, "seenEventId": "e0" }))
        }
        "bots.items.owner.show" => {
            let item = chats.bot_items.iter().find(|item| item["uid"] == params["item"]).ok_or("not_found")?;
            let events: Vec<&Value> = chats.item_events.iter().filter(|event| event["item"] == params["item"]).collect();
            Ok(json!({ "item": item, "events": events }))
        }
        "bots.items.owner.comment" => {
            chats.item_comments.push(params.clone());
            let uid = params["item"].as_str().ok_or("invalid_argument")?.to_owned();
            let item = chats.bot_items.iter_mut().find(|item| item["uid"] == uid.as_str()).ok_or("not_found")?;
            if item["status"] == "done" || item["status"] == "canceled" {
                return Err("item_closed");
            }
            if item["question"]["eventId"] != params["questionId"] {
                return Err("item_changed");
            }
            item["status"] = json!("working");
            chats.owner_comment(&uid, params["text"].as_str().ok_or("invalid_argument")?);
            let event = chats.item_events.last().map(|event| event["id"].clone());
            drop(chats);
            shared.chats_changed.send_replace(());
            Ok(json!({ "eventId": event }))
        }
        "bots.groups.list" => Ok(json!({ "groups": chats.groups })),
        "session.tabs.listAll" => {
            let tabs: Vec<&Value> = chats.tabs.values().collect();
            Ok(json!({ "snapshots": [{ "worktree": "seed-list", "publicationEpoch": "e", "snapshotVersion": 1, "tabs": tabs }] }))
        }
        "nativeChat.readSession" => Ok(match chats.transcript(params) {
            Some((_, transcript)) => transcript.tail(params),
            None => json!({ "error": "Orca can't find this transcript.", "notFound": true }),
        }),
        "nativeChat.subscribe" => {
            assert!(params["subscriptionId"].is_string(), "{params}");
            let mut subscribed = Subscribed::Transcript {
                params: params.clone(),
                seen: None,
            };
            let first = subscribed.news(&chats).pop();
            subscriptions.insert(id, subscribed);
            Ok(match first {
                Some(Sent::Event(snapshot)) => snapshot,
                _ => json!({ "type": "snapshot", "messages": [], "hasMore": false, "pending": true }),
            })
        }
        "nativeChat.unsubscribe" => {
            subscriptions
                .retain(|_, subscribed| !matches!(subscribed, Subscribed::Transcript { params: own, .. } if own["subscriptionId"] == params["subscriptionId"]));
            Ok(json!({ "unsubscribed": true }))
        }
        "agentSession.subscribeStatus" => {
            let statuses = Subscribed::Statuses {
                sent: None,
                namings: chats.namings,
            };
            subscriptions.insert(id, statuses);
            Ok(naming_snapshot())
        }
        "agentSession.history" => {
            let journal = chats.journals.get_mut(params["sessionId"].as_str().unwrap()).ok_or("session_not_found")?;
            if !journal.is_working()
                && let Some(left) = &mut journal.pages_at_rest
            {
                *left = left.checked_sub(1).ok_or("runtime_error")?;
            }
            let mut history = journal.history(params);
            if let Some(background) = &journal.background {
                history["page"]["backgroundTasks"] = shown_background(background, capabilities);
            }
            Ok(history)
        }
        "agentSession.subscribe" => {
            let known = &shared.status.lock().unwrap()["capabilities"];
            if !params["capabilities"].is_null() && !known.as_array().unwrap().contains(&json!(SUGGESTIONS)) {
                return Err("invalid_argument");
            }
            let session = params["sessionId"].as_str().unwrap().to_owned();
            let journal = chats.journals.get(&session).ok_or("session_not_found")?;
            let history = journal.history(&json!({ "direction": "after", "cursor": params["cursor"], "limit": 200 }));
            let page = &history["page"];
            subscriptions.insert(
                id,
                Subscribed::Chat {
                    session: session.clone(),
                    after: journal.sequence,
                    suggestion: (params["capabilities"]["promptSuggestions"] == 1).then_some(None),
                    ended: journal.ended,
                },
            );
            if history["ok"] == false {
                return Ok(json!({ "type": "reset", "sessionId": session, "reset": "epoch_mismatch", "page": page, "fence": 1 }));
            }
            let mut batch = json!({ "type": "batch", "sessionId": session, "fence": 1, "batch": { "cursor": page["window"]["nextCursor"],
                "items": page["items"], "removedItemIds": page["removedItemIds"], "submissions": [] } });
            // Orca 新訂閱者會立刻收到目前的即時用量。
            if let Some((_, usage)) = &journal.context_frame {
                batch["contextUsage"] = usage.clone();
            }
            Ok(batch)
        }
        "agentSession.unsubscribe" => {
            subscriptions.remove(params["subscriptionId"].as_str().unwrap());
            Ok(json!({ "unsubscribed": true }))
        }
        "terminal.list" if *shared.truncates_terminal_list.lock().unwrap() => {
            Ok(json!({ "terminals": [], "totalCount": chats.terminals.len(), "truncated": true }))
        }
        "terminal.list" => {
            let terminals = chats.terminals.iter().filter(|(_, terminal)| !terminal.is_gone).map(|(pane_key, terminal)| {
                let (tab, leaf) = pane_key.split_once(':').unwrap();
                let connected = !terminal.is_disconnected;
                json!({ "handle": terminal.handle, "ptyId": connected.then_some("pty"), "tabId": tab, "leafId": leaf, "title": "終端機", "connected": connected, "writable": connected })
            });
            Ok(json!({ "terminals": terminals.collect::<Vec<_>>(), "totalCount": chats.terminals.len(), "truncated": false }))
        }
        "terminal.subscribe" => {
            assert_eq!(params["capabilities"]["terminalBinaryStream"], 1, "{params}");
            let handle = params["terminal"].as_str().unwrap().to_owned();
            let is_wanted = |(_, terminal): &(&String, &mut Terminal)| terminal.handle == handle && !terminal.is_gone;
            let (pane_key, terminal) = chats.terminals.iter_mut().find(is_wanted).ok_or("terminal_handle_stale")?;
            assert!(!terminal.is_disconnected, "結束的終端機訂閱要 10 秒才回,主機不該訂閱");
            let is_mobile = params["client"]["type"] == "mobile";
            let subscription = format!("{handle}:{}", params["client"]["id"].as_str().unwrap());
            if let Some(size) = viewport(params) {
                assert!(is_mobile, "只有手機的訂閱報尺寸:{params}");
                if params["intent"] == "user" && terminal.mode == DisplayMode::Held {
                    terminal.mode = DisplayMode::Auto;
                }
                terminal.viewports.insert(subscription.clone(), size);
                if terminal.mode == DisplayMode::Auto {
                    terminal.fit(size);
                }
            }
            terminal.viewers.push((subscription.clone(), is_mobile));
            let stream = 1 + subscriptions.len() as u32 + shared.received.lock().unwrap().len() as u32;
            let subscribed = Subscribed::Terminal {
                pane_key: pane_key.clone(),
                handle,
                subscription,
                is_mobile,
                stream,
                after: None,
            };
            let size = terminal.size;
            subscriptions.insert(id, subscribed);
            Ok(json!({ "type": "subscribed", "streamId": stream, "lines": [], "truncated": false, "cols": size.0, "rows": size.1, "displayMode": "auto" }))
        }
        "terminal.updateViewport" => {
            let handle = params["terminal"].as_str().unwrap();
            assert_eq!(params["client"]["type"], "mobile", "{params}");
            let size = viewport(params).unwrap();
            assert!((20..=1024).contains(&size.0) && (8..=500).contains(&size.1), "{params}");
            let terminal = chats
                .terminals
                .values_mut()
                .find(|terminal| terminal.handle == handle)
                .ok_or("terminal_handle_stale")?;
            let Some(subscription) = terminal.viewers.iter().find(|(_, is_mobile)| *is_mobile).map(|(id, _)| id.clone()) else {
                return Ok(json!({ "updated": false, "applied": false }));
            };
            terminal.viewports.insert(subscription, size);
            // `claim` 只在電腦收回控制時有作用:解除後套用,否則什麼都不做。
            let applies = if params["claim"] == true {
                let is_held = terminal.mode == DisplayMode::Held;
                if is_held {
                    terminal.mode = DisplayMode::Auto;
                }
                is_held
            } else {
                terminal.mode == DisplayMode::Auto
            };
            if applies {
                terminal.fit(size);
            }
            shared.chats_changed.send_replace(());
            Ok(json!({ "updated": true, "applied": applies }))
        }
        "terminal.setDisplayMode" => {
            let handle = params["terminal"].as_str().unwrap();
            let terminal = chats
                .terminals
                .values_mut()
                .find(|terminal| terminal.handle == handle)
                .ok_or("terminal_handle_stale")?;
            if params["mode"] == "desktop" {
                terminal.mode = DisplayMode::Desktop;
                terminal.give_back();
            } else {
                terminal.mode = DisplayMode::Auto;
                terminal.refit();
            }
            terminal.happened.push(Happened::Resized);
            shared.chats_changed.send_replace(());
            Ok(json!({ "mode": params["mode"] }))
        }
        "terminal.unsubscribe" => {
            let request = params["requestId"].as_str().unwrap();
            if let Some(ended) = subscriptions.remove(request) {
                chats.leave(&ended);
            }
            Ok(json!({ "unsubscribed": true }))
        }
        "terminal.send" => {
            let handle = params["terminal"].as_str().unwrap();
            let has_right = |subscribed: &Subscribed| matches!(subscribed, Subscribed::Terminal { handle: own, is_mobile: true, .. } if own == handle);
            let has_right = subscriptions.values().any(has_right);
            let mut terminals = chats.terminals.values_mut();
            let terminal = terminals.find(|terminal| terminal.handle == handle).ok_or("terminal_handle_stale")?;
            if terminal.is_gone {
                return Err("terminal_exited");
            }
            if params["client"]["type"] != "mobile" || !has_right {
                return Err("runtime_error");
            }
            let text = params["text"].as_str().unwrap();
            terminal.typed.push_str(text);
            let reaction = terminal.reactions.iter().find(|(typed, _)| typed == text).map(|(_, screen)| screen.clone());
            if let Some(screen) = reaction {
                terminal.printed.push_str(&screen);
                terminal.happened.push(Happened::Printed(screen));
            }
            shared.chats_changed.send_replace(());
            Ok(json!({ "send": { "handle": handle, "accepted": true, "bytesWritten": text.len(), "writeSettlement": { "outcome": "accepted" } } }))
        }
        _ => Err("method_not_found"),
    }
}

impl Chats {
    fn leave(&mut self, subscribed: &Subscribed) {
        if let Subscribed::Terminal { pane_key, subscription, .. } = subscribed {
            let viewers = &mut self.terminals.get_mut(pane_key).unwrap().viewers;
            viewers.retain(|(known, _)| known != subscription);
            // 手機全部離開後尺寸不還原:Orca 的 `mobileAutoRestoreFitMs` 預設是 null。
            self.terminals.get_mut(pane_key).unwrap().viewports.remove(subscription);
        }
    }
}

struct Connected<'a> {
    shared: &'a Shared,
    subscriptions: HashMap<String, Subscribed>,
}

impl Connected<'_> {
    fn news(&mut self) -> Vec<Sent> {
        let mut frames = Vec::new();
        for (id, subscribed) in &mut self.subscriptions {
            for news in subscribed.news(&self.shared.chats.lock().unwrap()) {
                frames.push(match news {
                    Sent::Event(event) => Sent::Event(json!({ "id": id, "ok": true, "result": event, "streaming": true, "_meta": { "runtimeId": "runtime" } })),
                    binary => binary,
                });
            }
        }
        frames
    }
}

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        let mut chats = self.shared.chats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for subscribed in self.subscriptions.values() {
            chats.leave(subscribed);
        }
    }
}

async fn announce(connected: &mut Connected<'_>, channel: &mut SecureChannel, socket: &mut WebSocketStream<TcpStream>) -> Option<()> {
    for frame in connected.news() {
        let message = match frame {
            Sent::Event(event) => Message::text(channel.seal(&event.to_string())),
            Sent::Binary(bytes) => Message::binary(channel.seal_binary(&bytes)),
        };
        socket.send(message).await.ok()?;
    }
    Some(())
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

    let mut connected = Connected {
        shared,
        subscriptions: HashMap::new(),
    };
    let mut chats_changed = shared.chats_changed.subscribe();
    let mut released = shared.released.subscribe();
    let mut held: Vec<(String, Value)> = Vec::new();
    loop {
        let message = tokio::select! {
            message = socket.next() => message?.ok()?,
            () = shared.revoked.notified() => return None,
            _ = released.changed() => {
                let wanted = *released.borrow_and_update();
                let (now, kept): (Vec<_>, Vec<_>) = held.drain(..).partition(|(method, _)| wanted.is_none_or(|wanted| wanted == method));
                held = kept;
                for (method, reply) in now {
                    socket.send(Message::text(channel.seal(&reply.to_string()))).await.ok()?;
                    if method == "terminal.subscribe" {
                        chats_changed.mark_changed();
                    }
                }
                continue;
            }
            _ = chats_changed.changed() => {
                announce(&mut connected, &mut channel, &mut socket).await?;
                continue;
            }
        };
        let Message::Text(request) = message else { continue };
        let request: Value = serde_json::from_str(&channel.open(&request)?).unwrap();
        shared.received.lock().unwrap().push(request.clone());
        let keepalive = channel.seal(&json!({ "_keepalive": true }).to_string());
        socket.send(Message::text(keepalive)).await.ok()?;
        let method = request["method"].as_str().unwrap();
        let mut error = None;
        let answer = if method == GROUP_POST {
            let posted = shared.chats.lock().unwrap().post(&request["params"]);
            posted.map_err(|failure| {
                error = Some(failure);
                "runtime_error"
            })
        } else {
            respond(&request, shared, &capabilities, &mut connected.subscriptions)
        };
        let confirms_after = *shared.confirms_after.lock().unwrap();
        if let Some(delay) = confirms_after.filter(|_| method.starts_with("agentSession.respondTo") || method == "agentSession.item") {
            announce(&mut connected, &mut channel, &mut socket).await?;
            tokio::time::sleep(delay).await;
        }
        let is_action = ACTIONS.contains(&method) || matches!(method, "terminal.send" | GROUP_POST);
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
        let is_held_once = shared.held_once.lock().unwrap().take_if(|held| *held == method).is_some();
        if is_held_once || *shared.held_method.lock().unwrap() == Some(method) {
            held.push((method.to_owned(), reply));
            continue;
        }
        socket.send(Message::text(channel.seal(&reply.to_string()))).await.ok()?;
        if matches!(method, "terminal.subscribe" | "agentSession.subscribeStatus" | "agentSession.subscribe") {
            chats_changed.mark_changed();
        }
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

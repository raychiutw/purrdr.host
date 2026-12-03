//! 核心聊天通道(raychiutw/purrdr.host#158、ADR-0024):主機直接讀對話紀錄，送已解析的訊息、metadata 與進度。
//! 對話紀錄是唯一正本，不讀也不寫事件日誌。游標是「位置 + 游標前內容」,主機產生、裝置原樣帶回;對不上就重送快照。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::agent_kind::AgentKind;
use crate::claude_transcript::{self, Role, TranscriptMessage, TranscriptPart};
use crate::http::blocking;
use crate::journal_privacy;
use crate::protocol::{
    ConversationMetadata, ConversationPage, ConversationPreview, ConversationProgress, ConversationTodo, ConversationUpdate, ServerMessage, TranscriptContext,
    TranscriptPreviewChange, TranscriptStreamEnd,
};
use crate::subscription_queue::SubscriptionQueue;
use crate::text_format::hex;
use crate::transcript::{self, Chunk, LongLineScan, Record, Tail, TranscriptFailure};
use crate::transcript_json::{normalized_date, string, truncated};
use crate::transcript_reads;

/// 快照往前讀的預設與最大 byte 數。
const DEFAULT_SNAPSHOT_BYTES: u64 = 4 << 20;
const MAX_SNAPSHOT_BYTES: u64 = 16 << 20;
/// 為了 metadata 與進度往快照之前多看的範圍。
const LOOKBACK_LINES: usize = 2_000;
const LOOKBACK_BYTES: u64 = 4 << 20;
/// 追蹤時每次最多讀的 bytes(落後更多時分段接著送)。
const STEP_BYTES: u64 = 8 << 20;
const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);
/// 離開摘要讀的檔尾範圍。
const AWAY_LINES: usize = 400;
const AWAY_BYTES: u64 = 256 << 10;
const PREVIEW_TEXT_LIMIT: usize = 200;

// MARK: - 游標

fn encode_cursor(offset: u64, anchor: &[u8]) -> String {
    format!("{offset}.{}", hex(anchor))
}

fn decode_cursor(text: &str) -> Option<(u64, Vec<u8>)> {
    let (offset, anchor) = text.split_once('.')?;
    if anchor.len() % 2 != 0 || !anchor.is_ascii() {
        return None;
    }
    let bytes = (0..anchor.len() / 2)
        .map(|index| u8::from_str_radix(&anchor[index * 2..index * 2 + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some((offset.parse().ok()?, bytes))
}

/// 游標仍指向這個檔案裡同一個位置(檔案夠大、游標前的內容沒變)。
fn cursor_is_valid(path: &Path, offset: u64, anchor: &[u8]) -> bool {
    transcript::probe(path).is_ok_and(|size| size >= offset) && transcript::anchor(path, offset).is_ok_and(|current| current == anchor)
}

// MARK: - metadata 與進度

/// 從對話紀錄逐行讀出的最新狀態;較晚的值覆蓋較早的。
#[derive(Debug, Clone, Default)]
pub struct ConversationFacts {
    model: Option<String>,
    effort: Option<String>,
    approval_policy: Option<String>,
    context: Option<TranscriptContext>,
    todos: Option<Vec<ConversationTodo>>,
    permission_mode: Option<&'static str>,
    observed_permission_modes: Vec<&'static str>,
}

impl ConversationFacts {
    pub(crate) fn apply(&mut self, agent: AgentKind, line: &str) {
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(context) = agent.context_dialect().and_then(|dialect| dialect.latest([line])) {
            self.context = Some(context);
        }
        match agent {
            AgentKind::Claude => self.apply_claude(&object, line),
            AgentKind::Codex => self.apply_codex(&object),
            AgentKind::Pi | AgentKind::Omp => self.apply_pi(&object),
            AgentKind::Grok => self.apply_grok(&object),
            AgentKind::Antigravity => {
                if string(&object, "type") == Some("PLANNER_RESPONSE") {
                    self.set_model(string(&object, "model"));
                }
            }
        }
    }

    pub fn metadata(&self) -> Option<ConversationMetadata> {
        let metadata = ConversationMetadata {
            model: self.model.clone(),
            effort: self.effort.clone(),
            approval_policy: self.approval_policy.clone(),
        };
        (metadata.model.is_some() || metadata.effort.is_some() || metadata.approval_policy.is_some()).then_some(metadata)
    }

    pub fn progress(&self) -> Option<ConversationProgress> {
        let progress = ConversationProgress {
            context: self.context.clone(),
            todos: self.todos.clone(),
            permission_mode: self.permission_mode.map(str::to_owned),
            observed_permission_modes: (!self.observed_permission_modes.is_empty())
                .then(|| self.observed_permission_modes.iter().map(|mode| (*mode).to_owned()).collect()),
        };
        let is_empty =
            progress.context.is_none() && progress.todos.is_none() && progress.permission_mode.is_none() && progress.observed_permission_modes.is_none();
        (!is_empty).then_some(progress)
    }

    fn set_model(&mut self, model: Option<&str>) {
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            self.model = Some(model.to_owned());
        }
    }

    fn set_effort(&mut self, effort: &str) {
        self.effort = Some(effort.to_owned());
    }

    fn record_permission_mode(&mut self, value: Option<&Value>) {
        let Some(mode) = value.and_then(Value::as_str).and_then(permission_mode) else {
            return;
        };
        self.permission_mode = Some(mode);
        if !self.observed_permission_modes.contains(&mode) {
            self.observed_permission_modes.push(mode);
        }
    }

    fn apply_claude(&mut self, object: &Map<String, Value>, line: &str) {
        let is_sidechain = object.get("isSidechain").and_then(Value::as_bool) == Some(true);
        match string(object, "type") {
            Some("assistant") => {
                let message = object.get("message").and_then(Value::as_object);
                let model = message.and_then(|message| string(message, "model"));
                if is_sidechain || model == Some("<synthetic>") || object.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                self.set_model(model);
                if let Some(effort) = string(object, "effort").filter(|effort| is_effort(effort)) {
                    self.set_effort(effort);
                }
                let content = message.and_then(|message| message.get("content")).and_then(Value::as_array);
                for block in content.into_iter().flatten().filter_map(Value::as_object) {
                    if string(block, "type") == Some("tool_use") && string(block, "name") == Some("TodoWrite") {
                        let items = block.get("input").and_then(|input| input.get("todos")).and_then(Value::as_array);
                        self.todos = Some(items.into_iter().flatten().filter_map(|item| todo(item, "content")).collect());
                    }
                }
            }
            Some("permission-mode") => self.record_permission_mode(object.get("permissionMode")),
            Some("user") => {
                if !is_sidechain {
                    self.record_permission_mode(object.get("permissionMode"));
                }
                for message in claude_transcript::messages(line) {
                    for part in message.parts {
                        if let TranscriptPart::Note { text } = part {
                            if let Some(effort) = effort_from_command_output(&text) {
                                self.set_effort(&effort);
                            }
                            if let Some(model) = model_from_command_output(&text) {
                                self.model = Some(model);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_codex(&mut self, object: &Map<String, Value>) {
        let Some(payload) = object.get("payload").and_then(Value::as_object) else {
            return;
        };
        match (string(object, "type"), string(payload, "type")) {
            (Some("turn_context"), _) => {
                self.set_model(string(payload, "model"));
                if let Some(effort) = string(payload, "effort").filter(|effort| is_effort(effort)) {
                    self.set_effort(effort);
                }
                if let Some(policy) = string(payload, "approval_policy").filter(|policy| is_approval_policy(policy)) {
                    self.approval_policy = Some(policy.to_owned());
                }
            }
            (Some("response_item"), Some("function_call")) if string(payload, "name") == Some("update_plan") => {
                let plan = string(payload, "arguments")
                    .and_then(|arguments| serde_json::from_str::<Value>(arguments).ok())
                    .and_then(|arguments| arguments.get("plan").cloned())
                    .and_then(|plan| plan.as_array().cloned());
                if let Some(plan) = plan {
                    self.todos = Some(plan.iter().filter_map(|item| todo(item, "step")).collect());
                }
            }
            _ => {}
        }
    }

    fn apply_pi(&mut self, object: &Map<String, Value>) {
        match string(object, "type") {
            Some("model_change") => self.set_model(string(object, "model").filter(|model| !model.is_empty()).or_else(|| string(object, "modelId"))),
            Some("thinking_level_change") => {
                if let Some(level) = string(object, "thinkingLevel").filter(|level| is_thinking_level(level)) {
                    self.set_effort(level);
                }
            }
            Some("message") => {
                if let Some(message) = object
                    .get("message")
                    .and_then(Value::as_object)
                    .filter(|message| string(message, "role") == Some("assistant"))
                {
                    self.set_model(string(message, "model"));
                }
            }
            _ => {}
        }
    }

    fn apply_grok(&mut self, object: &Map<String, Value>) {
        if !matches!(string(object, "method"), Some("session/update" | "_x.ai/session/update")) {
            return;
        }
        let model = object
            .get("params")
            .and_then(|params| params.get("update"))
            .and_then(|update| update.get("_meta"))
            .and_then(|meta| meta.get("modelId"))
            .and_then(Value::as_str);
        self.set_model(model);
    }
}

fn is_effort(text: &str) -> bool {
    (1..=16).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_lowercase())
}

fn is_thinking_level(text: &str) -> bool {
    let mut bytes = text.bytes();
    (1..=32).contains(&text.len())
        && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-'))
}

fn is_approval_policy(text: &str) -> bool {
    let mut bytes = text.bytes();
    (1..=32).contains(&text.len())
        && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'-'))
}

fn permission_mode(value: &str) -> Option<&'static str> {
    Some(match value {
        "default" | "manual" | "normal" => "normal",
        "acceptEdits" => "acceptEdits",
        "plan" => "plan",
        "bypassPermissions" | "bypass" => "bypassPermissions",
        "auto" => "auto",
        "dontAsk" => "dontAsk",
        _ => return None,
    })
}

fn todo(item: &Value, text_field: &str) -> Option<ConversationTodo> {
    let text = item.get(text_field).and_then(Value::as_str).filter(|text| !text.is_empty())?;
    let status = match item.get("status").and_then(Value::as_str) {
        Some("completed") => "completed",
        Some("in_progress") => "in_progress",
        _ => "pending",
    };
    Some(ConversationTodo {
        text: text.to_owned(),
        status: status.to_owned(),
    })
}

/// `/effort` 的輸出「Set effort level to X」。
fn effort_from_command_output(note: &str) -> Option<String> {
    let rest = &note[note.find("Set effort level to ")? + "Set effort level to ".len()..];
    let effort: String = rest.chars().take_while(char::is_ascii_lowercase).take(16).collect();
    (!effort.is_empty()).then_some(effort)
}

/// `/model` 的輸出;X 帶括號的 `claude-…` id 時取 id。
fn model_from_command_output(note: &str) -> Option<String> {
    let rest = note.strip_prefix("Set model to ").or_else(|| note.strip_prefix("Kept model as "))?;
    let value = rest.split(" for this session only").next()?.split(" and saved as").next()?.trim();
    if let Some(start) = value.find("(claude-") {
        let id: String = value[start + 1..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '[' | ']'))
            .collect();
        if value[start + 1 + id.len()..].starts_with(')') {
            return Some(id);
        }
    }
    (!value.is_empty()).then(|| value.to_owned())
}

// MARK: - 解析

/// 每行解出的訊息(行序號, 訊息)。
fn parse_records(agent: AgentKind, records: &[Record]) -> Vec<(usize, TranscriptMessage)> {
    records
        .iter()
        .enumerate()
        .flat_map(|(index, record)| agent.messages(&record.text).into_iter().map(move |message| (index, message)))
        .collect()
}

/// 訊息的 JSON 文字;同 id 的留第一次出現的位置、最後一次的內容。
fn message_texts(parsed: &[(usize, TranscriptMessage)]) -> Vec<String> {
    let mut ids: Vec<&str> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for (_, message) in parsed {
        let text = journal_privacy::journal_text(message);
        match ids.iter().position(|id| *id == message.id) {
            Some(position) => texts[position] = text,
            None => {
                ids.push(&message.id);
                texts.push(text);
            }
        }
    }
    texts
}

fn fold_facts(facts: &mut ConversationFacts, agent: AgentKind, records: &[Record]) {
    for record in records {
        facts.apply(agent, &record.text);
    }
}

// MARK: - 快照與往前翻

struct Window {
    chunk: Chunk,
    /// 保留的訊息(整行為單位)。
    messages: Vec<String>,
    /// 往前翻的位置(保留的第一行的起點)。
    boundary: u64,
}

/// 以 `end` 為終點往前取最近 `limit` 則訊息。
fn read_window(path: &Path, agent: AgentKind, end: u64, limit: usize, max_bytes: u64) -> Result<Window, TranscriptFailure> {
    let mut lines = limit.max(16);
    let mut previous_start = None;
    let chunk = loop {
        let chunk = transcript::window(path, end, lines, Some(max_bytes))?;
        let enough = parse_records(agent, &chunk.records).len() >= limit;
        if enough || chunk.start == 0 || previous_start == Some(chunk.start) || lines > usize::MAX / 4 {
            break chunk;
        }
        previous_start = Some(chunk.start);
        lines = lines.saturating_mul(2);
    };
    let parsed = parse_records(agent, &chunk.records);
    let first_kept_line = if parsed.len() > limit { parsed[parsed.len() - limit].0 } else { 0 };
    let boundary = chunk.start + chunk.records[..first_kept_line].iter().map(|record| record.length + 1).sum::<u64>();
    let kept: Vec<(usize, TranscriptMessage)> = parsed.into_iter().filter(|(line, _)| *line >= first_kept_line).collect();
    Ok(Window {
        messages: message_texts(&kept),
        boundary,
        chunk,
    })
}

fn snapshot_max_bytes(max_bytes: Option<u64>) -> u64 {
    max_bytes.unwrap_or(DEFAULT_SNAPSHOT_BYTES).min(MAX_SNAPSHOT_BYTES)
}

/// 追蹤中的一段對話:游標、游標前內容、超長行掃描進度,與累積的狀態。
pub(crate) struct StreamState {
    cursor: u64,
    anchor: Vec<u8>,
    scan: LongLineScan,
    facts: ConversationFacts,
    sent_metadata: Option<ConversationMetadata>,
    sent_progress: Option<ConversationProgress>,
}

impl StreamState {
    fn new(cursor: u64, anchor: Vec<u8>, facts: ConversationFacts) -> Self {
        StreamState {
            cursor,
            anchor,
            scan: LongLineScan::default(),
            facts,
            sent_metadata: None,
            sent_progress: None,
        }
    }

    fn live_cursor(&self) -> String {
        encode_cursor(self.cursor, &self.anchor)
    }

    /// 狀態有變才回(整份最新值)。
    fn changed_metadata(&mut self) -> Option<ConversationMetadata> {
        let current = self.facts.metadata();
        (current.is_some() && current != self.sent_metadata).then(|| {
            self.sent_metadata.clone_from(&current);
            current.unwrap()
        })
    }

    fn changed_progress(&mut self) -> Option<ConversationProgress> {
        let current = self.facts.progress();
        (current.is_some() && current != self.sent_progress).then(|| {
            self.sent_progress.clone_from(&current);
            current.unwrap()
        })
    }
}

/// metadata 與進度要看的前文:`from` 之前有限範圍的行。
fn lookback(path: &Path, agent: AgentKind, from: u64, facts: &mut ConversationFacts) {
    if from == 0 {
        return;
    }
    if let Ok(earlier) = transcript::window(path, from, LOOKBACK_LINES, Some(LOOKBACK_BYTES)) {
        fold_facts(facts, agent, &earlier.records);
    }
}

/// 快照:最近 `limit` 則訊息、metadata、進度、游標,並備好接著追蹤的狀態。
pub(crate) fn snapshot(path: &Path, agent: AgentKind, limit: usize, max_bytes: Option<u64>) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    let size = transcript::probe(path)?;
    let window = read_window(path, agent, size, limit, snapshot_max_bytes(max_bytes))?;
    let mut facts = ConversationFacts::default();
    lookback(path, agent, window.chunk.start, &mut facts);
    fold_facts(&mut facts, agent, &window.chunk.records);
    let anchor = transcript::anchor(path, window.chunk.end)?;
    let older_cursor = if window.boundary > 0 {
        Some(encode_cursor(window.boundary, &transcript::anchor(path, window.boundary)?))
    } else {
        None
    };
    let mut stream = StreamState::new(window.chunk.end, anchor, facts);
    let page = ConversationPage {
        reset: true,
        messages: window.messages,
        cursor: Some(stream.live_cursor()),
        older_cursor,
        metadata: stream.changed_metadata(),
        progress: stream.changed_progress(),
    };
    Ok((page, stream))
}

/// 開啟:游標有效時只回之後的增量,否則快照。
pub(crate) fn open(
    path: &Path,
    agent: AgentKind,
    limit: usize,
    max_bytes: Option<u64>,
    cursor: Option<&str>,
) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    if let Some((offset, anchor)) = cursor.and_then(decode_cursor).filter(|(offset, anchor)| cursor_is_valid(path, *offset, anchor)) {
        let mut facts = ConversationFacts::default();
        lookback(path, agent, offset, &mut facts);
        let mut stream = StreamState::new(offset, anchor, facts);
        if let Advance::Page(mut page) = advance(path, agent, &mut stream) {
            page.cursor = Some(stream.live_cursor());
            return Ok((page, stream));
        }
        let page = ConversationPage {
            reset: false,
            messages: Vec::new(),
            cursor: Some(stream.live_cursor()),
            older_cursor: None,
            metadata: stream.changed_metadata(),
            progress: stream.changed_progress(),
        };
        return Ok((page, stream));
    }
    snapshot(path, agent, limit, max_bytes)
}

/// 往前一頁;游標對不上時回最新快照(reset)。
pub(crate) fn older(path: &Path, agent: AgentKind, cursor: &str, limit: usize, max_bytes: Option<u64>) -> Result<ConversationPage, TranscriptFailure> {
    let Some((offset, _)) = decode_cursor(cursor).filter(|(offset, anchor)| *offset > 0 && cursor_is_valid(path, *offset, anchor)) else {
        return snapshot(path, agent, limit, max_bytes).map(|(page, _)| page);
    };
    let window = read_window(path, agent, offset, limit, snapshot_max_bytes(max_bytes))?;
    let older_cursor = if window.boundary > 0 {
        Some(encode_cursor(window.boundary, &transcript::anchor(path, window.boundary)?))
    } else {
        None
    };
    Ok(ConversationPage {
        reset: false,
        messages: window.messages,
        cursor: None,
        older_cursor,
        metadata: None,
        progress: None,
    })
}

// MARK: - 追蹤

#[allow(clippy::large_enum_variant)]
pub(crate) enum Advance {
    Idle,
    Page(ConversationPage),
    /// 紀錄變小或被換掉:游標失效。
    Restart,
    Failed(TranscriptFailure),
}

/// 讀游標之後新增的完整行,解析成一頁增量。
pub(crate) fn advance(path: &Path, agent: AgentKind, stream: &mut StreamState) -> Advance {
    match transcript::tail(path, stream.cursor, STEP_BYTES, &stream.anchor, &mut stream.scan) {
        Ok(Tail::Lines { chunk, anchor, .. }) => {
            stream.anchor = anchor;
            if chunk.records.is_empty() {
                return Advance::Idle;
            }
            fold_facts(&mut stream.facts, agent, &chunk.records);
            let messages = message_texts(&parse_records(agent, &chunk.records));
            stream.cursor = chunk.end;
            Advance::Page(ConversationPage {
                reset: false,
                messages,
                cursor: Some(stream.live_cursor()),
                older_cursor: None,
                metadata: stream.changed_metadata(),
                progress: stream.changed_progress(),
            })
        }
        Ok(Tail::Shrank { .. } | Tail::Replaced { .. }) => Advance::Restart,
        Err(failure) => Advance::Failed(failure),
    }
}

fn is_silent(page: &ConversationPage) -> bool {
    page.messages.is_empty() && page.metadata.is_none() && page.progress.is_none()
}

fn push(stream_id: &str, page: ConversationPage, ended: Option<TranscriptStreamEnd>) -> ServerMessage {
    ServerMessage::ConversationUpdate(ConversationUpdate {
        stream_id: stream_id.to_owned(),
        page,
        ended,
    })
}

fn ended_page() -> ConversationPage {
    ConversationPage {
        reset: false,
        messages: Vec::new(),
        cursor: None,
        older_cursor: None,
        metadata: None,
        progress: None,
    }
}

/// 定期檢查對話紀錄,有新內容就推送增量;紀錄被換掉時重送快照;不見或讀不到時推送結束原因後停止。
/// app 跟不上時等這條串流有空間才讀下一段:內容留在磁碟上,從游標接著讀,不缺也不佔記憶體。
pub(crate) async fn track(
    path: PathBuf,
    agent: AgentKind,
    mut stream: StreamState,
    limit: usize,
    max_bytes: Option<u64>,
    stream_id: String,
    queue: SubscriptionQueue,
) {
    let mut caught_up = true;
    loop {
        if caught_up {
            tokio::time::sleep(FOLLOW_INTERVAL).await;
        }
        let reading = path.clone();
        let (outcome, returned) = blocking(move || {
            let outcome = advance(&reading, agent, &mut stream);
            (outcome, stream)
        })
        .await;
        stream = returned;
        caught_up = true;
        match outcome {
            Advance::Idle => {}
            Advance::Page(page) => {
                caught_up = false;
                if !is_silent(&page) {
                    queue.send(&push(&stream_id, page, None)).await;
                }
            }
            Advance::Restart => {
                let reading = path.clone();
                match blocking(move || snapshot(&reading, agent, limit, max_bytes)).await {
                    Ok((page, restarted)) => {
                        stream = restarted;
                        queue.send(&push(&stream_id, page, None)).await;
                    }
                    Err(failure) => {
                        queue.send(&push(&stream_id, ended_page(), Some(end_reason(&failure)))).await;
                        return;
                    }
                }
            }
            Advance::Failed(failure) => {
                queue.send(&push(&stream_id, ended_page(), Some(end_reason(&failure)))).await;
                return;
            }
        }
    }
}

pub(crate) fn end_reason(failure: &TranscriptFailure) -> TranscriptStreamEnd {
    match failure {
        TranscriptFailure::Absent => TranscriptStreamEnd::Absent,
        _ => TranscriptStreamEnd::Unreadable,
    }
}

// MARK: - 列表預覽

/// 列表預覽:依版本回 unchanged,否則依檔尾(或附加的部分)算最後一句與進度。
pub(crate) fn preview(path: &Path, agent: AgentKind, key: String, known_version: Option<&str>) -> Result<ConversationPreview, TranscriptFailure> {
    let read = transcript_reads::preview(path, known_version)?;
    if read.change == TranscriptPreviewChange::Unchanged {
        return Ok(ConversationPreview {
            key,
            change: read.change,
            version: read.version,
            text: None,
            date: None,
            is_from_user: None,
            progress: None,
        });
    }
    let messages: Vec<TranscriptMessage> = parse_records(agent, &read.records).into_iter().map(|(_, message)| message).collect();
    let mut facts = ConversationFacts::default();
    fold_facts(&mut facts, agent, &read.records);
    let last = preview_of(&messages);
    Ok(ConversationPreview {
        key,
        change: read.change,
        version: read.version,
        text: last.as_ref().map(|last| last.text.clone()),
        date: last.as_ref().and_then(|last| last.date.clone()),
        is_from_user: last.as_ref().map(|last| last.is_from_user),
        progress: facts.progress(),
    })
}

/// 預覽的最後一句。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewText {
    pub text: String,
    pub date: Option<String>,
    pub is_from_user: bool,
}

/// 最後一則非 sidechain、非 system、有文字的訊息;去掉 Markdown 標記、壓縮空白、截 200 字。
fn preview_of(messages: &[TranscriptMessage]) -> Option<PreviewText> {
    for message in messages.iter().rev().filter(|message| !message.is_sidechain && message.role != Role::System) {
        let texts: Vec<String> = message
            .parts
            .iter()
            .filter_map(|part| match part {
                TranscriptPart::Text { text } => Some(text.clone()),
                TranscriptPart::ShellInput { command } => Some(format!("! {command}")),
                _ => None,
            })
            .collect();
        let candidate = if message.role == Role::User {
            (!texts.is_empty()).then(|| without_image_markers(&texts.join("\n")))
        } else {
            texts.last().cloned()
        };
        let Some(candidate) = candidate else {
            continue;
        };
        let plain = plain_text(&candidate);
        if plain.is_empty() {
            continue;
        }
        return Some(PreviewText {
            text: truncated(&plain, PREVIEW_TEXT_LIMIT),
            date: message.date.clone(),
            is_from_user: message.role == Role::User,
        });
    }
    None
}

/// 使用者文字去掉 `[Image: source: …]` 行與 `[Image #N]` 標記。
fn without_image_markers(text: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("[Image: source: ") && trimmed.ends_with(']') {
            continue;
        }
        let stripped = remove_image_numbers(line);
        if stripped != line && stripped.trim().is_empty() {
            continue;
        }
        kept.push(stripped);
    }
    kept.join("\n").trim().to_owned()
}

fn remove_image_numbers(line: &str) -> String {
    let mut output = String::new();
    let mut rest = line;
    while let Some(start) = rest.find("[Image #") {
        let after = &rest[start + "[Image #".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            output.push_str(&rest[..start]);
            rest = &after[digits + 1..];
        } else {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
        }
    }
    output.push_str(rest);
    output
}

fn plain_text(text: &str) -> String {
    let cleaned = text.replace("**", "").replace("__", "").replace('`', "");
    let lines: Vec<&str> = cleaned.split('\n').map(markdown_leader_removed).collect();
    lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 行首的標題、清單記號。
fn markdown_leader_removed(line: &str) -> &str {
    let line = line.trim_start();
    if line.starts_with('#') {
        return line.trim_start_matches('#').trim_start();
    }
    let mut characters = line.chars();
    if let (Some('-' | '*' | '+'), Some(next)) = (characters.next(), characters.next())
        && next.is_whitespace()
    {
        return line[1..].trim_start();
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(after) = line[digits..].strip_prefix(['.', ')'])
        && after.starts_with(char::is_whitespace)
    {
        return after.trim_start();
    }
    line
}

// MARK: - subagent 與離開摘要

pub(crate) struct SubagentRead {
    pub subagent_path: Option<String>,
    pub checksum: String,
    pub messages: Option<Vec<String>>,
}

/// subagent 對話紀錄的路徑(還沒有時 `None`)與父紀錄中提到這個委派的訊息。
pub(crate) fn subagent(
    parent: &Path,
    agent: AgentKind,
    call_id: &str,
    agent_id: &str,
    known_checksum: Option<&str>,
) -> Result<SubagentRead, TranscriptFailure> {
    let subagent_path = match transcript_reads::find_subagent(parent, call_id) {
        Ok(path) => Some(path.to_string_lossy().into_owned()),
        Err(TranscriptFailure::Absent) => None,
        Err(other) => return Err(other),
    };
    let lines = transcript_reads::delegation_lines(parent, &[call_id, agent_id], known_checksum)?;
    let messages = lines.records.map(|records| message_texts(&parse_records(agent, &records)));
    Ok(SubagentRead {
        subagent_path,
        checksum: lines.checksum,
        messages,
    })
}

fn parse_time(text: &str) -> Option<SystemTime> {
    humantime::parse_rfc3339(&normalized_date(text)?).ok()
}

/// 離開期間 `since` 之後(含 `until` 以前)Agent 回覆的輪數與工作分鐘。
pub(crate) fn away(path: &Path, agent: AgentKind, since: SystemTime, until: Option<SystemTime>) -> Result<(i64, i64), TranscriptFailure> {
    let size = transcript::probe(path)?;
    let chunk = transcript::window(path, size, AWAY_LINES, Some(AWAY_BYTES))?;
    let messages: Vec<TranscriptMessage> = parse_records(agent, &chunk.records).into_iter().map(|(_, message)| message).collect();
    Ok(away_of(&messages, since, until))
}

fn away_of(messages: &[TranscriptMessage], since: SystemTime, until: Option<SystemTime>) -> (i64, i64) {
    let mut started = false;
    let mut has_reply = false;
    let mut has_any_reply = false;
    let mut turns = 0_i64;
    let mut seconds = 0_f64;
    let mut dates: Vec<SystemTime> = Vec::new();
    let mut close_turn = |dates: &mut Vec<SystemTime>, has_reply: &mut bool| {
        if *has_reply {
            turns += 1;
            if let (Some(first), Some(last)) = (dates.iter().min(), dates.iter().max()) {
                seconds += last.duration_since(*first).map_or(0.0, |elapsed| elapsed.as_secs_f64());
            }
        }
        dates.clear();
        *has_reply = false;
    };
    for message in messages.iter().filter(|message| !message.is_sidechain) {
        let date = message.date.as_deref().and_then(parse_time);
        match date {
            Some(date) => {
                if date <= since && !started {
                    continue;
                }
                if until.is_some_and(|until| date > until) {
                    break;
                }
            }
            None if !started => continue,
            None => {}
        }
        started = true;
        let has_text = message.parts.iter().any(|part| matches!(part, TranscriptPart::Text { .. }));
        if message.role == Role::User && has_text {
            close_turn(&mut dates, &mut has_reply);
        }
        if let Some(date) = date {
            dates.push(date);
        }
        if message.role == Role::Assistant && has_text {
            has_reply = true;
            has_any_reply = true;
        }
    }
    close_turn(&mut dates, &mut has_reply);
    if !started || !has_any_reply || turns == 0 {
        return (0, 0);
    }
    (turns, (seconds / 60.0).round() as i64)
}

pub(crate) fn parse_since(text: &str) -> Option<SystemTime> {
    parse_time(text)
}

// MARK: - 共用案例用的入口

fn agent_of(herdr_name: &str) -> AgentKind {
    AgentKind::from_herdr(herdr_name).unwrap_or_else(|| panic!("不認得的 agent:{herdr_name}"))
}

fn records_of(lines: &[&str]) -> Vec<Record> {
    lines
        .iter()
        .map(|line| Record {
            length: line.len() as u64,
            text: (*line).to_owned(),
        })
        .collect()
}

/// 依序讀過 `lines` 後的 metadata 與進度(共用案例 `protocol/conversation-state-cases.json`)。
pub fn facts_after(herdr_agent: &str, lines: &[&str]) -> (Option<ConversationMetadata>, Option<ConversationProgress>) {
    let mut facts = ConversationFacts::default();
    fold_facts(&mut facts, agent_of(herdr_agent), &records_of(lines));
    (facts.metadata(), facts.progress())
}

/// `lines` 的列表預覽最後一句。
pub fn preview_text_of(herdr_agent: &str, lines: &[&str]) -> Option<PreviewText> {
    let agent = agent_of(herdr_agent);
    let messages: Vec<TranscriptMessage> = parse_records(agent, &records_of(lines)).into_iter().map(|(_, message)| message).collect();
    preview_of(&messages)
}

/// `lines` 的離開摘要(輪數, 工作分鐘)。
pub fn away_summary_of(herdr_agent: &str, lines: &[&str], since: &str, until: Option<&str>) -> (i64, i64) {
    let agent = agent_of(herdr_agent);
    let messages: Vec<TranscriptMessage> = parse_records(agent, &records_of(lines)).into_iter().map(|(_, message)| message).collect();
    away_of(
        &messages,
        parse_time(since).expect("since 是 RFC 3339"),
        until.map(|until| parse_time(until).expect("until 是 RFC 3339")),
    )
}

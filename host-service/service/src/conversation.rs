//! 核心聊天通道(raychiutw/purrdr.host#158、ADR-0024):主機直接讀對話紀錄，送已解析的訊息、metadata 與進度。
//! 對話紀錄是唯一正本。游標是「主機版本 + 位置 + 檔案指紋」(路徑、檔頭、游標前內容的雜湊),主機產生、裝置原樣帶回;對不上就重送快照。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::agent_kind::AgentKind;
use crate::agent_source::ConversationChange;
use crate::claude_branch::{self, Anchor};
use crate::claude_transcript::{self, Role, TranscriptMessage, TranscriptPart};
use crate::follow::{self, Check};
use crate::message_text;
use crate::protocol::{
    ConversationMetadata, ConversationPage, ConversationPreview, ConversationProgress, ConversationTodo, ConversationUpdate, ServerMessage, TranscriptContext,
    TranscriptPreviewChange, TranscriptStreamEnd,
};
use crate::subscription_queue::SubscriptionQueue;
use crate::text_format::hex;
use crate::tool_output;
use crate::transcript::{self, Chunk, LongLineScan, Record, Tail, TranscriptFailure};
use crate::transcript_json::{normalized_date, string, truncated};
use crate::transcript_reader::{CallLookup, Options, Resume, Span, Transcript};
use crate::transcript_reads;

mod claude_tasks;

use claude_tasks::ClaudeTasks;

/// 快照往前讀的預設與最大 byte 數(單次讀取的上限)。
const DEFAULT_SNAPSHOT_BYTES: u64 = 4 << 20;
const MAX_SNAPSHOT_BYTES: u64 = 8 << 20;
/// 一頁最多幾則訊息(`limit` 夾到這個數)。
pub(crate) const MAX_PAGE_MESSAGES: usize = 1_000;
/// 為了 metadata 與進度往快照之前多看的範圍。
const LOOKBACK_LINES: usize = 2_000;
const LOOKBACK_BYTES: u64 = 4 << 20;
/// 追蹤時每次最多讀的 bytes(落後更多時分段接著送)。
const STEP_BYTES: u64 = 4 << 20;
/// 離開摘要讀的檔尾範圍。
const AWAY_LINES: usize = 400;
const AWAY_BYTES: u64 = 256 << 10;
const PREVIEW_TEXT_LIMIT: usize = 200;

// MARK: - 游標

const VERSION_PREFIX: &str = concat!(env!("CARGO_PKG_VERSION"), "~");

pub(crate) fn versioned_cursor(position: &str) -> String {
    format!("{VERSION_PREFIX}{position}")
}

pub(crate) fn position_from_this_version(cursor: &str) -> Option<&str> {
    cursor.strip_prefix(VERSION_PREFIX)
}

/// 游標綁定的檔頭長度。
const HEAD_BYTES: u64 = 256;
const FINGERPRINT_BYTES: usize = 16;

/// 檔案指紋:路徑、檔頭、游標前內容與位置的雜湊;換檔、改名、fork 出來的另一份都對不上。
fn fingerprint(path: &Path, offset: u64, head: &[u8], anchor: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    for part in [head, anchor] {
        hasher.update([0]);
        hasher.update(part);
    }
    hasher.update([0]);
    hasher.update(offset.to_be_bytes());
    hex(&hasher.finalize()[..FINGERPRINT_BYTES])
}

fn encode_cursor(path: &Path, offset: u64, head: &[u8], anchor: &[u8]) -> String {
    versioned_cursor(&format!("{offset}.{}", fingerprint(path, offset, head, anchor)))
}

fn decode_cursor(text: &str) -> Option<(u64, String)> {
    let text = position_from_this_version(text)?;
    // `~` 之後是往前翻帶的分支接點(見 `claude_branch::Anchor`),不屬於位置與指紋。
    let text = text.split_once('~').map_or(text, |(position, _)| position);
    let (offset, fingerprint) = text.split_once('.')?;
    let is_fingerprint = fingerprint.len() == FINGERPRINT_BYTES * 2 && fingerprint.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    is_fingerprint.then_some((offset.parse().ok()?, fingerprint.to_owned()))
}

/// 游標位置的檔頭與游標前內容。
fn identity_at(path: &Path, offset: u64) -> Result<(Vec<u8>, Vec<u8>), TranscriptFailure> {
    Ok((transcript::head(path, offset.min(HEAD_BYTES))?, transcript::anchor(path, offset)?))
}

/// 游標仍指向這個檔案裡同一個位置;回傳游標前內容(接著追蹤用)。
fn validated_cursor(path: &Path, offset: u64, expected: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    if transcript::probe(path).ok()? < offset {
        return None;
    }
    let (head, anchor) = identity_at(path, offset).ok()?;
    (fingerprint(path, offset, &head, &anchor) == expected).then_some((head, anchor))
}

// MARK: - metadata 與進度

const NO_PROGRESS: ConversationProgress = ConversationProgress {
    context: None,
    todos: None,
    todos_known: None,
    permission_mode: None,
    observed_permission_modes: None,
};

/// 從對話紀錄逐行讀出的最新狀態;較晚的值覆蓋較早的。
#[derive(Debug, Clone, Default)]
pub struct ConversationFacts {
    model: Option<String>,
    effort: Option<String>,
    approval_policy: Option<String>,
    context: Option<TranscriptContext>,
    todos: Option<Vec<ConversationTodo>>,
    /// 用 Task 工具列的;`uses_tasks` 是最近一次列待辦用的就是它。
    tasks: ClaudeTasks,
    uses_tasks: bool,
    /// Codex 直接呼叫過工具。
    calls_tools: bool,
    /// Codex 把工具包在程式裡呼叫,裡面有沒有列待辦看不出來。
    wraps_tools: bool,
    /// 只讀到一部分,更早的沒有看過。
    misses_earlier: bool,
    permission_mode: Option<&'static str>,
    observed_permission_modes: Vec<&'static str>,
    /// 最後一筆 `/effort ultracode` 指令輸出的結果(`on`／`off`;Claude Code)。
    ultracode: Option<&'static str>,
    /// 對話紀錄記載的 Agent 版本(Claude 每一行的 `version`、Codex 的 `session_meta.payload.cli_version`);診斷與 `agent.controls` 用。
    agent_version: Option<String>,
}

impl ConversationFacts {
    pub(crate) fn apply(&mut self, agent: AgentKind, line: &str) {
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(context) = agent.context_dialect().and_then(|dialect| dialect.latest([line])) {
            self.context = Some(context);
        }
        self.record_agent_version(agent, &object);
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
            todos: if self.uses_tasks { self.tasks.todos() } else { self.todos.clone() },
            todos_known: None,
            permission_mode: self.permission_mode.map(str::to_owned),
            observed_permission_modes: (!self.observed_permission_modes.is_empty())
                .then(|| self.observed_permission_modes.iter().map(|mode| (*mode).to_owned()).collect()),
        };
        unless_empty(progress)
    }

    /// 對話頁用的進度,也說看不看得出有沒有待辦。
    pub(crate) fn page_progress(&self) -> Option<ConversationProgress> {
        let todos_known = if self.uses_tasks && self.tasks.todos().is_none() {
            Some(false)
        } else {
            (self.calls_tools && !self.wraps_tools && !self.misses_earlier).then_some(true)
        };
        if todos_known.is_none() {
            return self.progress();
        }
        Some(ConversationProgress {
            todos_known,
            ..self.progress().unwrap_or(NO_PROGRESS)
        })
    }

    /// 列表預覽用的進度。接著上次讀的那一段看不出 Task 工具的整份清單,app 會沿用舊的,所以都不帶。
    fn preview_progress(mut self) -> Option<ConversationProgress> {
        self.tasks = ClaudeTasks::default();
        self.uses_tasks = false;
        self.progress()
    }

    /// Agent 版本:只認長得像版本的字串(英數、點、連字號、加號,最多 32 字元),不收任意文字。
    fn record_agent_version(&mut self, agent: AgentKind, object: &Map<String, Value>) {
        let version = match agent {
            AgentKind::Claude => string(object, "version"),
            AgentKind::Codex if string(object, "type") == Some("session_meta") => object
                .get("payload")
                .and_then(Value::as_object)
                .and_then(|payload| string(payload, "cli_version")),
            _ => None,
        };
        if let Some(version) = version.filter(|version| is_version(version)) {
            self.agent_version = Some(version.to_owned());
        }
    }

    pub(crate) fn agent_version(&self) -> Option<&str> {
        self.agent_version.as_deref()
    }

    pub(crate) fn permission_mode(&self) -> Option<&'static str> {
        self.permission_mode
    }

    pub(crate) fn ultracode(&self) -> Option<&'static str> {
        self.ultracode
    }

    pub(crate) fn observed_permission_modes(&self) -> &[&'static str] {
        &self.observed_permission_modes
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
                    if string(block, "type") != Some("tool_use") {
                        continue;
                    }
                    self.tasks.call(block);
                    if string(block, "name") == Some("TodoWrite")
                        && let Some(items) = block.get("input").and_then(|input| input.get("todos")).and_then(Value::as_array)
                    {
                        self.todos = Some(items.iter().filter_map(|item| todo(item, "content")).collect());
                        self.uses_tasks = false;
                    }
                }
            }
            Some("permission-mode") => self.record_permission_mode(object.get("permissionMode")),
            Some("user") => {
                if !is_sidechain {
                    self.record_permission_mode(object.get("permissionMode"));
                    self.uses_tasks |= self.tasks.answer(object);
                }
                for message in claude_transcript::messages(line) {
                    for part in message.parts {
                        if let TranscriptPart::Note { text } = part {
                            if let Some(effort) = effort_from_command_output(&text) {
                                self.set_effort(&effort);
                            }
                            if let Some(ultracode) = ultracode_from_command_output(&text) {
                                self.ultracode = Some(ultracode);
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
        if string(object, "type") == Some("response_item") {
            self.calls_tools |= string(payload, "type") == Some("function_call");
            self.wraps_tools |= string(payload, "type") == Some("custom_tool_call") && string(payload, "name") == Some("exec");
        }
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

pub(crate) fn is_version(text: &str) -> bool {
    (1..=32).contains(&text.len())
        && text.bytes().next().is_some_and(|byte| byte.is_ascii_digit())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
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
    Some(ConversationTodo {
        text: message_text::redact(text),
        status: todo_status(item.get("status")).to_owned(),
    })
}

fn todo_status(status: Option<&Value>) -> &'static str {
    match status.and_then(Value::as_str) {
        Some("completed") => "completed",
        Some("in_progress") => "in_progress",
        _ => "pending",
    }
}

/// 斜線指令的本地輸出(對話紀錄的 `local-command-stdout` 與畫面上的 `⎿` 行共用這一份判讀,錄製 2.1.349)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommandOutput {
    /// `Set effort level to X (this session only)`／`(saved as your default for new sessions)`;`session_only` 為假代表存進了使用者設定。
    Effort { level: String, session_only: bool },
    /// `Set model to X for this session only`／`Set model to X and saved as your default for new sessions`／`Kept model as X`;
    /// `session_only` 為假代表存進了使用者設定(`Kept` 沒有寫入,算真)。
    Model { name: String, session_only: bool },
    /// `Ultracode on (this session only): …`、`Ultracode off. …`;`on`／`off`。
    Ultracode(&'static str),
    /// `ultracode is not available for this session`(措辭只依 Claude Code 執行檔字串,沒有錄製)。
    UltracodeUnavailable,
}

/// 指令輸出是否明說「只用在這個 session」(effort 是 `(this session only)`、模型是 `for this session only`)。
/// **正向判斷**:認得這句才算;`saved as your default` 與任何未知措辭都不算,措辭一變寧可失敗也不誤判成功。
fn reports_session_only(text: &str) -> bool {
    text.contains("this session only")
}

/// 判讀一行指令輸出(已去 `⎿` 與前後空白也可,這裡會再去一次);認不得回 `None`。
pub(crate) fn parse_command_output(note: &str) -> Option<CommandOutput> {
    const EFFORT: &str = "Set effort level to ";
    let text = note.trim().trim_start_matches('⎿').trim();
    if let Some(at) = text.find(EFFORT) {
        let rest = &text[at + EFFORT.len()..];
        let level: String = rest
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        return (!level.is_empty()).then(|| CommandOutput::Effort {
            level,
            session_only: reports_session_only(rest),
        });
    }
    if let Some(rest) = text.strip_prefix("Set model to ").or_else(|| text.strip_prefix("Kept model as ")) {
        let end = [" for this session only", " and saved as", " (saved"]
            .iter()
            .filter_map(|marker| rest.find(marker))
            .min()
            .unwrap_or(rest.len());
        // 閒置時寫進對話紀錄的名稱帶反引號(2.1.356),畫面上沒有。
        let name = rest[..end].trim().trim_matches('`').trim().to_owned();
        let kept = text.starts_with("Kept model as ");
        return (!name.is_empty()).then(|| CommandOutput::Model {
            name,
            session_only: kept || reports_session_only(rest),
        });
    }
    if text.starts_with("Ultracode on") {
        Some(CommandOutput::Ultracode("on"))
    } else if text.starts_with("Ultracode off") {
        Some(CommandOutput::Ultracode("off"))
    } else if text.to_ascii_lowercase().contains("ultracode is not available for this session") {
        Some(CommandOutput::UltracodeUnavailable)
    } else {
        None
    }
}

fn effort_from_command_output(note: &str) -> Option<String> {
    match parse_command_output(note)? {
        CommandOutput::Effort { level, .. } => Some(level),
        _ => None,
    }
}

/// 對話紀錄只收狀態(`on`／`off`);「not available」不是狀態。
fn ultracode_from_command_output(note: &str) -> Option<&'static str> {
    match parse_command_output(note)? {
        CommandOutput::Ultracode(state) => Some(state),
        _ => None,
    }
}

/// `/model` 的輸出;X 帶括號的 `claude-…` id 時取 id。
fn model_from_command_output(note: &str) -> Option<String> {
    let CommandOutput::Model { name: value, .. } = parse_command_output(note)? else {
        return None;
    };
    let value = value.as_str();
    if let Some(start) = value.find("(claude-") {
        let id: String = value[start + 1..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '[' | ']'))
            .collect();
        if value[start + 1 + id.len()..].starts_with(')') {
            return Some(id);
        }
    }
    Some(value.to_owned())
}

// MARK: - 解析

/// 一批紀錄的原始文字行(餵給 `Transcript` 用)。
fn record_lines(records: &[Record]) -> Vec<&str> {
    records.iter().map(|record| record.text.as_str()).collect()
}

/// 每行解出的訊息(行序號, 訊息)。
fn parse_records(agent: AgentKind, records: &[Record]) -> Vec<(usize, TranscriptMessage)> {
    let lines = record_lines(records);
    Transcript::new(agent, Options::default()).feed_complete(&lines)
}

/// 與 `parse_records` 相同,但工具結果不截斷(送給 app 的摘錄由 `message_text` 遮蔽後再截,並帶來源位置;#200)。
fn parse_records_full(agent: AgentKind, records: &[Record]) -> Vec<(usize, TranscriptMessage)> {
    let lines = record_lines(records);
    Transcript::new(agent, Options::full()).feed_complete(&lines)
}

/// 每一行在對話紀錄檔裡的位置,用來替截斷的工具結果發來源位置(#200)。
pub(crate) struct LineSources<'a> {
    path: &'a Path,
    records: &'a [Record],
    /// 每行的起點。
    offsets: Vec<u64>,
}

impl<'a> LineSources<'a> {
    /// `records` 是檔案裡從 `start` 起連續的行(每行後面一個換行)。
    pub(crate) fn contiguous(path: &'a Path, start: u64, records: &'a [Record]) -> Self {
        let mut next = start;
        let offsets = records
            .iter()
            .map(|record| {
                let offset = next;
                next += record.length + 1;
                offset
            })
            .collect();
        LineSources { path, records, offsets }
    }

    /// 各行的起點已知(不一定連續,例如只取含某些 id 的行)。
    pub(crate) fn at(path: &'a Path, records: &'a [Record], offsets: &[u64]) -> Self {
        LineSources {
            path,
            records,
            offsets: offsets.to_vec(),
        }
    }

    fn source(&self, line: usize, ordinal: usize) -> Option<String> {
        let record = self.records.get(line)?;
        let offset = *self.offsets.get(line)?;
        Some(tool_output::issue(self.path, offset, record.length, ordinal, &record.text))
    }
}

/// 訊息的 JSON 文字;同 id 的留第一次出現的位置、最後一次的內容。
fn message_texts(parsed: &[(usize, TranscriptMessage)], sources: &LineSources) -> Vec<String> {
    let mut ids: Vec<&str> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    // 每一行已經用掉幾個工具結果序號(同一行可解出多則訊息)。
    let mut used: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (line, message) in parsed {
        let first = *used.get(line).unwrap_or(&0);
        let results = message.parts.iter().filter(|part| matches!(part, TranscriptPart::ToolResult { .. })).count();
        used.insert(*line, first + results);
        let text = message_text::message_text(message, first, &|ordinal| sources.source(*line, ordinal));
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
    /// 目前的鏈在 `boundary` 之前接上哪裡(只有 Claude 有分支):往前翻的游標帶著,下一頁才分得出舊分支(#201)。
    older_anchor: Option<Anchor>,
    /// 讀這個視窗的解析器;快照接著追蹤時交給 `StreamState`(帶著分支與圖片註記的狀態)。
    transcript: Transcript,
    /// 視窗尾端還在等註記的 prompt 扣在哪(只有 `live` 的快照才有):已送出的游標要停在它前面(#388)。
    resume: Resume,
}

/// `transcript::window`,但 `end` 之前最後的行都超過 `max_bytes`(讀不進範圍)時略過它們:超大行不成為訊息，往前翻才一定有進展。
/// 回傳的 `end` 仍是原本的終點(追蹤從那裡接著);結尾還沒寫完的行留給追蹤。
fn window_skipping_oversized_lines(path: &Path, end: u64, lines: usize, max_bytes: u64) -> Result<Chunk, TranscriptFailure> {
    let mut window_end = end;
    let mut tracking_from: Option<u64> = None;
    loop {
        let mut chunk = transcript::window(path, window_end, lines, Some(max_bytes))?;
        if !chunk.records.is_empty() || window_end == 0 {
            if let Some(tracking_from) = tracking_from {
                chunk.end = tracking_from;
            }
            return Ok(chunk);
        }
        match transcript::last_line_range(path, window_end)? {
            Some((_, line_end)) if line_end < window_end => {
                tracking_from.get_or_insert(line_end);
                window_end = line_end;
            }
            Some((line_start, _)) => {
                tracking_from.get_or_insert(window_end);
                window_end = line_start;
            }
            None => {
                chunk.start = 0;
                chunk.end = tracking_from.unwrap_or(0);
                return Ok(chunk);
            }
        }
    }
}

/// 以 `end` 為終點往前取最近 `limit` 則訊息。
/// `live` 為真(快照,視窗尾端就是檔案尾端)時,尾端帶圖的 prompt 若註記還沒到就扣住、交給追蹤等;往前翻的視窗不會有註記晚到,一律放出。
fn read_window(
    path: &Path,
    agent: AgentKind,
    end: u64,
    limit: usize,
    max_bytes: u64,
    anchor: Option<&Anchor>,
    live: bool,
) -> Result<Window, TranscriptFailure> {
    let limit = limit.clamp(1, MAX_PAGE_MESSAGES);
    let mut lines = limit.max(16);
    let mut previous_start = None;
    let (chunk, mut parsed, mut transcript, mut resume) = loop {
        let chunk = window_skipping_oversized_lines(path, end, lines, max_bytes)?;
        let mut transcript = Transcript::new(agent, Options::full().anchored(anchor).with_call_lookup(call_lookup(path)));
        let texts = record_lines(&chunk.records);
        let feed = transcript.feed(Span::Window, &texts);
        let (parsed, resume) = (feed.messages, feed.resume);
        if parsed.len() >= limit || chunk.start == 0 || previous_start == Some(chunk.start) || lines > usize::MAX / 4 {
            break (chunk, parsed, transcript, resume);
        }
        previous_start = Some(chunk.start);
        lines = lines.saturating_mul(2);
    };
    if !live {
        parsed.extend(transcript.settle());
        resume = Resume::End;
    }
    let first_kept_line = if parsed.len() > limit { parsed[parsed.len() - limit].0 } else { 0 };
    let boundary = chunk.start + chunk.records[..first_kept_line].iter().map(|record| record.length + 1).sum::<u64>();
    let kept: Vec<(usize, TranscriptMessage)> = parsed.into_iter().filter(|(line, _)| *line >= first_kept_line).collect();
    let older_anchor = transcript.older_anchor(first_kept_line);
    Ok(Window {
        messages: message_texts(&kept, &LineSources::contiguous(path, chunk.start, &chunk.records)),
        boundary,
        chunk,
        older_anchor,
        transcript,
        resume,
    })
}

pub(crate) fn snapshot_max_bytes(max_bytes: Option<u64>) -> u64 {
    max_bytes.unwrap_or(DEFAULT_SNAPSHOT_BYTES).min(MAX_SNAPSHOT_BYTES)
}

/// 追蹤中的一段對話:位置、檔案指紋用的檔頭與游標前內容、超長行掃描進度,與累積的狀態。
pub(crate) struct StreamState {
    path: PathBuf,
    /// 讀到哪(下次從這裡接著讀)。
    cursor: u64,
    /// 已經送給 app 的位置:帶圖的 prompt 還在等註記時停在它前面,重連才讀得回來重新合併(#241)。
    sent: u64,
    head: Vec<u8>,
    anchor: Vec<u8>,
    scan: LongLineScan,
    facts: ConversationFacts,
    sent_metadata: Option<ConversationMetadata>,
    sent_progress: Option<ConversationProgress>,
    /// 分支與圖片註記的跨行狀態(#201、#213)。新行接不上鏈尾就是 rewind,重送快照。
    transcript: Transcript,
}

impl StreamState {
    fn new(path: &Path, cursor: u64, head: Vec<u8>, anchor: Vec<u8>, facts: ConversationFacts, transcript: Transcript) -> Self {
        StreamState {
            path: path.to_owned(),
            cursor,
            sent: cursor,
            head,
            anchor,
            scan: LongLineScan::default(),
            facts,
            sent_metadata: None,
            sent_progress: None,
            transcript,
        }
    }

    /// 送給 app 的游標。`sent` 落後於讀到的位置時,指紋要另外讀那個位置。
    fn live_cursor(&self) -> Result<String, TranscriptFailure> {
        if self.sent == self.cursor {
            Ok(encode_cursor(&self.path, self.cursor, &self.head, &self.anchor))
        } else {
            cursor_at(&self.path, self.sent, None)
        }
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
        let current = self.facts.page_progress();
        (current.is_some() && current != self.sent_progress).then(|| {
            self.sent_progress.clone_from(&current);
            current.unwrap()
        })
    }
}

/// metadata 與進度要看的前文:`from` 之前有限範圍的行。
/// 回傳讀到的前文(供建立分支追蹤用)。
fn lookback(path: &Path, agent: AgentKind, from: u64, facts: &mut ConversationFacts) -> Vec<Record> {
    if from == 0 {
        return Vec::new();
    }
    match transcript::window(path, from, LOOKBACK_LINES, Some(LOOKBACK_BYTES)) {
        Ok(earlier) => {
            facts.misses_earlier = earlier.start > 0;
            fold_facts(facts, agent, &earlier.records);
            earlier.records
        }
        Err(_) => {
            facts.misses_earlier = true;
            Vec::new()
        }
    }
}

/// 依呼叫 id 回頭查對話紀錄裡那個工具呼叫的名稱(快照從結果開始、往前翻頁、增量時,呼叫不在手上)。
fn call_lookup(path: &Path) -> CallLookup {
    let path = path.to_path_buf();
    CallLookup::new(move |call_id| transcript::tool_name_of_call(&path, call_id))
}

/// 前文的行交給解析器,接著追蹤時用它建立分支追蹤。
fn with_context(path: &Path, agent: AgentKind, records: &[Record]) -> Transcript {
    let mut transcript = Transcript::new(agent, Options::full().with_call_lookup(call_lookup(path)));
    let lines = record_lines(records);
    transcript.feed(Span::Context, &lines);
    transcript
}

/// 位置 `offset` 的游標文字。
fn cursor_at(path: &Path, offset: u64, branch: Option<&Anchor>) -> Result<String, TranscriptFailure> {
    let (head, anchor) = identity_at(path, offset)?;
    let mut cursor = encode_cursor(path, offset, &head, &anchor);
    if let Some(branch) = branch {
        cursor.push_str(&claude_branch::anchor_text(branch));
    }
    Ok(cursor)
}

/// 游標帶的分支接點(沒有或格式不對 `None`)。
fn cursor_branch(text: &str) -> Option<Anchor> {
    let text = position_from_this_version(text)?;
    text.find('~').and_then(|at| claude_branch::parse_anchor_text(&text[at..]))
}

/// 往前翻的游標:到頂(0)或沒有進展(不比 `before` 小)時沒有。
fn older_cursor_of(path: &Path, boundary: u64, before: u64, branch: Option<&Anchor>) -> Result<Option<String>, TranscriptFailure> {
    if boundary == 0 || boundary >= before {
        return Ok(None);
    }
    cursor_at(path, boundary, branch).map(Some)
}

/// 快照:最近 `limit` 則訊息、metadata、進度、游標,並備好接著追蹤的狀態。
pub(crate) fn snapshot(path: &Path, agent: AgentKind, limit: usize, max_bytes: Option<u64>) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    snapshot_with(path, agent, limit, max_bytes, true)
}

/// `live` 為假時尾端帶圖的 prompt 不扣(只要頁面、不接著追蹤的地方用,例如往前翻游標失效的 fallback)。
fn snapshot_with(
    path: &Path,
    agent: AgentKind,
    limit: usize,
    max_bytes: Option<u64>,
    live: bool,
) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    let size = transcript::probe(path)?;
    let window = read_window(path, agent, size, limit, snapshot_max_bytes(max_bytes), None, live)?;
    let mut facts = ConversationFacts::default();
    let earlier = lookback(path, agent, window.chunk.start, &mut facts);
    fold_facts(&mut facts, agent, &window.chunk.records);
    let mut transcript = window.transcript;
    let lines = record_lines(&earlier);
    transcript.feed(Span::Context, &lines);
    let (head, anchor) = identity_at(path, window.chunk.end)?;
    let older_cursor = older_cursor_of(path, window.boundary, u64::MAX, window.older_anchor.as_ref())?;
    let mut stream = StreamState::new(path, window.chunk.end, head, anchor, facts, transcript);
    if let Resume::Line(line) = window.resume {
        // 帶圖的 prompt 還在等註記:游標停在它前面,重連才讀得回來重新合併。
        stream.sent = window.chunk.start + window.chunk.records[..line].iter().map(|record| record.length + 1).sum::<u64>();
    }
    let page = ConversationPage {
        suggestion: None,
        reset: true,
        messages: window.messages,
        cursor: Some(stream.live_cursor()?),
        older_cursor,
        metadata: stream.changed_metadata(),
        progress: stream.changed_progress(),
    };
    Ok((page, stream))
}

/// 對話目前的設定與進度(`agent.controls` 用):只讀尾端與往前的有限範圍,不回訊息。
pub(crate) fn facts_of(path: &Path, agent: AgentKind) -> Result<ConversationFacts, TranscriptFailure> {
    let (_, stream) = snapshot(path, agent, 1, None)?;
    Ok(stream.facts)
}

/// 開啟:游標有效且落後不超過快照上限時只回之後的增量,否則快照。
pub(crate) fn open(
    path: &Path,
    agent: AgentKind,
    limit: usize,
    max_bytes: Option<u64>,
    cursor: Option<&str>,
) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    if let Some((offset, expected)) = cursor.and_then(decode_cursor)
        && let Some((head, anchor)) = validated_cursor(path, offset, &expected)
        && transcript::probe(path)? - offset <= snapshot_max_bytes(max_bytes)
    {
        return resume(path, agent, limit, max_bytes, offset, head, anchor);
    }
    snapshot(path, agent, limit, max_bytes)
}

/// 從驗證過的游標接著讀;讀的當下檔案被換掉就改回快照。
fn resume(
    path: &Path,
    agent: AgentKind,
    limit: usize,
    max_bytes: Option<u64>,
    offset: u64,
    head: Vec<u8>,
    anchor: Vec<u8>,
) -> Result<(ConversationPage, StreamState), TranscriptFailure> {
    let mut facts = ConversationFacts::default();
    let earlier = lookback(path, agent, offset, &mut facts);
    let mut stream = StreamState::new(path, offset, head, anchor, facts, with_context(path, agent, &earlier));
    match advance(path, agent, &mut stream) {
        Advance::Page(page) => Ok((page, stream)),
        Advance::Idle => {
            let page = ConversationPage {
                suggestion: None,
                reset: false,
                messages: Vec::new(),
                cursor: Some(stream.live_cursor()?),
                older_cursor: None,
                metadata: stream.changed_metadata(),
                progress: stream.changed_progress(),
            };
            Ok((page, stream))
        }
        Advance::Restart => snapshot(path, agent, limit, max_bytes),
        Advance::Failed(failure) => Err(failure),
    }
}

/// 往前一頁;游標對不上時回最新快照(reset)。
pub(crate) fn older(path: &Path, agent: AgentKind, cursor: &str, limit: usize, max_bytes: Option<u64>) -> Result<ConversationPage, TranscriptFailure> {
    let Some((offset, _)) = decode_cursor(cursor).filter(|(offset, expected)| *offset > 0 && validated_cursor(path, *offset, expected).is_some()) else {
        // 這一頁不接著追蹤,被扣住的 prompt 沒有人會補送,所以不扣。
        return snapshot_with(path, agent, limit, max_bytes, false).map(|(page, _)| page);
    };
    let branch = cursor_branch(cursor);
    let window = read_window(path, agent, offset, limit, snapshot_max_bytes(max_bytes), branch.as_ref(), false)?;
    Ok(ConversationPage {
        suggestion: None,
        reset: false,
        messages: window.messages,
        cursor: None,
        older_cursor: older_cursor_of(path, window.boundary, offset, window.older_anchor.as_ref())?,
        metadata: None,
        progress: None,
    })
}

// MARK: - 追蹤

#[allow(clippy::large_enum_variant)]
pub(crate) enum Advance {
    Idle,
    Page(ConversationPage),
    /// 紀錄變小或被換掉(游標失效),或 Claude 的目前分支換了(rewind):重送快照。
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
            let lines = record_lines(&chunk.records);
            let feed = stream.transcript.feed(Span::Append, &lines);
            if feed.restart {
                // 新行接回較早的行(rewind、編輯 prompt、重新生成):目前的鏈換了，重送快照。
                return Advance::Restart;
            }
            fold_facts(&mut stream.facts, agent, &chunk.records);
            let messages = message_texts(&feed.messages, &LineSources::contiguous(path, chunk.start, &chunk.records));
            stream.cursor = chunk.end;
            stream.sent = match feed.resume {
                Resume::End => chunk.end,
                Resume::Line(line) => chunk.start + chunk.records[..line].iter().map(|record| record.length + 1).sum::<u64>(),
                Resume::Unmoved => stream.sent,
            };
            let head_length = HEAD_BYTES.min(stream.cursor);
            if (stream.head.len() as u64) < head_length {
                match transcript::head(path, head_length) {
                    Ok(head) => stream.head = head,
                    Err(failure) => return Advance::Failed(failure),
                }
            }
            let cursor = match stream.live_cursor() {
                Ok(cursor) => cursor,
                Err(failure) => return Advance::Failed(failure),
            };
            Advance::Page(ConversationPage {
                suggestion: None,
                reset: false,
                messages,
                cursor: Some(cursor),
                older_cursor: None,
                metadata: stream.changed_metadata(),
                progress: stream.changed_progress(),
            })
        }
        Ok(Tail::Shrank { .. } | Tail::Replaced { .. }) => Advance::Restart,
        Err(failure) => Advance::Failed(failure),
    }
}

/// 還在等圖片註記的 prompt 等不到了:放出去,已送出的游標也推到讀到的位置。
pub(crate) fn settle(path: &Path, stream: &mut StreamState) -> Result<Option<ConversationPage>, TranscriptFailure> {
    let released = stream.transcript.settle();
    if released.is_empty() {
        return Ok(None);
    }
    stream.sent = stream.cursor;
    Ok(Some(ConversationPage {
        suggestion: None,
        reset: false,
        messages: message_texts(&released, &LineSources::contiguous(path, 0, &[])),
        cursor: Some(stream.live_cursor()?),
        older_cursor: None,
        metadata: stream.changed_metadata(),
        progress: stream.changed_progress(),
    }))
}

fn is_silent(page: &ConversationPage) -> bool {
    page.messages.is_empty() && page.metadata.is_none() && page.progress.is_none()
}

/// 把一段對話的後續變化推給 app,直到結束;來源沒說原因就停了當成讀不到。
pub(crate) async fn forward_updates(stream_id: String, mut updates: BoxStream<'static, ConversationChange>, queue: SubscriptionQueue) {
    loop {
        let (page, ended) = match updates.next().await {
            Some(ConversationChange::Page(page)) => (*page, None),
            Some(ConversationChange::Ended(reason)) => (ended_page(), Some(reason)),
            None => (ended_page(), Some(TranscriptStreamEnd::Unreadable)),
        };
        let update = ServerMessage::ConversationUpdate(ConversationUpdate {
            stream_id: stream_id.clone(),
            page,
            ended,
        });
        queue.send(&update).await;
        if ended.is_some() {
            return;
        }
    }
}

fn ended_page() -> ConversationPage {
    ConversationPage {
        suggestion: None,
        reset: false,
        messages: Vec::new(),
        cursor: None,
        older_cursor: None,
        metadata: None,
        progress: None,
    }
}

/// 追蹤一段對話(跟讀核心 `follow::run` 的讀取端):有新內容就推送增量;紀錄被換掉時重送快照;不見或讀不到時推送結束原因後停止。
pub(crate) struct ConversationSource {
    path: PathBuf,
    agent: AgentKind,
    stream: StreamState,
    limit: usize,
    max_bytes: Option<u64>,
    /// 帶圖的 prompt 在等註記時,已經 Idle 過一次(寬限):再 Idle 就放出它(#241)。
    grace: bool,
}

impl ConversationSource {
    pub(crate) fn new(path: PathBuf, agent: AgentKind, stream: StreamState, limit: usize, max_bytes: Option<u64>) -> Self {
        ConversationSource {
            path,
            agent,
            stream,
            limit,
            max_bytes,
            grace: false,
        }
    }

    fn ended(&self, failure: &TranscriptFailure) -> Check<ConversationChange> {
        Check::Finished(ConversationChange::Ended(follow::end_reason(failure)))
    }
}

impl follow::Source for ConversationSource {
    type Message = ConversationChange;

    fn check(&mut self) -> Check<ConversationChange> {
        let advanced = advance(&self.path, self.agent, &mut self.stream);
        if !matches!(advanced, Advance::Idle) {
            self.grace = false;
        }
        match advanced {
            Advance::Idle if self.stream.transcript.has_held() => {
                if !std::mem::replace(&mut self.grace, true) {
                    return Check::Quiet { caught_up: true };
                }
                self.grace = false;
                match settle(&self.path, &mut self.stream) {
                    Ok(Some(page)) => Check::Push {
                        message: ConversationChange::Page(Box::new(page)),
                        caught_up: true,
                    },
                    Ok(None) => Check::Quiet { caught_up: true },
                    Err(failure) => self.ended(&failure),
                }
            }
            Advance::Idle => Check::Quiet { caught_up: true },
            Advance::Page(page) if is_silent(&page) => Check::Quiet { caught_up: false },
            Advance::Page(page) => Check::Push {
                message: ConversationChange::Page(Box::new(page)),
                caught_up: false,
            },
            Advance::Restart => match snapshot(&self.path, self.agent, self.limit, self.max_bytes) {
                Ok((page, restarted)) => {
                    self.stream = restarted;
                    Check::Push {
                        message: ConversationChange::Page(Box::new(page)),
                        caught_up: true,
                    }
                }
                Err(failure) => self.ended(&failure),
            },
            Advance::Failed(failure) => self.ended(&failure),
        }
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
            may_contain_secret: None,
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
        may_contain_secret: last.as_ref().map(|last| crate::push_preview::may_contain_secret(&last.text)),
        progress: facts.preview_progress(),
    })
}

/// 列表預覽只帶內容;什麼都不剩就沒有進度。
fn without_todos_known(progress: ConversationProgress) -> Option<ConversationProgress> {
    unless_empty(ConversationProgress { todos_known: None, ..progress })
}

fn unless_empty(progress: ConversationProgress) -> Option<ConversationProgress> {
    let is_empty = progress.context.is_none() && progress.todos.is_none() && progress.permission_mode.is_none() && progress.observed_permission_modes.is_none();
    (!is_empty).then_some(progress)
}

/// 沒有對話紀錄檔的對話:由最新一頁算預覽,`version` 是預覽內容的雜湊。
pub(crate) fn preview_of_page(page: &ConversationPage, key: String, known_version: Option<&str>) -> ConversationPreview {
    let messages: Vec<TranscriptMessage> = page.messages.iter().filter_map(|message| spoken_message(message)).collect();
    let last = preview_of(&messages);
    let mut preview = ConversationPreview {
        key,
        change: TranscriptPreviewChange::Whole,
        version: String::new(),
        text: last.as_ref().map(|last| last.text.clone()),
        date: last.as_ref().and_then(|last| last.date.clone()),
        is_from_user: last.as_ref().map(|last| last.is_from_user),
        may_contain_secret: last.as_ref().map(|last| crate::push_preview::may_contain_secret(&last.text)),
        progress: page.progress.clone().and_then(without_todos_known),
    };
    let content = serde_json::to_vec(&(&preview.text, &preview.date, preview.is_from_user, &preview.progress)).expect("預覽可序列化");
    preview.version = hex(&Sha256::digest(content)[..FINGERPRINT_BYTES]);
    if known_version == Some(preview.version.as_str()) {
        return ConversationPreview {
            change: TranscriptPreviewChange::Unchanged,
            text: None,
            date: None,
            is_from_user: None,
            may_contain_secret: None,
            progress: None,
            ..preview
        };
    }
    preview
}

/// 主 Agent 最後表示沒有要說的話;前一輪的回覆不是這一次的。
pub(crate) fn ends_quietly(page: &ConversationPage) -> bool {
    let newest_first = page.messages.iter().rev().filter_map(|message| serde_json::from_str::<Value>(message).ok());
    let mut replies = newest_first.filter(|message| message["role"] == "assistant" && message["isSidechain"] != true);
    replies.next().is_some_and(|reply| reply["parts"][0]["type"] == "quiet")
}

/// 訊息 JSON 文字裡預覽用得到的部分。
fn spoken_message(message: &str) -> Option<TranscriptMessage> {
    let message: Value = serde_json::from_str(message).ok()?;
    let role = match message["role"].as_str()? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => Role::System,
    };
    let parts = message["parts"].as_array()?.iter().filter_map(|part| match part["type"].as_str()? {
        "text" => Some(TranscriptPart::Text {
            text: part["text"].as_str()?.to_owned(),
        }),
        "shellInput" => Some(TranscriptPart::ShellInput {
            command: part["command"].as_str()?.to_owned(),
        }),
        _ => None,
    });
    Some(TranscriptMessage {
        id: message["id"].as_str().unwrap_or_default().to_owned(),
        role,
        date: message["date"].as_str().map(str::to_owned),
        is_sidechain: message["isSidechain"].as_bool().unwrap_or_default(),
        parts: parts.collect(),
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

pub(crate) fn plain_text(text: &str) -> String {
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
    let messages = lines
        .records
        .map(|records| message_texts(&parse_records_full(agent, &records), &LineSources::at(parent, &records, &lines.offsets)));
    Ok(SubagentRead {
        subagent_path,
        checksum: lines.checksum,
        messages,
    })
}

pub(crate) fn parse_time(text: &str) -> Option<SystemTime> {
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

#[cfg(test)]
mod tests;

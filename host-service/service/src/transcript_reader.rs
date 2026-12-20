//! 對話紀錄的讀取端(Claude 的分支與圖片註記併回,raychiutw/purrdr.host#201、#213):
//! 把原本散在各處的跨行狀態收進 [`Transcript`],呼叫端只管餵行、取訊息。
//!
//! - 分支(`claude_branch`):快照只留目前的鏈;增量時新行接不上鏈尾就是 rewind,回報 `restart`。
//! - 圖片來源註記:App 上傳的圖,Claude Code 寫成兩筆(human prompt,以及緊接著的 `isMeta`
//!   `[Image: source: <路徑>]` 紀錄,`promptId` 相同,沒有就以 `parentUuid` 串回 prompt),
//!   這裡把路徑併回 prompt(放在圖片片段之前,與舊格式「註記與圖片同一筆」的順序一致)。
//!
//! 純 in-process、不碰檔案;檔案讀取、游標與失敗分類留在 `conversation.rs`／`transcript.rs`。其他 Agent 沒有這兩種跨行狀態，逐行解析。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde_json::Value;

use crate::agent_kind::AgentKind;
use crate::claude_branch::{self, Anchor, BranchTracker};
use crate::claude_delegation::{self, DelegationTool};
use crate::claude_transcript::{self, Role, TranscriptMessage, TranscriptPart, with_full_tool_results};
use crate::codex_transcript;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::question_result;
use crate::transcript_json::string;

/// 工具結果摘錄的方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Excerpt {
    /// 只留前 `TOOL_RESULT_LIMIT` 字(共用案例的行為)。
    #[default]
    Truncated,
    /// 不截斷(對話通道取全文與分頁讀取用,raychiutw/purrdr.host#200)。
    Full,
}

type LookupFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// 依工具呼叫 id 回頭查工具名(呼叫在這批行之前、不在手上時用)。
#[derive(Clone)]
pub(crate) struct CallLookup(Arc<LookupFn>);

impl std::fmt::Debug for CallLookup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CallLookup")
    }
}

impl CallLookup {
    pub(crate) fn new(lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        CallLookup(Arc::new(lookup))
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    pub excerpt: Excerpt,
    /// 找不到這批行裡的呼叫時,回頭查整份對話紀錄(呼叫 id → 工具名)。
    pub call_lookup: Option<CallLookup>,
    /// 往前翻的視窗帶上一頁算出的接點,以它當目前的鏈的尾端(`Span::Window` 用)。
    pub anchor: Option<Anchor>,
}

impl Options {
    pub(crate) fn full() -> Self {
        Options {
            excerpt: Excerpt::Full,
            call_lookup: None,
            anchor: None,
        }
    }

    pub(crate) fn with_call_lookup(mut self, lookup: CallLookup) -> Self {
        self.call_lookup = Some(lookup);
        self
    }

    pub(crate) fn anchored(mut self, anchor: Option<&Anchor>) -> Self {
        self.anchor = anchor.cloned();
        self
    }
}

/// 餵進來的這批行在檔案裡的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    /// 視窗之前的前文:不產生訊息,只用來建立分支追蹤。
    Context,
    /// 一整批快照(或往前翻的一頁):整批一起判斷分支。
    Window,
    /// 接在目前位置之後新增的行。
    Append,
}

/// 一次 [`Transcript::feed`] 的結果。
#[derive(Debug, Default)]
pub(crate) struct Feed {
    /// (行序號, 訊息);行序號是這批行裡的序號。
    pub messages: Vec<(usize, TranscriptMessage)>,
    /// 新行接回較早的行(rewind、編輯 prompt、重新生成):目前的鏈換了,呼叫端要重送快照。
    pub restart: bool,
    /// 呼叫端「已送出」的位置要停在哪(`Span::Append` 才有意義)。
    pub resume: Resume,
}

/// 被扣住的 prompt 還沒送出,已送出的游標不能越過它。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Resume {
    /// 沒有東西被扣住:游標可以到這批行的結尾。
    #[default]
    End,
    /// 這批行裡第 N 行(被扣住的 prompt)是下次要重讀的起點。
    Line(usize),
    /// 被扣住的 prompt 在更早的批次:已送出的游標不動。
    Unmoved,
}

pub(crate) struct Transcript {
    agent: AgentKind,
    options: Options,
    /// 視窗之前的前文與視窗本身的行(只有 Claude 留):第一次 `Append` 時用來建立 `tracker`,往前翻的接點也要用。
    context: Vec<String>,
    window: Vec<String>,
    tracker: Option<BranchTracker>,
    /// 還在等來源註記的 prompt。
    open: Option<OpenImagePrompt>,
    /// 帶圖的 prompt 先扣住(`Span::Window` 與 `Span::Append`):註記、下一則訊息或 `settle` 到了才放出(#241)。
    held: Option<Held>,
    /// 已看過的工具呼叫:id → 工具名(找不到呼叫的記成空字串)。只有 AskUserQuestion 的結果才判讀成提問答案。
    calls: HashMap<String, String>,
    /// Codex 非同步提問呼叫的題目與選項:call id → [(題目, 選項)](#395)。
    codex_questions: HashMap<String, Vec<(String, Vec<String>)>>,
    /// `codex_questions` 的加入順序(最舊的在前,滿了先淘汰)。
    codex_question_order: VecDeque<String>,
}

/// 被扣住的 prompt。
struct Held {
    /// 在最近一次餵的批次裡的行序號;`None` 是更早的批次。
    line: Option<usize>,
    message: TranscriptMessage,
}

impl Transcript {
    pub(crate) fn new(agent: AgentKind, options: Options) -> Self {
        Transcript {
            agent,
            options,
            context: Vec::new(),
            window: Vec::new(),
            tracker: None,
            open: None,
            held: None,
            calls: HashMap::new(),
            codex_questions: HashMap::new(),
            codex_question_order: VecDeque::new(),
        }
    }

    /// 有 prompt 被扣住,還在等它的來源註記。
    pub(crate) fn has_held(&self) -> bool {
        self.held.is_some()
    }

    pub(crate) fn feed(&mut self, span: Span, lines: &[&str]) -> Feed {
        match self.options.excerpt {
            Excerpt::Full => with_full_tool_results(|| self.feed_lines(span, lines)),
            Excerpt::Truncated => self.feed_lines(span, lines),
        }
    }

    /// 往前翻的接點:這個視窗從第 `from_index` 行起,目前的鏈接到更早的哪裡(只有 Claude 有分支)。
    pub(crate) fn older_anchor(&self, from_index: usize) -> Option<Anchor> {
        if self.agent != AgentKind::Claude {
            return None;
        }
        let lines: Vec<&str> = self.window.iter().map(String::as_str).collect();
        claude_branch::older_anchor(&lines, self.options.anchor.as_ref(), from_index)
    }

    fn resume(&self) -> Resume {
        match &self.held {
            None => Resume::End,
            Some(Held { line: Some(line), .. }) => Resume::Line(*line),
            Some(Held { line: None, .. }) => Resume::Unmoved,
        }
    }

    /// 整批當完整內容解析(沒有後續增量):尾端還在等註記的 prompt 也放出來。
    pub(crate) fn feed_complete(&mut self, lines: &[&str]) -> Vec<(usize, TranscriptMessage)> {
        let mut messages = self.feed(Span::Window, lines).messages;
        messages.extend(self.settle());
        messages
    }

    /// 放出還在等註記的 prompt(不再等了):呼叫端讀不到新行、確定註記不會來時呼叫。
    pub(crate) fn settle(&mut self) -> Vec<(usize, TranscriptMessage)> {
        let mut released = Vec::new();
        self.release_held(&mut released);
        self.open = None;
        released
    }

    /// 把被扣住的 prompt 放進 `out`(註記之後不再補,除非同一批裡它還在 `out` 中)。
    fn release_held(&mut self, out: &mut Vec<(usize, TranscriptMessage)>) {
        if let Some(held) = self.held.take() {
            if let Some(open) = self.open.as_mut() {
                open.position = Some(out.len());
            }
            out.push((held.line.unwrap_or(0), held.message));
        }
    }

    fn feed_lines(&mut self, span: Span, lines: &[&str]) -> Feed {
        if self.agent != AgentKind::Claude {
            return match span {
                Span::Context => Feed::default(),
                Span::Window | Span::Append => {
                    let mut messages = Vec::new();
                    for (index, line) in lines.iter().enumerate() {
                        let mut produced = self.agent.messages(line);
                        if self.agent == AgentKind::Codex {
                            self.annotate_codex_questions(line, &mut produced);
                        }
                        messages.extend(produced.into_iter().map(|message| (index, message)));
                    }
                    Feed {
                        messages,
                        restart: false,
                        resume: Resume::End,
                    }
                }
            };
        }
        match span {
            Span::Context => {
                self.context.extend(lines.iter().map(|line| (*line).to_owned()));
                Feed::default()
            }
            Span::Window => {
                self.window = lines.iter().map(|line| (*line).to_owned()).collect();
                let mask = claude_branch::current_branch_mask_from(lines, self.options.anchor.as_ref());
                // 帶圖的 prompt 在視窗尾端時一樣扣住:註記可能還沒寫進檔案(#388)。
                let messages = self.merge(lines, &mask, true);
                Feed {
                    messages,
                    restart: false,
                    resume: self.resume(),
                }
            }
            Span::Append => {
                let tracker = self.tracker.get_or_insert_with(|| {
                    let all: Vec<&str> = self.context.iter().chain(&self.window).map(String::as_str).collect();
                    BranchTracker::seeded(&all)
                });
                self.context = Vec::new();
                self.window = Vec::new();
                if lines.iter().any(|line| !tracker.extend(line)) {
                    return Feed {
                        messages: Vec::new(),
                        restart: true,
                        resume: Resume::End,
                    };
                }
                let mask = claude_branch::current_branch_mask(lines);
                let messages = self.merge(lines, &mask, true);
                Feed {
                    messages,
                    restart: false,
                    resume: self.resume(),
                }
            }
        }
    }
}

impl Transcript {
    /// 記下工具呼叫的名稱;AskUserQuestion 的工具結果補上 `outcome` 與 `answers`(`question_result`)。
    /// 呼叫不在這批行裡(快照從結果開始、往前翻頁、增量)時回頭查整份對話紀錄。其他工具的結果一律不碰。
    fn annotate_questions(&mut self, line: &str, produced: &mut [TranscriptMessage]) {
        const LIMIT: usize = 2048;
        let mut parsed: Option<Option<Value>> = None;
        for message in produced.iter_mut() {
            for part in &mut message.parts {
                match part {
                    TranscriptPart::ToolCall { id: Some(id), name, .. } => {
                        if self.calls.len() >= LIMIT {
                            self.calls.clear();
                        }
                        self.calls.insert(id.clone(), name.clone());
                    }
                    // Agent／Task／Workflow 的呼叫被解析成 Delegation 片段,不是 ToolCall;工具名以種類記(讓結果對得上)。
                    TranscriptPart::Delegation(call) => {
                        if let Some(id) = &call.call_id {
                            if self.calls.len() >= LIMIT {
                                self.calls.clear();
                            }
                            let tool = match call.kind {
                                crate::claude_transcript::DelegationKind::Subagent => DelegationTool::Agent,
                                crate::claude_transcript::DelegationKind::Workflow => DelegationTool::Workflow,
                            };
                            self.calls.insert(id.clone(), tool.name().to_owned());
                        }
                    }
                    TranscriptPart::ToolResult {
                        call_id: Some(call_id),
                        text,
                        is_error,
                        answers,
                        outcome,
                        delegation,
                    } => {
                        let tool = match self.calls.get(call_id.as_str()) {
                            Some(tool) => tool.clone(),
                            // 呼叫不在手上:回頭查整份紀錄(查過的記在呼叫表,找不到也記)。
                            None => {
                                let found = self.call_lookup().and_then(|lookup| lookup(call_id)).unwrap_or_default();
                                if self.calls.len() >= LIMIT {
                                    self.calls.clear();
                                }
                                self.calls.insert(call_id.clone(), found.clone());
                                found
                            }
                        };
                        let is_question = tool == question_result::TOOL_NAME;
                        let delegation_tool = DelegationTool::from_name(&tool);
                        if !is_question && delegation_tool.is_none() {
                            continue;
                        }
                        let value = parsed.get_or_insert_with(|| serde_json::from_str::<Value>(line).ok());
                        let (full, structured, version) = match value {
                            Some(value) => (
                                tool_result_block_text(value, call_id).unwrap_or_else(|| text.clone()),
                                value.get("toolUseResult"),
                                value.get("version").and_then(Value::as_str),
                            ),
                            None => (text.clone(), None, None),
                        };
                        if let Some(delegation_tool) = delegation_tool {
                            *delegation = Some(claude_delegation::interpret(delegation_tool, &full, version));
                            continue;
                        }
                        let mut classified = question_result::classify(&full, structured, version);
                        if classified.outcome.is_none() {
                            classified.outcome = Some(question_result::classify_known_call(&full, *is_error, version));
                        }
                        *answers = classified.answers;
                        *outcome = classified.outcome;
                    }
                    _ => {}
                }
            }
        }
    }

    /// Codex 非同步提問(#395),每一行依序做三件事:記下提問呼叫的題目與選項、濾掉提問呼叫的 accepted、把自行輸入標成 `custom`。
    fn annotate_codex_questions(&mut self, line: &str, produced: &mut Vec<TranscriptMessage>) {
        if self.record_codex_question_call(line) {
            return;
        }
        self.drop_async_question_acks(produced);
        self.mark_custom_answers(produced);
    }

    /// 這一行是 `request_user_input_async` 的呼叫就記下它的題目與選項(最多 512 個,滿了淘汰最舊的並記診斷),回 `true`。
    fn record_codex_question_call(&mut self, line: &str) -> bool {
        const LIMIT: usize = 512;
        if !(line.contains(codex_transcript::ASYNC_QUESTION_TOOL) && line.contains("\"function_call\"")) {
            return false;
        }
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let Some(payload) = object.get("payload").and_then(Value::as_object) else {
            return false;
        };
        let (Some(codex_transcript::ASYNC_QUESTION_TOOL), Some(call_id)) = (string(payload, "name"), string(payload, "call_id")) else {
            return false;
        };
        let arguments = match payload.get("arguments") {
            Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
            other => other.cloned(),
        };
        let questions: Vec<(String, Vec<String>)> = arguments
            .as_ref()
            .and_then(|value| value.get("questions"))
            .and_then(Value::as_array)
            .map(|questions| {
                questions
                    .iter()
                    .filter_map(|question| {
                        let title = question.get("title").and_then(Value::as_str)?;
                        let options = question
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|options| options.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                            .unwrap_or_default();
                        Some((title.to_owned(), options))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if self.codex_questions.insert(call_id.to_owned(), questions).is_none() {
            self.codex_question_order.push_back(call_id.to_owned());
        }
        while self.codex_questions.len() > LIMIT {
            if let Some(oldest) = self.codex_question_order.pop_front() {
                self.codex_questions.remove(&oldest);
                note_unknown(Interpretation::CodexQuestionOptionsEvicted, None);
            }
        }
        true
    }

    /// 提問呼叫的結果還沒帶答案的(立即回的 accepted)一律不送:呼叫在答案回來前維持進行中。
    /// 呼叫名稱查不到時,輸出恰好是 accepted 的已在 `codex_transcript` 就丟掉,所以降級時「一個呼叫一個結果」仍成立。
    fn drop_async_question_acks(&mut self, produced: &mut Vec<TranscriptMessage>) {
        for message in produced.iter_mut() {
            let mut kept = Vec::with_capacity(message.parts.len());
            for part in std::mem::take(&mut message.parts) {
                let is_ack = match &part {
                    TranscriptPart::ToolResult {
                        call_id: Some(call_id),
                        answers: None,
                        outcome: None,
                        ..
                    } => self.is_async_question_call(call_id),
                    _ => false,
                };
                if !is_ack {
                    kept.push(part);
                }
            }
            message.parts = kept;
        }
        produced.retain(|message| !message.parts.is_empty());
    }

    /// 答案不是該題任何選項時是自行輸入(`custom`)。看不到呼叫(視窗從回覆開始、Span::Context 不餵、選項被淘汰)時維持「所選」。
    fn mark_custom_answers(&self, produced: &mut [TranscriptMessage]) {
        for message in produced.iter_mut() {
            for part in &mut message.parts {
                let TranscriptPart::ToolResult {
                    call_id: Some(call_id),
                    answers: Some(answers),
                    outcome: Some(question_result::QuestionOutcome::Answered),
                    ..
                } = part
                else {
                    continue;
                };
                let Some(questions) = self.codex_questions.get(call_id.as_str()) else {
                    continue;
                };
                for answer in answers.iter_mut() {
                    let Some((_, options)) = questions.iter().find(|(title, _)| *title == answer.question) else {
                        continue;
                    };
                    if let [chosen] = answer.selected.as_slice()
                        && !options.contains(chosen)
                    {
                        answer.custom = answer.selected.pop();
                    }
                }
            }
        }
    }

    fn is_async_question_call(&mut self, call_id: &str) -> bool {
        if self.codex_questions.contains_key(call_id) {
            return true;
        }
        let name = match self.calls.get(call_id) {
            Some(name) => name.clone(),
            None => {
                let found = self.call_lookup().and_then(|lookup| lookup(call_id)).unwrap_or_default();
                if self.calls.len() >= 2048 {
                    self.calls.clear();
                }
                self.calls.insert(call_id.to_owned(), found.clone());
                found
            }
        };
        name == codex_transcript::ASYNC_QUESTION_TOOL
    }

    fn call_lookup(&self) -> Option<&Arc<LookupFn>> {
        self.options.call_lookup.as_ref().map(|lookup| &lookup.0)
    }

    /// 逐行解析並把圖片來源註記併回 prompt;`mask` 為 false 的行(舊分支)略過。
    /// `hold` 為真時帶圖的 prompt 先扣住,等註記或下一則訊息(見 `held`)。
    fn merge(&mut self, lines: &[&str], mask: &[bool], hold: bool) -> Vec<(usize, TranscriptMessage)> {
        let mut parsed: Vec<(usize, TranscriptMessage)> = Vec::new();
        match self.held.as_mut() {
            Some(held) => held.line = None,
            // 已經放出的 prompt 在更早的批次裡,補不上註記了。
            None => self.open = None,
        }
        for (index, line) in lines.iter().enumerate() {
            if !mask[index] {
                continue;
            }
            if line.contains("[Image: source: ")
                && let Some(note) = image_source_note(line)
            {
                if let Some(prompt) = self.open.as_mut()
                    && prompt.accepts(&note)
                {
                    prompt.absorbed_uuids.push(note.uuid);
                    match prompt.position {
                        Some(position) => splice_note(&mut parsed[position].1, note.paths),
                        None => {
                            if let Some(held) = self.held.as_mut() {
                                splice_note(&mut held.message, note.paths);
                            }
                            self.release_held(&mut parsed);
                        }
                    }
                }
                continue;
            }
            let produced = claude_transcript::messages(line);
            if !produced.is_empty() || line.contains("\"image\"") {
                self.release_held(&mut parsed);
            }
            let mut produced = produced;
            self.annotate_questions(line, &mut produced);
            if line.contains("\"image\"") {
                self.open = None;
                if let Some(message) = produced.first()
                    && message.role == Role::User
                    && message.parts.iter().any(|part| matches!(part, TranscriptPart::Images { .. }))
                    && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line)
                    && object.get("isMeta") != Some(&Value::Bool(true))
                {
                    let prompt_id = string(&object, "promptId").map(str::to_owned);
                    let absorbed_uuids = vec![message.id.clone()];
                    if hold {
                        self.open = Some(OpenImagePrompt {
                            position: None,
                            prompt_id,
                            absorbed_uuids,
                        });
                        self.held = Some(Held {
                            line: Some(index),
                            message: produced.remove(0),
                        });
                        continue;
                    }
                    self.open = Some(OpenImagePrompt {
                        position: Some(parsed.len()),
                        prompt_id,
                        absorbed_uuids,
                    });
                }
            }
            parsed.extend(produced.into_iter().map(|message| (index, message)));
        }
        parsed
    }
}

/// 把來源註記的路徑放進 prompt(圖片片段之前)。
fn splice_note(message: &mut TranscriptMessage, paths: Vec<String>) {
    let at = message
        .parts
        .iter()
        .position(|part| matches!(part, TranscriptPart::Images { .. }))
        .unwrap_or(message.parts.len());
    let notes = paths.into_iter().map(|path| TranscriptPart::Text {
        text: format!("[Image: source: {path}]"),
    });
    message.parts.splice(at..at, notes);
}

/// 還在等來源註記的 prompt。
struct OpenImagePrompt {
    /// 同一批已放出的訊息裡的位置(之後的註記補在這裡);`None` 是還被扣住。
    position: Option<usize>,
    prompt_id: Option<String>,
    /// prompt 自己與已併入的註記的 uuid(沒有 promptId 時,下一筆註記以 parentUuid 接在其中之一後面)。
    absorbed_uuids: Vec<String>,
}

impl OpenImagePrompt {
    fn accepts(&self, note: &ImageSourceNote) -> bool {
        match (&self.prompt_id, &note.prompt_id) {
            (Some(own), Some(theirs)) => own == theirs,
            (_, None) => note.parent_uuid.as_ref().is_some_and(|parent| self.absorbed_uuids.contains(parent)),
            (None, Some(_)) => false,
        }
    }
}

/// `isMeta` 的 `[Image: source: <路徑>]` 紀錄。
struct ImageSourceNote {
    uuid: String,
    prompt_id: Option<String>,
    parent_uuid: Option<String>,
    paths: Vec<String>,
}

fn image_source_note(line: &str) -> Option<ImageSourceNote> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    if string(&object, "type") != Some("user") || object.get("isMeta") != Some(&Value::Bool(true)) || object.contains_key("sourceToolUseID") {
        return None;
    }
    let texts = claude_transcript::texts(&object);
    let paths: Vec<String> = texts.iter().map_while(|text| claude_transcript::image_source(text)).collect();
    if paths.is_empty() || paths.len() != texts.len() {
        return None;
    }
    Some(ImageSourceNote {
        uuid: string(&object, "uuid").unwrap_or_default().to_owned(),
        prompt_id: string(&object, "promptId").filter(|id| !id.is_empty()).map(str::to_owned),
        parent_uuid: string(&object, "parentUuid").map(str::to_owned),
        paths,
    })
}

#[cfg(test)]
mod tests;

/// 這一行裡指定呼叫 id 的 tool_result 區塊的完整文字(不截斷)。
fn tool_result_block_text(line: &Value, call_id: &str) -> Option<String> {
    let content = line.get("message")?.get("content")?.as_array()?;
    content
        .iter()
        .find(|block| block.get("type").and_then(Value::as_str) == Some("tool_result") && block.get("tool_use_id").and_then(Value::as_str) == Some(call_id))
        .map(|block| claude_transcript::tool_result_text(block.get("content")))
}

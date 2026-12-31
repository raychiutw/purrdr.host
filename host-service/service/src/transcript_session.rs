//! 一條 app 連線上的對話紀錄操作(#59):記住這條連線定位過的路徑，讀取只接受這些路徑與其 subagent 對話紀錄。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::task::JoinHandle;

use crate::agent_kind::AgentKind;
use crate::agent_sessions::ConnectionSessions;
use crate::agent_source::{ReadAt, ReadRequest};
use crate::codex_live::{self, CodexLiveOptions};
use crate::connection::error;
use crate::conversation::{self, SubagentRead};
use crate::follow::{self, Check};
use crate::herdr_source;
use crate::http::blocking;
use crate::open_work::WorkflowStanding;
use crate::protocol::{
    ConversationAway, ConversationAwayResult, ConversationClose, ConversationCloseResult, ConversationOlder, ConversationOlderResult, ConversationOpen,
    ConversationOpenResult, ConversationPreviews, ConversationPreviewsResult, ConversationRunningOutput, ConversationRunningOutputResult, ConversationSubagent,
    ConversationSubagentResult, ConversationToolOutput, ConversationToolOutputResult, ErrorCode, ServerMessage, TranscriptContext, TranscriptDelegation,
    TranscriptDelegationResult, TranscriptFollow, TranscriptFollowResult, TranscriptLocateResult, TranscriptPreview, TranscriptPreviewEntry,
    TranscriptPreviews, TranscriptPreviewsResult, TranscriptRecord, TranscriptStreamEnd, TranscriptSubagent, TranscriptSubagentResult, TranscriptUnfollow,
    TranscriptUnfollowResult, TranscriptUpdate, TranscriptWindow, TranscriptWindowResult, TranscriptWorkflow, TranscriptWorkflowKind, TranscriptWorkflowResult,
    TranscriptWorkflowRun, TranscriptWorkflowRunResult,
};
use crate::running_output::{self, OpenWorks};
use crate::source_conversations::{OpenConversation, SourceConversations, SourceStream};
use crate::subscription_queue::SubscriptionQueues;
use crate::tool_output::{self, Failure};
use crate::transcript::{self, AgentSessionInfo, LongLineScan, Record, Tail, TranscriptEnvironment, TranscriptFailure};
use crate::transcript_context::ContextDialect;
use crate::transcript_reads;
use crate::workflow_run;

/// 開始追蹤時往回找最後一則回覆的範圍。
const CONTEXT_LOOKBACK_LINES: usize = 200;
const CONTEXT_LOOKBACK_BYTES: u64 = 4 << 20;

/// 串流屬於哪一組訊息:`transcript.unfollow` 與 `conversation.close` 只能停自己種類的串流。
#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    Transcript,
    Conversation,
}

struct Stream {
    kind: StreamKind,
    tracking: Tracking,
}

enum Tracking {
    Task {
        task: JoinHandle<()>,
        /// 對話的即時層(`conversation.open` 帶 live;#206),跟著串流一起停。
        live: Option<JoinHandle<()>>,
    },
    Source(Arc<SourceStream>),
}

impl Stream {
    fn stop(&self) {
        match &self.tracking {
            Tracking::Task { task, live } => {
                task.abort();
                if let Some(live) = live {
                    live.abort();
                }
            }
            Tracking::Source(stream) => stream.close(),
        }
    }

    fn never_opened(&self) -> bool {
        matches!(&self.tracking, Tracking::Source(stream) if stream.failed())
    }
}

/// 對話在哪裡:herdr 的對話紀錄路徑,或其他來源的對話參照。
enum Address {
    Path(String),
    Conversation(String),
}

impl Address {
    fn of(path: Option<String>, conversation: Option<String>) -> Result<Address, &'static str> {
        match (path, conversation) {
            (Some(path), None) => Ok(Address::Path(path)),
            (None, Some(conversation)) => Ok(Address::Conversation(conversation)),
            _ => Err("exactly one of path and conversation is required"),
        }
    }
}

pub(crate) struct TranscriptSession {
    environment: TranscriptEnvironment,
    codex_live: CodexLiveOptions,
    /// 定位過的路徑與它的 Agent 種類。
    located: HashMap<String, Option<AgentKind>>,
    /// 追蹤中的串流;連線結束(drop)時全部停止。
    streams: HashMap<String, Stream>,
    /// 每條追蹤串流各自的待送佇列。
    subscription_queues: SubscriptionQueues,
    other_sources: SourceConversations,
    /// 讀過的 Claude Code 對話紀錄裡還沒做完的事。
    works: Arc<Mutex<OpenWorks>>,
}

impl Drop for TranscriptSession {
    fn drop(&mut self) {
        for stream in self.streams.values() {
            stream.stop();
        }
    }
}

impl TranscriptSession {
    pub fn new(
        environment: TranscriptEnvironment,
        codex_live: CodexLiveOptions,
        subscription_queues: SubscriptionQueues,
        sessions: ConnectionSessions,
    ) -> Self {
        TranscriptSession {
            environment,
            codex_live,
            located: HashMap::new(),
            streams: HashMap::new(),
            other_sources: SourceConversations::new(sessions, subscription_queues.clone()),
            subscription_queues,
            works: Arc::default(),
        }
    }

    /// 開始追蹤：回應帶游標之後已有的完整行，之後新增的行以 `transcript.update` 推送。
    pub async fn follow(&mut self, request: TranscriptFollow) -> ServerMessage {
        if !self.is_readable(&request.path) {
            return failure_message(request.request_id, TranscriptFailure::NotAllowed);
        }
        if self.streams.get(&request.stream_id).is_some_and(|stream| !stream.never_opened()) {
            return invalid(request.request_id, "stream_id is already in use");
        }
        let (Ok(from), Ok(limit)) = (u64::try_from(request.from), u64::try_from(request.limit)) else {
            return invalid(request.request_id, "from and limit must not be negative");
        };
        let dialect = self.located.get(&request.path).copied().flatten().and_then(AgentKind::context_dialect);
        let path = PathBuf::from(&request.path);
        let reading = path.clone();
        let tail = blocking(move || {
            let anchor = transcript::anchor(&reading, from)?;
            let mut scan = LongLineScan::default();
            let tail = transcript::tail(&reading, from, limit, &anchor, &mut scan)?;
            let context = dialect.and_then(|dialect| starting_context(dialect, &reading, from, &tail));
            Ok((tail, scan, context))
        })
        .await;
        let (tail, scan, context) = match tail {
            Ok(tail) => tail,
            Err(failure) => return failure_message(request.request_id, failure),
        };
        let update = StreamUpdate::from_tail(from, tail);
        if update.ended.is_none() {
            let source = TranscriptSource {
                path,
                cursor: update.cursor,
                anchor: update.anchor.clone(),
                scan,
                limit,
                dialect,
                stream_id: request.stream_id.clone(),
            };
            let task = tokio::spawn(follow::run(source, self.subscription_queues.open()));
            self.streams.insert(
                request.stream_id.clone(),
                Stream {
                    kind: StreamKind::Transcript,
                    tracking: Tracking::Task { task, live: None },
                },
            );
        }
        ServerMessage::TranscriptFollowResult(TranscriptFollowResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
            size: update.size as i64,
            start: from as i64,
            records: protocol_records(update.records),
            context,
            ended: update.ended,
        })
    }

    /// 停止追蹤(不認得的串流也回成功)。
    pub fn unfollow(&mut self, request: TranscriptUnfollow) -> ServerMessage {
        self.stop_stream(&request.stream_id, StreamKind::Transcript);
        ServerMessage::TranscriptUnfollowResult(TranscriptUnfollowResult {
            request_id: request.request_id,
        })
    }

    /// 停止這個種類的串流;別種的串流或不認得的 id 不動。
    fn stop_stream(&mut self, stream_id: &str, kind: StreamKind) {
        if self.streams.get(stream_id).is_some_and(|stream| stream.kind == kind)
            && let Some(stream) = self.streams.remove(stream_id)
        {
            stream.stop();
        }
    }

    /// 定位並取得大小;成功後這個路徑才可讀。
    pub async fn locate(&mut self, request_id: String, session: AgentSessionInfo, header: bool) -> ServerMessage {
        let environment = self.environment.clone();
        let agent = AgentKind::from_herdr(&session.agent);
        let located = blocking(move || {
            let path = transcript::locate(&environment, &session)?;
            let size = transcript::probe(&path)?;
            let header = if header { Some(transcript::header_lines(&path)?) } else { None };
            Ok::<_, TranscriptFailure>((path, size, header))
        })
        .await;
        match located {
            Ok((path, size, header)) => {
                let path = path.to_string_lossy().into_owned();
                self.located.insert(path.clone(), agent);
                ServerMessage::TranscriptLocateResult(TranscriptLocateResult {
                    request_id,
                    path,
                    size: size as i64,
                    header,
                })
            }
            Err(failure) => failure_message(request_id, failure),
        }
    }

    /// 這條連線定位過的對話紀錄(主機取檔以其中出現的路徑放行)。
    pub fn located_paths(&self) -> Vec<PathBuf> {
        self.located.keys().map(PathBuf::from).collect()
    }

    /// 讀視窗;路徑必須是這條連線可讀的(`is_readable`)。
    pub async fn window(&self, request: TranscriptWindow) -> ServerMessage {
        if !self.is_readable(&request.path) {
            return failure_message(request.request_id, TranscriptFailure::NotAllowed);
        }
        let (Ok(end), Ok(lines)) = (u64::try_from(request.end), usize::try_from(request.lines)) else {
            return invalid(request.request_id, "end and lines must not be negative");
        };
        if lines == 0 {
            return invalid(request.request_id, "lines must be positive");
        }
        let max_bytes = match request.max_bytes.map(u64::try_from) {
            None => None,
            Some(Ok(max_bytes)) if max_bytes > 0 => Some(max_bytes),
            Some(_) => return invalid(request.request_id, "max_bytes must be positive"),
        };
        let path = PathBuf::from(&request.path);
        match blocking(move || transcript::window(&path, end, lines, max_bytes)).await {
            Ok(chunk) => ServerMessage::TranscriptWindowResult(TranscriptWindowResult {
                request_id: request.request_id,
                start: chunk.start as i64,
                end: chunk.end as i64,
                records: protocol_records(chunk.records),
            }),
            Err(failure) => failure_message(request.request_id, failure),
        }
    }

    /// 這條連線可讀的對話紀錄：定位過的，或其 session 資料夾 `subagents/` 底下的 `.jsonl`(subagent、workflow agent)。
    pub fn is_readable(&self, path: &str) -> bool {
        self.located.contains_key(path) || self.located_parent(path).is_some()
    }

    /// 可讀的對話紀錄由哪種 Agent 寫的;subagent 對話紀錄跟定位過的主對話同種。
    pub fn readable_agent(&self, path: &str) -> Option<AgentKind> {
        match self.located.get(path) {
            Some(agent) => *agent,
            None => self.located_parent(path).and_then(|parent| self.located[parent]),
        }
    }

    /// `path` 在哪個定位過的對話紀錄的 `subagents/` 底下。
    fn located_parent(&self, path: &str) -> Option<&String> {
        let requested = Path::new(path);
        let lexically_safe = path.ends_with(".jsonl") && !requested.components().any(|component| component == Component::ParentDir);
        if !lexically_safe {
            return None;
        }
        self.located
            .keys()
            .find(|located| requested.starts_with(transcript_reads::subagents_folder(Path::new(located))))
    }

    /// 列表預覽;每個路徑都必須是這條連線可讀的。讀不到的不在結果裡。
    pub async fn previews(&self, request: TranscriptPreviews) -> ServerMessage {
        let Some(entries) = entries_with_paths(request.entries) else {
            return invalid(request.request_id, "path is required");
        };
        if entries.iter().any(|(path, _)| !self.is_readable(path)) {
            return failure_message(request.request_id, TranscriptFailure::NotAllowed);
        }
        let previews = blocking(move || {
            entries
                .into_iter()
                .filter_map(|(path, entry)| {
                    let preview = transcript_reads::preview(Path::new(&path), entry.known_version.as_deref()).ok()?;
                    Some(TranscriptPreview {
                        key: entry.key,
                        change: preview.change,
                        version: preview.version,
                        records: protocol_records(preview.records),
                    })
                })
                .collect()
        })
        .await;
        ServerMessage::TranscriptPreviewsResult(TranscriptPreviewsResult {
            request_id: request.request_id,
            previews,
        })
    }

    /// 找呼叫 id 啟動的 subagent 對話紀錄;路徑必須是這條連線可讀的。
    pub async fn subagent(&self, request: TranscriptSubagent) -> ServerMessage {
        if !self.is_readable(&request.path) {
            return failure_message(request.request_id, TranscriptFailure::NotAllowed);
        }
        if !transcript_reads::is_safe_delegation_id(&request.call_id) {
            return invalid(request.request_id, "call_id has unsafe characters");
        }
        let parent = PathBuf::from(&request.path);
        match blocking(move || transcript_reads::find_subagent(&parent, &request.call_id)).await {
            Ok(path) => ServerMessage::TranscriptSubagentResult(TranscriptSubagentResult {
                request_id: request.request_id,
                path: path.to_string_lossy().into_owned(),
            }),
            Err(failure) => failure_message(request.request_id, failure),
        }
    }

    /// 讀 workflow 進度;路徑必須是這條連線可讀的。
    pub async fn workflow(&self, request: TranscriptWorkflow) -> ServerMessage {
        match self
            .workflow_progress(&request.request_id, request.path, request.run_id, request.known_checksum)
            .await
        {
            Ok(progress) => ServerMessage::TranscriptWorkflowResult(TranscriptWorkflowResult {
                request_id: request.request_id,
                kind: progress.kind,
                checksum: progress.checksum,
                content: progress.content,
            }),
            Err(reply) => *reply,
        }
    }

    /// 讀 workflow 進度並解析;認不得的內容不猜,回原文。
    pub async fn workflow_run(&self, request: TranscriptWorkflowRun) -> ServerMessage {
        let (path, run_id) = (request.path.clone(), request.run_id.clone());
        match self
            .workflow_progress(&request.request_id, request.path, request.run_id, request.known_checksum)
            .await
        {
            Ok(progress) => {
                let can_stop = self.can_stop_workflow(&path, &run_id, progress.kind).await.then_some(true);
                let parsed = progress.content.as_deref().map(|content| workflow_run::parse(progress.kind, content));
                let (run, content) = match (parsed, progress.content) {
                    (Some(Some(run)), _) => {
                        let script = blocking(move || transcript_reads::workflow_script(Path::new(&path), &run_id)).await;
                        (Some(workflow_run::with_phase_position(run, script.as_deref())), None)
                    }
                    (Some(None), raw) => (None, raw),
                    (None, _) => (None, None),
                };
                ServerMessage::TranscriptWorkflowRunResult(TranscriptWorkflowRunResult {
                    request_id: request.request_id,
                    kind: progress.kind,
                    checksum: progress.checksum,
                    run,
                    content,
                    can_stop,
                })
            }
            Err(reply) => *reply,
        }
    }

    /// 結束之後才有 run 檔,所以只問還在寫 journal 的。
    async fn can_stop_workflow(&self, path: &str, run_id: &str, kind: TranscriptWorkflowKind) -> bool {
        let is_claude = self.located.get(path) == Some(&Some(AgentKind::Claude));
        if !is_claude || kind != TranscriptWorkflowKind::Journal {
            return false;
        }
        let (works, transcript, run_id) = (Arc::clone(&self.works), PathBuf::from(path), run_id.to_owned());
        blocking(move || {
            let mut works = works.lock().unwrap_or_else(PoisonError::into_inner);
            let standing = running_output::caught_up(&mut works, &transcript).map(|work| work.workflow(&run_id));
            matches!(standing, Ok(WorkflowStanding::Running { .. }))
        })
        .await
    }

    async fn workflow_progress(
        &self,
        request_id: &str,
        path: String,
        run_id: String,
        known_checksum: Option<String>,
    ) -> Result<transcript_reads::WorkflowProgress, Box<ServerMessage>> {
        if !self.is_readable(&path) {
            return Err(Box::new(failure_message(request_id.to_owned(), TranscriptFailure::NotAllowed)));
        }
        if !transcript_reads::is_safe_delegation_id(&run_id) {
            return Err(Box::new(invalid(request_id.to_owned(), "run_id has unsafe characters")));
        }
        let transcript = PathBuf::from(path);
        blocking(move || transcript_reads::workflow(&transcript, &run_id, known_checksum.as_deref()))
            .await
            .map_err(|failure| Box::new(failure_message(request_id.to_owned(), failure)))
    }

    /// 父對話紀錄中指名委派的行;路徑必須是這條連線可讀的。
    pub async fn delegation(&self, request: TranscriptDelegation) -> ServerMessage {
        if !self.is_readable(&request.path) {
            return failure_message(request.request_id, TranscriptFailure::NotAllowed);
        }
        let agent_id = request.agent_id.unwrap_or_else(|| request.call_id.clone());
        if ![&request.call_id, &agent_id].iter().all(|id| transcript_reads::is_safe_delegation_id(id)) {
            return invalid(request.request_id, "call_id and agent_id must have only safe characters");
        }
        let transcript = PathBuf::from(&request.path);
        let (call_id, known_checksum) = (request.call_id, request.known_checksum);
        let lines = blocking(move || transcript_reads::delegation_lines(&transcript, &[&call_id, &agent_id], known_checksum.as_deref())).await;
        match lines {
            Ok(lines) => ServerMessage::TranscriptDelegationResult(TranscriptDelegationResult {
                request_id: request.request_id,
                checksum: lines.checksum,
                records: lines.records.map(protocol_records),
            }),
            Err(failure) => failure_message(request.request_id, failure),
        }
    }
}

/// 一次檢查的結果。
struct StreamUpdate {
    size: u64,
    records: Vec<Record>,
    /// 下一次從這裡讀。
    cursor: u64,
    /// 下一次讀時比對的游標前內容。
    anchor: Vec<u8>,
    ended: Option<TranscriptStreamEnd>,
}

impl StreamUpdate {
    fn from_tail(from: u64, tail: Tail) -> Self {
        let ended = |size, reason| StreamUpdate {
            size,
            records: Vec::new(),
            cursor: from,
            anchor: Vec::new(),
            ended: Some(reason),
        };
        match tail {
            Tail::Lines { size, chunk, anchor } => StreamUpdate {
                size,
                records: chunk.records,
                cursor: chunk.end,
                anchor,
                ended: None,
            },
            Tail::Shrank { size } => ended(size, TranscriptStreamEnd::Shrank),
            Tail::Replaced { size } => ended(size, TranscriptStreamEnd::Replaced),
        }
    }

    fn from_failure(from: u64, failure: &TranscriptFailure) -> Self {
        StreamUpdate {
            size: 0,
            records: Vec::new(),
            cursor: from,
            anchor: Vec::new(),
            ended: Some(follow::end_reason(failure)),
        }
    }
}

/// `transcript.follow` 追蹤中的一條串流(跟讀核心 `follow::run` 的讀取端):游標、比對換檔用的游標前內容，與超長行的掃描進度。
/// 定期檢查檔案，有新的完整行就推送(每次最多 `limit` bytes,落後很多時分段接著送);檔案變小、被換掉、讀不到時推送結束原因後停止。
struct TranscriptSource {
    path: PathBuf,
    cursor: u64,
    anchor: Vec<u8>,
    scan: LongLineScan,
    limit: u64,
    dialect: Option<ContextDialect>,
    stream_id: String,
}

impl follow::Source for TranscriptSource {
    type Message = ServerMessage;

    fn check(&mut self) -> Check<ServerMessage> {
        let from = self.cursor;
        let result = transcript::tail(&self.path, from, self.limit, &self.anchor, &mut self.scan);
        let update = match result {
            Ok(tail) => StreamUpdate::from_tail(from, tail),
            Err(failure) => StreamUpdate::from_failure(from, &failure),
        };
        if update.ended.is_none() && update.records.is_empty() {
            return Check::Quiet { caught_up: true };
        }
        self.cursor = update.cursor;
        self.anchor = update.anchor;
        let context = self.dialect.and_then(|dialect| latest_context(dialect, &update.records));
        let finished = update.ended.is_some();
        let message = ServerMessage::TranscriptUpdate(TranscriptUpdate {
            stream_id: self.stream_id.clone(),
            size: update.size as i64,
            start: from as i64,
            records: protocol_records(update.records),
            context,
            ended: update.ended,
        });
        if finished {
            Check::Finished(message)
        } else {
            Check::Push { message, caught_up: true }
        }
    }
}

fn latest_context(dialect: ContextDialect, records: &[Record]) -> Option<TranscriptContext> {
    dialect.latest(records.iter().map(|record| record.text.as_str()))
}

/// 開始追蹤時的 context:游標之後的行裡最後一則回覆，沒有就往回看游標前有限的範圍。
fn starting_context(dialect: ContextDialect, path: &Path, from: u64, tail: &Tail) -> Option<TranscriptContext> {
    let Tail::Lines { chunk, .. } = tail else {
        return None;
    };
    latest_context(dialect, &chunk.records).or_else(|| {
        let earlier = transcript::window(path, from, CONTEXT_LOOKBACK_LINES, Some(CONTEXT_LOOKBACK_BYTES)).ok()?;
        latest_context(dialect, &earlier.records)
    })
}

fn protocol_records(records: Vec<Record>) -> Vec<TranscriptRecord> {
    records
        .into_iter()
        .map(|record| TranscriptRecord {
            length: record.length as i64,
            text: record.text,
        })
        .collect()
}

impl TranscriptSession {
    /// 這條連線可讀的路徑與它的 Agent;不行時回失敗訊息。
    fn conversation_target(&self, request_id: &str, path: &str) -> Result<AgentKind, Box<ServerMessage>> {
        if !self.is_readable(path) {
            return Err(Box::new(failure_message(request_id.to_owned(), TranscriptFailure::NotAllowed)));
        }
        self.readable_agent(path)
            .ok_or_else(|| Box::new(failure_message(request_id.to_owned(), TranscriptFailure::Unsupported)))
    }

    /// 開啟一段已解析的對話:回快照(或游標之後的增量)並開始追蹤。`None` 是結果稍後由來源的讀取送出。
    pub async fn conversation_open(&mut self, request: ConversationOpen) -> Option<ServerMessage> {
        let address = match Address::of(request.path, request.conversation) {
            Ok(address) => address,
            Err(message) => return Some(invalid(request.request_id, message)),
        };
        let agent = match &address {
            Address::Path(path) => match self.conversation_target(&request.request_id, path) {
                Ok(agent) => Some(agent),
                Err(message) => return Some(*message),
            },
            Address::Conversation(_) => None,
        };
        if self.streams.get(&request.stream_id).is_some_and(|stream| !stream.never_opened()) {
            return Some(invalid(request.request_id, "stream_id is already in use"));
        }
        let (limit, max_bytes) = match conversation_limits(request.limit, request.max_bytes) {
            Ok(limits) => limits,
            Err(message) => return Some(invalid(request.request_id, message)),
        };
        let read = ReadRequest {
            at: request.cursor.map_or(ReadAt::Latest, ReadAt::After),
            limit,
            max_bytes,
            agent_messages: false,
        };
        let wants_live = request.live.unwrap_or(false);
        let (path, agent) = match (address, agent) {
            (Address::Path(path), Some(agent)) => (PathBuf::from(path), agent),
            (Address::Path(_), None) => unreachable!("路徑的 Agent 已經查過"),
            (Address::Conversation(reference), _) => {
                let open = OpenConversation {
                    request_id: request.request_id,
                    stream_id: request.stream_id.clone(),
                    reference,
                    read,
                    live: wants_live,
                };
                return match self.other_sources.open(open) {
                    Ok(stream) => {
                        self.streams.insert(
                            request.stream_id,
                            Stream {
                                kind: StreamKind::Conversation,
                                tracking: Tracking::Source(stream),
                            },
                        );
                        None
                    }
                    Err(refusal) => Some(*refusal),
                };
            }
        };
        let reading = match herdr_source::read_transcript(path.clone(), agent, read).await {
            Ok(reading) => reading,
            Err(failure) => return Some(failure_message(request.request_id, failure)),
        };
        let live = wants_live.then(|| {
            let queue = self.subscription_queues.open();
            let stream_id = request.stream_id.clone();
            if agent == AgentKind::Codex {
                let codex_home = transcript::codex_home(&self.environment);
                tokio::spawn(codex_live::run(codex_home, path, stream_id, queue, self.codex_live))
            } else {
                tokio::spawn(codex_live::unsupported(stream_id, queue))
            }
        });
        let task = tokio::spawn(conversation::forward_updates(
            request.stream_id.clone(),
            reading.updates,
            self.subscription_queues.open(),
        ));
        self.streams.insert(
            request.stream_id.clone(),
            Stream {
                kind: StreamKind::Conversation,
                tracking: Tracking::Task { task, live },
            },
        );
        Some(ServerMessage::ConversationOpenResult(ConversationOpenResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
            page: reading.page,
            ended: None,
        }))
    }

    /// 往前一頁。`None` 同 `conversation_open`。
    pub async fn conversation_older(&mut self, request: ConversationOlder) -> Option<ServerMessage> {
        let address = match Address::of(request.path, request.conversation) {
            Ok(address) => address,
            Err(message) => return Some(invalid(request.request_id, message)),
        };
        let agent = match &address {
            Address::Path(path) => match self.conversation_target(&request.request_id, path) {
                Ok(agent) => Some(agent),
                Err(message) => return Some(*message),
            },
            Address::Conversation(_) => None,
        };
        let (limit, max_bytes) = match conversation_limits(request.limit, request.max_bytes) {
            Ok(limits) => limits,
            Err(message) => return Some(invalid(request.request_id, message)),
        };
        let read = ReadRequest {
            at: ReadAt::Before(request.cursor),
            limit,
            max_bytes,
            agent_messages: false,
        };
        let (path, agent) = match (address, agent) {
            (Address::Conversation(reference), _) => return self.other_sources.older(request.request_id, &reference, read),
            (Address::Path(path), Some(agent)) => (PathBuf::from(path), agent),
            (Address::Path(_), None) => unreachable!("路徑的 Agent 已經查過"),
        };
        Some(match herdr_source::read_transcript(path, agent, read).await {
            Ok(reading) => ServerMessage::ConversationOlderResult(ConversationOlderResult {
                request_id: request.request_id,
                page: reading.page,
            }),
            Err(failure) => failure_message(request.request_id, failure),
        })
    }

    /// 停止追蹤(不認得的串流也回成功)。
    pub fn conversation_close(&mut self, request: ConversationClose) -> ServerMessage {
        self.stop_stream(&request.stream_id, StreamKind::Conversation);
        ServerMessage::ConversationCloseResult(ConversationCloseResult {
            request_id: request.request_id,
        })
    }

    /// 列表預覽;每個路徑都必須是這條連線可讀的。讀不到的不在結果裡。
    pub async fn conversation_previews(&mut self, request: ConversationPreviews) -> Option<ServerMessage> {
        if !request.entries.is_empty() && request.entries.iter().all(|entry| entry.path.is_none() && entry.conversation.is_some()) {
            let entries = request
                .entries
                .into_iter()
                .filter_map(|mut entry| Some((entry.conversation.take()?, entry)))
                .collect();
            return self.other_sources.previews(request.request_id, entries);
        }
        if request.entries.iter().any(|entry| entry.conversation.is_some()) {
            return Some(invalid(request.request_id, "entries must be all paths or all conversations"));
        }
        let Some(entries) = entries_with_paths(request.entries) else {
            return Some(invalid(request.request_id, "path or conversation is required"));
        };
        if entries.iter().any(|(path, _)| !self.is_readable(path)) {
            return Some(failure_message(request.request_id, TranscriptFailure::NotAllowed));
        }
        let entries: Vec<(String, TranscriptPreviewEntry, Option<AgentKind>)> = entries
            .into_iter()
            .map(|(path, entry)| {
                let agent = self.readable_agent(&path);
                (path, entry, agent)
            })
            .collect();
        let previews = blocking(move || {
            entries
                .into_iter()
                .filter_map(|(path, entry, agent)| conversation::preview(Path::new(&path), agent?, entry.key, entry.known_version.as_deref()).ok())
                .collect()
        })
        .await;
        Some(ServerMessage::ConversationPreviewsResult(ConversationPreviewsResult {
            request_id: request.request_id,
            previews,
        }))
    }

    /// subagent 對話紀錄的路徑與父紀錄中提到這個委派的訊息。
    pub async fn conversation_subagent(&self, request: ConversationSubagent) -> ServerMessage {
        let agent = match self.conversation_target(&request.request_id, &request.path) {
            Ok(agent) => agent,
            Err(message) => return *message,
        };
        let agent_id = request.agent_id.unwrap_or_else(|| request.call_id.clone());
        if ![&request.call_id, &agent_id].iter().all(|id| transcript_reads::is_safe_delegation_id(id)) {
            return invalid(request.request_id, "call_id and agent_id must have only safe characters");
        }
        let parent = PathBuf::from(&request.path);
        let (call_id, known_checksum) = (request.call_id, request.known_checksum);
        match blocking(move || conversation::subagent(&parent, agent, &call_id, &agent_id, known_checksum.as_deref())).await {
            Ok(SubagentRead {
                subagent_path,
                checksum,
                messages,
            }) => ServerMessage::ConversationSubagentResult(ConversationSubagentResult {
                request_id: request.request_id,
                subagent_path,
                checksum,
                messages,
            }),
            Err(failure) => failure_message(request.request_id, failure),
        }
    }

    /// 離開期間的輪數與工作分鐘。
    pub async fn conversation_away(&self, request: ConversationAway) -> ServerMessage {
        let agent = match self.conversation_target(&request.request_id, &request.path) {
            Ok(agent) => agent,
            Err(message) => return *message,
        };
        let Some(since) = conversation::parse_time(&request.since) else {
            return invalid(request.request_id, "since must be an RFC 3339 time");
        };
        let until = match request.until.as_deref().map(conversation::parse_time) {
            None => None,
            Some(Some(until)) => Some(until),
            Some(None) => return invalid(request.request_id, "until must be an RFC 3339 time"),
        };
        let path = PathBuf::from(&request.path);
        match blocking(move || conversation::away(&path, agent, since, until)).await {
            Ok((turns, work_minutes)) => ServerMessage::ConversationAwayResult(ConversationAwayResult {
                request_id: request.request_id,
                turns,
                work_minutes,
            }),
            Err(failure) => failure_message(request.request_id, failure),
        }
    }
}

impl TranscriptSession {
    /// 分頁讀被截斷的工具結果全文(#200)。`path` 必須是這條連線可讀的對話紀錄;來源位置只能指向那個檔案裡的一行。
    pub async fn conversation_tool_output(&self, request: ConversationToolOutput) -> ServerMessage {
        let agent = match self.conversation_target(&request.request_id, &request.path) {
            Ok(agent) => agent,
            Err(message) => return *message,
        };
        let Ok(offset) = u64::try_from(request.offset.unwrap_or(0)) else {
            return invalid(request.request_id, "offset must not be negative");
        };
        let max_bytes = match request.max_bytes.map(u64::try_from) {
            None => tool_output::MAX_PAGE_BYTES,
            Some(Ok(max_bytes)) if max_bytes > 0 => max_bytes,
            Some(_) => return invalid(request.request_id, "max_bytes must be positive"),
        };
        let path = PathBuf::from(&request.path);
        let source = request.source;
        match blocking(move || tool_output::read_page(&path, agent, &source, offset, max_bytes)).await {
            Ok(page) => ServerMessage::ConversationToolOutputResult(ConversationToolOutputResult {
                request_id: request.request_id,
                text: page.text,
                offset: page.offset as i64,
                next_offset: page.next_offset.map(|next| next as i64),
                total_bytes: page.total_bytes as i64,
            }),
            Err(Failure::Transcript(failure)) => failure_message(request.request_id, failure),
            Err(Failure::Invalid(message)) => invalid(request.request_id, message),
        }
    }

    /// 工具執行中的輸出;路徑必須是這條連線可讀的。
    pub async fn conversation_running_output(&self, request: ConversationRunningOutput) -> ServerMessage {
        let agent = match self.conversation_target(&request.request_id, &request.path) {
            Ok(agent) => agent,
            Err(message) => return *message,
        };
        let (works, claude_tasks) = (Arc::clone(&self.works), self.environment.claude_task_directory.clone());
        let (path, call, known) = (PathBuf::from(request.path), request.call_id, request.known_version);
        let reading = blocking(move || {
            let mut works = works.lock().unwrap_or_else(PoisonError::into_inner);
            running_output::read(agent, &path, &call, known.as_deref(), claude_tasks.as_deref(), &mut works)
        })
        .await;
        let reading = match reading {
            Ok(reading) => reading,
            Err(failure) => return failure_message(request.request_id, failure),
        };
        let (version, content) = reading.output.map_or((None, None), |output| (Some(output.version), output.content));
        let count = |count: u64| i64::try_from(count).ok();
        ServerMessage::ConversationRunningOutputResult(ConversationRunningOutputResult {
            request_id: request.request_id,
            state: reading.state,
            version,
            is_partial: content.as_ref().filter(|content| content.is_partial).map(|_| true),
            line_count: content.as_ref().and_then(|content| content.line_count).and_then(count),
            total_bytes: content.as_ref().and_then(|content| count(content.total_bytes)),
            text: content.map(|content| content.text),
        })
    }
}

fn entries_with_paths(entries: Vec<TranscriptPreviewEntry>) -> Option<Vec<(String, TranscriptPreviewEntry)>> {
    entries.into_iter().map(|mut entry| Some((entry.path.take()?, entry))).collect()
}

/// `limit` 與 `max_bytes` 必須是正數。
fn conversation_limits(limit: i64, max_bytes: Option<i64>) -> Result<(usize, Option<u64>), &'static str> {
    let limit = usize::try_from(limit).ok().filter(|limit| *limit > 0).ok_or("limit must be positive")?;
    let max_bytes = match max_bytes.map(u64::try_from) {
        None => None,
        Some(Ok(max_bytes)) if max_bytes > 0 => Some(max_bytes),
        Some(_) => return Err("max_bytes must be positive"),
    };
    Ok((limit, max_bytes))
}

fn invalid(request_id: String, message: &str) -> ServerMessage {
    error(Some(request_id), ErrorCode::InvalidMessage, message)
}

pub(crate) fn failure_message(request_id: String, failure: TranscriptFailure) -> ServerMessage {
    let (code, message) = match failure {
        TranscriptFailure::Absent => (ErrorCode::TranscriptAbsent, "transcript does not exist yet"),
        TranscriptFailure::Unreadable => (ErrorCode::TranscriptUnreadable, "transcript is not readable"),
        TranscriptFailure::Ambiguous => (ErrorCode::TranscriptAmbiguous, "more than one transcript matches the session"),
        TranscriptFailure::Compressed => (ErrorCode::TranscriptCompressed, "only a compressed transcript exists"),
        TranscriptFailure::NotAllowed => (ErrorCode::TranscriptNotAllowed, "session reference is not allowed"),
        TranscriptFailure::Unsupported => (ErrorCode::TranscriptUnsupported, "host service cannot read this agent's transcript"),
        TranscriptFailure::TooLarge => (
            ErrorCode::TranscriptTooLarge,
            "transcript is too large to read that many lines; pass max_bytes or ask for fewer lines",
        ),
    };
    error(Some(request_id), code, message)
}

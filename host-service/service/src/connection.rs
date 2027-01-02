//! 一條 app 連線(WebSocket 或其他通道):解析協定訊息，轉成 herdr 請求。只處理協定定義的訊息種類。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};

pub use purrdr_relay_wire::close::UNAUTHORIZED_CLOSE_CODE;
use purrdr_relay_wire::close::{SELF_REVOKED_CLOSE_CODE, SELF_REVOKED_CLOSE_REASON};
use purrdr_relay_wire::idempotency::MAXIMUM_KEY_LENGTH;

use crate::accepted_requests::{AcceptedRequests, Admission};
use crate::agent_answers::{AgentAnswers, AnswerError};
use crate::agent_arguments;
use crate::agent_kind::AgentKind;
use crate::agent_observer::{AgentObserver, MAXIMUM_PROMPT_BYTES, MAXIMUM_QUEUED_PROMPTS, QueueFailure};
use crate::agent_requests::AnswerFailure;
use crate::agent_sessions::{AGENT_SOURCES_CHANGED, Actual, AnswerRefusal, ConnectionSessions, request_key};
use crate::agent_source::{ActFailure, Action, Outcome};
use crate::agent_terminal::{TerminalAccess, TerminalInput, TerminalScroll, Viewport};
use crate::antigravity_usage::AntigravityUsage;
use crate::audit_log::{AuditEvent, AuditLog, RevokedBy};
use crate::claude_usage::ClaudeUsage;
use crate::device_store::{Device, DeviceStore, RevokeFailure, TokenRejection};
use crate::directory_list::{self, ListError};
pub(crate) use crate::files_api::error;
use crate::files_api::{self, error_message};

/// `files.*` 的範圍所需的主機位置(狀態資料夾與家目錄);每個請求依它重新載入允許的根目錄。
struct FilesLocation {
    state_directory: PathBuf,
    home: Option<PathBuf>,
}

impl FilesLocation {
    fn of(files: &FileAccessEnvironment) -> Self {
        FilesLocation {
            state_directory: files.state_directory.clone(),
            home: files.home.clone(),
        }
    }

    fn load(&self) -> crate::file_scope::FileScope {
        crate::file_scope::FileScope::load(&self.state_directory, self.home.as_deref())
    }
}
use crate::file_replacement::{self, Begun, FolderReplacement};
use crate::files_transfer::{self, Transfer};
use crate::folder_upload::{FolderChunkOutcome, FolderUploadFailure, FolderUploadRequest, PendingFolderUpload};
use crate::git_changes::{self, GitFailure};
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::{HerdrClient, HerdrFailure, HerdrSubscription, Reach, minimum_version};
use crate::herdr_prompt;
use crate::herdr_snapshot::{HerdrPane, HerdrRect, HerdrSnapshot};
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::host_files::{self, FileAccessCache, FileAccessEnvironment, FileAccessRules, FileSnapshot, Located, Purpose, RequestPacing};
use crate::http::{ServiceContext, blocking, cleaned_device_name};
use crate::login_shell::{Attachment, DEVICE_REVOKED, LoginShells, NotFound, OpenFailure, ShellEvent};
use crate::message_traits::{self, Hello, Lane, MessageTraits, PaneScope, ReadCost, Retry, WriteAudit};
use crate::pane_guard::{self, GuardFailure};
use crate::pane_lock::{self, PaneLocks};
use crate::pane_screen;
use crate::pane_terminal::{self, PaneTerminal};
use crate::plan_usage::{self, PlanUsage, ServedUsage, UsageFailure};
use crate::protocol::{
    AdeStatusResult, Agent, AgentActionOutcome, AgentBackgroundResult, AgentPrompt, AgentPromptResult, AgentStatus, AgentStop, AgentStopOutcome,
    AgentStopResult, AgentStopTarget, AgentSwitchControl, AgentsListResult, ClientMessage, DeviceRevokeSelfResult, DevicesListResult, DevicesRevokeResult,
    DirectoryEntry, DirectoryList, DirectoryListResult, ErrorCode, ErrorMessage, EventsEnded, EventsSubscribe, EventsSubscribeResult, EventsUnsubscribeResult,
    FileConflictResult, FileRead, FileReadResult, FileStat, FileStatResult, FileStatus, FileUploadChunk, FileUploadChunkResult, FileUploadStart,
    FileUploadStartResult, FolderReplaceFinish, FolderReplaceFinishResult, FolderReplaceStart, FolderReplaceStartResult, FolderUploadChunk,
    FolderUploadChunkResult, FolderUploadEncoding, FolderUploadStart, FolderUploadStartResult, GitDiff, GitDiffResult, GitStatus, GitStatusResult,
    HerdrReadiness, HerdrServer, HerdrSetupResult, HerdrSetupStatusResult, HerdrUpdateResult, HerdrUpdateStatusResult, PROTOCOL_VERSION, PairedDevice,
    PaneSendKeys, PaneSendKeysResult, PaneSendText, PaneSendTextResult, PaneTerminalOpen, PaneTerminalOpenResult, PaneTerminalReplay, PaneTerminalReplayChunk,
    PaneTerminalReplayEnd, PermissionAnswer, PermissionAnswerOutcome, PermissionAnswerResult, PlanUsageUnavailableReason, PushTestResult, QuestionAnswer,
    QuestionAnswerResult, QuestionOutcome, QueueAdd, QueueAddResult, QueueList, QueueListResult, QueueRemove, QueueRemoveResult, QueueReorder,
    QueueReorderResult, RequestAccepted, ServerMessage, SessionsList, SessionsListResult, ShellAttach, ShellAttachResult, ShellCloseResult, ShellClosed,
    ShellDetached, ShellInfo, ShellInputModes, ShellListResult, ShellOpen, ShellOpenResult, ShellOutput, SubscribedEvent, Tab, TerminalScrollDirection,
    TerminalScrollSource, TranscriptLocate, Welcome, Workspace,
};
use crate::protocol::{Layout, LayoutPane, LayoutRect, LayoutSplit, Pane, ShellActivity as ShellActivityState};
use crate::push_plugin::{PushFailure, PushPlugin, PushState};
use crate::remote_management::{self, ServiceManagement};
use crate::request_stream::RequestStreams;
use crate::session_history;
use crate::session_title;
use crate::shell_activity::ShellActivity;
use crate::source_controls::SourceControls;
use crate::source_creation::SourceCreation;
use crate::source_terminal::SourceTerminal;
use crate::structure_operations;
use crate::subscription_queue::{Offered, SubscriptionQueue, SubscriptionQueues};
use crate::terminal_model::{CHUNK_BYTES, Replay, TerminalModels};
use crate::text_format::rfc3339;
use crate::transcript::{AgentSessionInfo, TranscriptEnvironment};
use crate::transcript_session::TranscriptSession;
use crate::transport::{Channel, InboundFrame, OutboundFrame, Outgoing};
use crate::uploads::{ChunkOutcome, PendingUpload, UploadDirectory, UploadFailure};

/// `welcome.features`:支援 Agent 請求(權限請求經 hook 送到裝置)。
const FEATURE_AGENT_REQUESTS: &str = "agent_requests";
const FEATURE_AGENT_QUESTIONS: &str = "agent_questions";
const FEATURE_HERDR_THEME: &str = "herdr_theme";
const FEATURE_CODEX_LAUNCHER: &str = "codex_launcher";
const FEATURE_WORKFLOW_PARSED: &str = "workflow_parsed";
const FEATURE_CONVERSATION_CHANNEL: &str = "conversation_channel";
const FEATURE_AGENT_INTEGRATION: &str = "agent_integration";
/// agent_activation.*:啟用 Agent 由主機記錄啟用裝置(#378)。
const FEATURE_AGENT_ACTIVATION: &str = "agent_activation";
const FEATURE_CODEX_PANE_TITLE: &str = "codex_pane_title";
const FEATURE_DIRECTORY_LIST_FILES: &str = "directory_list_files";
const FEATURE_YOU_SHOULD_KNOW_ACTIONS: &str = "you_should_know_actions";
const FEATURE_FOLDER_UPLOAD: &str = "folder_upload";
const FEATURE_PANE_PRESENCE: &str = "pane_presence";
const FEATURE_SLASH_LIST_CONTEXT: &str = "slash_list_context";
const FEATURE_SLASH_LIST_AGENTS: &str = "slash_list_agents";
/// slash.list 的 pane_id 也接受其他 Agent 來源的對話。
const FEATURE_SLASH_LIST_SOURCES: &str = "slash_list_sources";
const FEATURE_AUTHORIZED_KEY_RESTORE: &str = "authorized_key_restore";
const FEATURE_DEVICE_REVOKE_SELF: &str = "device_revoke_self";
const FEATURE_UPDATE_CHANNEL: &str = "update_channel";
const FEATURE_DENY_REASON: &str = "deny_reason";
const FEATURE_HOST_IDENTITY: &str = "host_identity";
/// sessions.list 可省略 cwd 列整台主機的 session(#412)。
const FEATURE_SESSIONS_LIST_ALL: &str = "sessions_list_all";
/// agent.launch_options 與 agent.start 的 model、effort(#413)。
const FEATURE_AGENT_LAUNCH_OPTIONS: &str = "agent_launch_options";
const FEATURE_LAUNCH_PERMISSION_MODES: &str = "launch_permission_modes";
const FEATURE_PAIRED_DEVICE_DETAILS: &str = "paired_device_details";
const FEATURE_TERMINAL_REPLAY: &str = "terminal_replay";
const FEATURE_SHELL_ACTIVITY: &str = "shell_activity";
const FEATURE_LOGIN_SHELL: &str = "login_shell";
const FEATURE_PAGED_TOOL_OUTPUT: &str = "paged_tool_output";
const FEATURE_DELEGATION_INFO: &str = "delegation_info";
const FEATURE_DEVICE_APPROVAL: &str = "device_approval";
const FEATURE_PUSH_STATUS_KEY_HASH: &str = "push_status_key_hash";
const FEATURE_PUSH_PREVIEW: &str = "push_preview";
const FEATURE_PUSH_SHELL_DONE: &str = "push_shell_done";
const FEATURE_SHELL_INPUT_MODES: &str = "shell_input_modes";
const FEATURE_CODEX_LIVE: &str = "codex_live";
const FEATURE_CODEX_APPROVAL: &str = "codex_approval";
const FEATURE_ANTIGRAVITY_APPROVAL: &str = "antigravity_approval";
const FEATURE_RELAY_MODE: &str = "relay_mode";
const FEATURE_RELAY_ACCESS: &str = "relay_access";
const FEATURE_FILE_MANAGEMENT: &str = "file_management";
/// files.* 與 folder.upload.start 的 on_conflict、folder.replace.*。
const FEATURE_FILE_CONFLICTS: &str = "file_conflicts";
/// folder.upload.start 一個檔案最多 200 MiB,不是 `x-maximum-file-size`。
const FEATURE_LARGE_FOLDER_UPLOAD: &str = "large_folder_upload";
/// folder.replace.* 的 on_conflict。
const FEATURE_FOLDER_UPLOAD_STAGING: &str = "folder_upload_staging";
const FEATURE_QUESTION_ANSWERS: &str = "question_answers";
const FEATURE_AGENT_CONTROLS: &str = "agent_controls";
/// herdr.setup／herdr.setup.status(#432)。
const FEATURE_HERDR_SETUP: &str = "herdr_setup";
/// herdr.update.check／herdr.update／herdr.update.status。
const FEATURE_HERDR_UPDATE: &str = "herdr_update";
const FEATURE_AGENT_CONTROLS_SWITCH: &str = "agent_controls_switch";
/// agent.controls 的 ultracode 欄位與 agent.controls.switch 的 ultracode 控制(#360);只有 Claude Code 有。
const FEATURE_AGENT_CONTROLS_ULTRACODE: &str = "agent_controls_ultracode";
/// agent.stop:由主機判斷並停止主回合或背景子代理(#429)。
/// 工作中也能以 agent.controls.switch 切 Claude Code 的模型、effort、Ultracode(#428)。
const FEATURE_AGENT_CONTROLS_SWITCH_WORKING: &str = "agent_controls_switch_working";
const FEATURE_AGENT_STOP: &str = "agent_stop";
const FEATURE_AGENT_STOP_ONE: &str = "agent_stop_one";
const FEATURE_WORKFLOW_STOP: &str = "workflow_stop";
const FEATURE_RUNNING_TOOL_OUTPUT: &str = "running_tool_output";
const FEATURE_ADE_STATUS: &str = "ade_status";
const FEATURE_ADE_CREATES: &str = "ade_creates";
const FEATURE_GIT_RENAMES: &str = "git_renames";
const FEATURE_SCREEN_REQUESTS: &str = "screen_requests";
const FEATURE_PANE_SCREEN_STATE: &str = "pane_screen_state";
const FEATURE_PANE_SCREEN_AGENTS_STATUS: &str = "pane_screen_agents_status";
const FEATURE_UPLOADS: &str = "uploads";
const FEATURE_AGENT_MESSAGES: &str = "agent_messages";
const FEATURE_CONVERSATION_SUGGESTION: &str = "conversation_suggestion";
const FEATURE_TOOL_DISPLAY_NAME: &str = "tool_display_name";
const FEATURE_MODEL_DISPLAY: &str = "model_display";
const FEATURE_TITLE_IS_DEFAULT: &str = "title_is_default";
const FEATURE_APPROVAL_PREVIEW: &str = "approval_preview";
/// agent_requests 的 permission 多帶 completeness 與畫面來源的 screen_details(#520)。
const FEATURE_APPROVAL_COMPLETENESS: &str = "approval_completeness";
const FEATURE_PANE_TERMINAL_CLOSE_CODES: &str = "pane_terminal_close_codes";
const FEATURE_AGENT_SOURCES: &str = "agent_sources";
/// 其他來源的終端機照 app 的格數排,程式處理捲動時捲動也傳得進去(#521)。
const FEATURE_AGENT_TERMINAL_FIT: &str = "agent_terminal_fit";
const FEATURE_AGENT_SOURCE_USAGE: &str = "agent_source_usage";
const FEATURE_AGENT_SOURCE_CONTROLS: &str = "agent_source_controls";
const FEATURE_AGENT_SOURCE_CREATE: &str = "agent_source_create";
const FEATURE_AGENT_SOURCE_CREATE_CHAT: &str = "agent_source_create_chat";
const FEATURE_AGENT_BACKGROUND_WORK: &str = "agent_background_work";
fn answer_error(request_id: Option<String>, failure: AnswerError) -> ServerMessage {
    match failure {
        AnswerError::Rejected(AnswerFailure::Unknown) => error(request_id, ErrorCode::AgentRequestUnknown, "the request is no longer waiting"),
        AnswerError::Rejected(AnswerFailure::TerminalOnly) => error(request_id, ErrorCode::AgentRequestTerminalOnly, TERMINAL_ONLY_MESSAGE),
        AnswerError::Rejected(AnswerFailure::Invalid(reason)) => error(request_id, ErrorCode::InvalidMessage, &reason),
        AnswerError::PaneChanged(reason) => error(request_id, ErrorCode::PaneChanged, &reason),
        AnswerError::Herdr { reason, reach } => telling_reach(error(request_id, ErrorCode::HerdrError, &reason), reach),
    }
}

/// 一條連線同時進行的資料夾上傳上限(每個佔一個暫存檔)。
const MAXIMUM_FOLDER_UPLOADS: usize = 8;

/// 一條連線同時準備的資料夾取代上限(每個佔一個暫存資料夾)。
const MAXIMUM_FOLDER_REPLACEMENTS: usize = 8;

/// 主機服務內部錯誤的 close code(RFC 6455)。
const INTERNAL_ERROR_CLOSE_CODE: u16 = 1011;

/// 送出 close 後等 app 回 close 的上限。
const CLOSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 帶較新版本列舉值的訊息在解碼後就被拒絕，處理流程不會看到 `Unrecognized`。
pub(crate) const UNRECOGNIZED_VALUE_REJECTED: &str = "帶不認得列舉值的訊息已在解碼後拒絕";

/// drop 時寫日誌:`serve` 不論從哪個出口結束都會記到斷線,還沒送出第一個請求或回應的先記在哪一步結束(#321)。
struct ConnectionLogLine {
    log: crate::service_log::ServiceLog,
    line: String,
    first_request: crate::first_request_log::FirstRequestProbe,
}

impl Drop for ConnectionLogLine {
    fn drop(&mut self) {
        self.first_request.closed();
        self.log.record(&self.line);
    }
}

/// 驗證權杖後處理到連線關閉為止。每個訊息都重新驗證，撤銷立即生效。
pub(crate) async fn serve(
    channel: Channel,
    context: ServiceContext,
    device_token: Option<String>,
    transport: crate::connection_transport::ConnectionTransport,
) {
    let device = match context.authenticate(device_token.as_deref()).await {
        Ok(device) => device,
        Err(code) => return reject(channel, code).await,
    };
    if let Err(error) = context.approvals.record_connection(&device.device_id, SystemTime::now()).await {
        context.log.record(&format!("cannot record connection: {error}"));
    }
    context.audit.record(
        AuditEvent::Connected {
            device_id: device.device_id.clone(),
            transport: transport.as_str(),
        },
        SystemTime::now(),
    );
    // 連線期間登記在全主機共用的表裡(`devices.list` 回報),不論怎麼結束都由守衛登出並記一行斷線。
    let _live = context.live_connections.register(&device.device_id, transport);
    let first_request = crate::first_request_log::FirstRequestProbe::new(context.log.clone(), transport.as_str(), &device.device_id);
    let _ended = ConnectionLogLine {
        log: context.log.clone(),
        line: format!("app disconnected transport={} device_id={}", transport.as_str(), device.device_id),
        first_request: first_request.clone(),
    };
    context
        .log
        .record(&format!("app connected transport={} device_id={}", transport.as_str(), device.device_id));

    // 讀取、處理、送出分開：處理請求(等 herdr)時仍持續收訊息、回 pong,事件與心跳也能隨時送出。
    let heartbeat = context.heartbeat;
    let Channel { mut incoming, outgoing } = channel;
    let (outbound, outbound_queue) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
    // 事件串流與對話紀錄追蹤各有自己的待送上限;連線結束時 `connection` 一起 drop,訂閱隨之停止。
    let subscription_queues = SubscriptionQueues::default();
    // Pane 終端機的畫面更新：有界，送出段跟不上時 herdr 那端等(herdr 只送最新畫面)。
    let (terminal_frames, terminal_frame_queue) = mpsc::channel(TERMINAL_FRAME_CAPACITY);
    let (end_connection, connection_ending) = oneshot::channel();
    // hello 之前一律當舊 app。
    let legacy_app = Arc::new(AtomicBool::new(true));
    // hello 帶了 accepts_herdr_state:herdr_unavailable 錯誤附上 herdr 的狀態。
    let herdr_aware = Arc::new(AtomicBool::new(false));
    // 這條連線自己送了 device.revoke_self:結果與 close 已排進送出佇列，不再以撤銷通知改送 4401。
    let self_revoked = Arc::new(AtomicBool::new(false));
    let outbound = Outbox {
        queue: outbound,
        herdr_aware: herdr_aware.clone(),
        herdr: context.herdr.clone(),
        herdr_cli: context.herdr_cli.clone(),
    };
    let mut writer = tokio::spawn(write_outbound(
        outgoing,
        OutboundSources {
            ending: connection_ending,
            queue: outbound_queue,
            subscriptions: subscription_queues.clone(),
            terminal_frames: terminal_frame_queue,
            legacy_app: legacy_app.clone(),
            first_request: first_request.clone(),
        },
        heartbeat.interval,
    ));
    let (requests, request_queue) = mpsc::channel(REQUEST_QUEUE_CAPACITY);
    let agent_sessions = context.agent_sessions.connection();
    let terminals = TerminalLane {
        agent_sessions: agent_sessions.clone(),
        herdr: context.herdr.clone(),
        herdr_cli: context.herdr_cli.clone(),
        audit: context.audit.clone(),
        outbound: outbound.clone(),
        terminals: HashMap::new(),
        terminal_frames,
        models: context.terminal_models.clone(),
        login_shells: context.login_shells.clone(),
        attached_shells: AttachedShells::default(),
    };
    let ordered = ClientConnection {
        herdr: context.herdr.clone(),
        agent_state: context.agent_state.clone(),
        audit: context.audit.clone(),
        outbound: outbound.clone(),
        transcripts: TranscriptSession::new(
            context.transcripts.clone(),
            context.codex_live,
            subscription_queues.clone(),
            agent_sessions.clone(),
        ),
        agent_sessions: agent_sessions.clone(),
        request_streams: RequestStreams::new(context.agent_requests.clone(), agent_sessions.clone(), subscription_queues.clone()),
        approval_streams: crate::device_approval::ApprovalStreams::new(context.approvals.clone(), subscription_queues.clone()),
        subscription_queues,
        subscriptions: HashMap::new(),
        accepted_subscription: None,
        accepted_source_changes: None,
        files: context.files.clone(),
        file_cache: Arc::new(std::sync::Mutex::new(FileAccessCache::default())),
        file_pacing: RequestPacing::default(),
        file_snapshot: None,
        uploads: context.uploads.clone(),
        pending_uploads: HashMap::new(),
        pending_folder_uploads: HashMap::new(),
        folder_replacements: HashMap::new(),
        queue_changes: context
            .observer
            .as_ref()
            .map(|observer| forward_queue_changes(observer.subscribe(), agent_sessions.clone(), outbound.clone())),
    };
    let shared = SharedHandlers {
        uploads: context.uploads.clone(),
        herdr: context.herdr.clone(),
        herdr_cli: context.herdr_cli.clone(),
        agent_state: context.agent_state.clone(),
        agent_sessions,
        plan_usage: context.plan_usage.clone(),
        slash_transcripts: context.slash_transcripts.clone(),
        antigravity_models: context.antigravity_models.clone(),
        audit: context.audit.clone(),
        log: context.log.clone(),
        outbound: outbound.clone(),
        transcript_environment: context.transcripts.clone(),
        files: context.files.clone(),
        host_id: context.host_id.clone(),
        host_identity: context.host_identity.clone(),
        push: context.push.clone(),
        service_management: context.service_management.clone(),
        devices: context.devices.clone(),
        approvals: context.approvals.clone(),
        revocations: context.revocations.clone(),
        relay: context.relay.clone(),
        agent_setup: context.agent_setup.clone(),
        herdr_setup: context.herdr_setup.clone(),
        herdr_update: context.herdr_update.clone(),
        herdr_version_deadline: context.herdr_version_deadline.clone(),
        transport,
        live_connections: context.live_connections.clone(),
        login_shells: context.login_shells.clone(),
        self_revoked: self_revoked.clone(),
        observer: context.observer.clone(),
        agent_answers: context.agent_answers.clone(),
        heavy_reads: Arc::new(Semaphore::new(MAXIMUM_HEAVY_READS)),
    };
    let dispatcher = Dispatcher::new(
        shared,
        ordered,
        terminals,
        context.pane_locks.clone(),
        context.accepted_requests.clone(),
        legacy_app,
        herdr_aware,
    );
    let mut revocations = context.revocations.subscribe();
    // 主機上的 `purrdr revoke` 是另一個程序，收不到通知：每個心跳間隔重新驗證一次。
    let mut token_checks = tokio::time::interval_at(tokio::time::Instant::now() + heartbeat.interval, heartbeat.interval);
    let handler = tokio::spawn(handle_requests(
        dispatcher,
        request_queue,
        context.clone(),
        device_token.clone(),
        device.device_id.clone(),
    ));
    // 逾時沒收到任何 frame(含 pong)就當作 app 已經不在。
    let mut idle_deadline = tokio::time::Instant::now() + heartbeat.timeout;
    // 自己撤銷後等 app 回 close 的期限(app 持續送 frame 也不會重設)。
    let mut self_revoked_deadline: Option<tokio::time::Instant> = None;
    let rejection_code = loop {
        let needs_token_check = tokio::select! {
            frame = tokio::time::timeout_at(idle_deadline, incoming.next()) => {
                let Ok(Some(frame)) = frame else {
                    break None;
                };
                idle_deadline = tokio::time::Instant::now() + heartbeat.timeout;
                match frame {
                    InboundFrame::Text(text) => {
                        first_request.request_arrived(&text);
                        let _ = requests.send(text).await;
                    }
                    InboundFrame::Binary => {
                        let _ = outbound
                            .send(Outbound::Message(error(None, ErrorCode::InvalidMessage, "binary messages are not supported")))
                            .await;
                    }
                    InboundFrame::Control => {}
                    InboundFrame::Close => break None,
                }
                false
            }
            revoked = revocations.recv() => match revoked {
                Ok(revoked_device_id) if revoked_device_id != device.device_id => false,
                // 自己被撤銷，或通知落後而不知道漏了誰：以裝置檔為準。
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => true,
                Err(broadcast::error::RecvError::Closed) => false,
            },
            _ = token_checks.tick() => true,
            () = tokio::time::sleep_until(self_revoked_deadline.unwrap_or_else(tokio::time::Instant::now)), if self_revoked_deadline.is_some() => break None,
        };
        if needs_token_check {
            if self_revoked.load(Ordering::Acquire) {
                // result 與 close 已送出，只等 app 回 close。
                self_revoked_deadline.get_or_insert_with(|| tokio::time::Instant::now() + CLOSE_HANDSHAKE_TIMEOUT);
            } else if let Some(code) = token_rejection(&context, device_token.as_deref()).await {
                break Some(code);
            }
        }
    };
    // 結束處理就放掉這條連線的 herdr 訂閱與對話紀錄追蹤，Pane 終端機的子行程一併收尾。
    handler.abort();
    if rejection_code.is_some() {
        // 權杖已撤銷、被拒或作廢:它開的 Shell 一併結束(不等定期核對)。
        context.login_shells.close_all(&device.device_id, DEVICE_REVOKED);
    }
    let Some(code) = rejection_code else {
        writer.abort();
        return;
    };
    // 撤銷：不再推送，送出錯誤與 close 後等 app 回 close(直接斷線 app 讀不到 close code)。
    let _ = end_connection.send(code);
    if tokio::time::timeout(CLOSE_HANDSHAKE_TIMEOUT, &mut writer).await.is_err() {
        writer.abort();
        return;
    }
    wait_for_close(&mut incoming).await;
}

/// 撤銷裝置自己的權杖(WebSocket 的 `device.revoke_self` 與 `POST /v1/revoke` 共用):成功時先呼叫 `on_revoked`，
/// 再通知它開著的連線並寫稽核;儲存失敗寫入服務 log。
pub(crate) async fn revoke_own_token(
    devices: &DeviceStore,
    revocations: &broadcast::Sender<String>,
    login_shells: &LoginShells,
    audit: &AuditLog,
    log: &crate::service_log::ServiceLog,
    device_id: &str,
    on_revoked: impl FnOnce(),
) -> Result<(), RevokeFailure> {
    let devices = devices.clone();
    let revoking_device_id = device_id.to_owned();
    match blocking(move || devices.revoke(&revoking_device_id, SystemTime::now())).await {
        Ok(_) => {
            on_revoked();
            login_shells.close_all(device_id, DEVICE_REVOKED);
            let _ = revocations.send(device_id.to_owned());
            audit.record(
                AuditEvent::Revoked {
                    device_id: device_id.to_owned(),
                    by: RevokedBy::Device,
                    by_device_id: None,
                },
                SystemTime::now(),
            );
            Ok(())
        }
        Err(failure) => {
            if let RevokeFailure::Storage(storage_error) = &failure {
                log.record(&format!("cannot update device store: {storage_error}"));
            }
            Err(failure)
        }
    }
}

/// 權杖已撤銷或無效時的錯誤種類;讀不到裝置檔不算(不因暫時的讀取錯誤斷線)。不記稽核：撤銷本身已記過。
async fn token_rejection(context: &ServiceContext, device_token: Option<&str>) -> Option<ErrorCode> {
    let devices = context.devices.clone();
    let device_token = device_token?.to_owned();
    match blocking(move || devices.authenticate(&device_token)).await {
        Err(TokenRejection::Revoked(_)) => Some(ErrorCode::DeviceTokenRevoked),
        Err(TokenRejection::PendingApproval(_)) => Some(ErrorCode::DevicePendingApproval),
        Err(TokenRejection::Invalid) => Some(ErrorCode::DeviceTokenInvalid),
        Ok(_) | Err(TokenRejection::Storage(_)) => None,
    }
}

/// 等 app 回 close,最多 `CLOSE_HANDSHAKE_TIMEOUT`。
async fn wait_for_close(incoming: &mut crate::transport::Incoming) {
    let _ = tokio::time::timeout(CLOSE_HANDSHAKE_TIMEOUT, async {
        while let Some(frame) = incoming.next().await {
            if frame == InboundFrame::Close {
                break;
            }
        }
    })
    .await;
}

/// Pane 終端機畫面更新等待送出的上限。
const TERMINAL_FRAME_CAPACITY: usize = 32;

/// 待送與待處理佇列的上限;滿了就讓產生端等，慢的 app 不會讓記憶體無限成長。
const OUTBOUND_QUEUE_CAPACITY: usize = 256;
const REQUEST_QUEUE_CAPACITY: usize = 64;

/// 要送給 app 的訊息。
#[allow(clippy::large_enum_variant)]
enum Outbound {
    Message(ServerMessage),
    /// 送出 close frame 後不再送任何東西。
    Close(OutboundFrame),
}

/// 題目只能在終端機回答時的錯誤訊息。
const TERMINAL_ONLY_MESSAGE: &str = "this question can only be answered on the terminal";

/// 送出段的來源。
struct OutboundSources {
    /// 連線被撤銷：丟下其他待送，送錯誤與 close 後結束。
    ending: oneshot::Receiver<ErrorCode>,
    queue: mpsc::Receiver<Outbound>,
    subscriptions: SubscriptionQueues,
    terminal_frames: mpsc::Receiver<ServerMessage>,
    /// app 比 0.56.0 舊：送出前換掉它不認得的錯誤碼。
    legacy_app: Arc<AtomicBool>,
    /// 第一個回應送出時記時間(#321)。
    first_request: crate::first_request_log::FirstRequestProbe,
}

/// 產生回應那一端的送出口:herdr_unavailable 與確定沒送到 herdr 的錯誤在這裡附上 herdr 狀態(只給 hello 帶了
/// accepts_herdr_state 的連線)。查狀態可能要等,所以不放在送出迴圈。
#[derive(Clone)]
struct Outbox {
    queue: mpsc::Sender<Outbound>,
    herdr_aware: Arc<AtomicBool>,
    herdr: HerdrClient,
    herdr_cli: HerdrCli,
}

impl Outbox {
    /// 連線已結束(送出段不在了)時回 `Err`。
    async fn send(&self, mut item: Outbound) -> Result<(), ()> {
        if let Outbound::Message(ServerMessage::ErrorMessage(error)) = &mut item
            && (error.code == ErrorCode::HerdrUnavailable || error.may_have_reached_herdr == Some(false))
            && error.herdr_state.is_none()
            && self.herdr_aware.load(Ordering::Acquire)
        {
            // 這次請求已經失敗,不再 ping(卡住的 herdr 每問一次要等到逾時)。
            let failed = HerdrFailure::Unavailable(String::new());
            error.herdr_state = Some(crate::herdr_setup::readiness_after(&self.herdr, &self.herdr_cli, &failed).await);
        }
        self.queue.send(item).await.map_err(drop)
    }
}

/// 依序送出訊息，並每 `ping_interval` 送一次 ping。回應優先於訂閱推送，訂閱結果才不會晚於它的第一則事件。
async fn write_outbound(mut outgoing: Outgoing, sources: OutboundSources, ping_interval: Duration) {
    let OutboundSources {
        mut ending,
        mut queue,
        subscriptions,
        mut terminal_frames,
        legacy_app,
        first_request,
    } = sources;
    let encode = |message: ServerMessage| {
        if legacy_app.load(Ordering::Acquire) {
            text_frame(&crate::legacy_app::for_legacy_app(message))
        } else {
            text_frame(&message)
        }
    };
    let mut pings = tokio::time::interval_at(tokio::time::Instant::now() + ping_interval, ping_interval);
    loop {
        let (frame, last, is_response) = tokio::select! {
            biased;
            code = &mut ending => {
                if let Ok(code) = code {
                    let (message, frame) = rejection(code);
                    let _ = outgoing.send(text_frame(&message)).await;
                    let _ = outgoing.send(frame).await;
                }
                return;
            }
            item = queue.recv() => match item {
                Some(Outbound::Message(message)) => (encode(message), false, true),
                Some(Outbound::Close(frame)) => (frame, true, false),
                None => return,
            },
            Some(frame) = terminal_frames.recv() => (encode(frame), false, false),
            _ = pings.tick() => (OutboundFrame::Ping, false, false),
            text = subscriptions.next() => (OutboundFrame::Text(text), false, false),
        };
        if outgoing.send(frame).await.is_err() || last {
            return;
        }
        if is_response {
            first_request.response_sent();
        }
    }
}

/// 依收到的順序分派請求;每個訊息都重新驗證權杖，被拒時送錯誤與 close frame 後停止。
async fn handle_requests(
    mut dispatcher: Dispatcher,
    mut queue: mpsc::Receiver<String>,
    context: ServiceContext,
    device_token: Option<String>,
    device_id: String,
) {
    while let Some(text) = queue.recv().await {
        match context.authenticate(device_token.as_deref()).await {
            Ok(device) => {
                dispatcher.dispatch(&text, &device).await;
                if dispatcher.handshaken {
                    context.prove_hello();
                }
            }
            Err(code) => {
                if matches!(
                    code,
                    ErrorCode::DeviceTokenRevoked | ErrorCode::DevicePendingApproval | ErrorCode::DeviceTokenInvalid
                ) {
                    context.login_shells.close_all(&device_id, DEVICE_REVOKED);
                }
                let (message, frame) = rejection(code);
                let _ = dispatcher.shared.outbound.send(Outbound::Message(message)).await;
                let _ = dispatcher.shared.outbound.send(Outbound::Close(frame)).await;
                return;
            }
        }
    }
}

/// 同時處理中的請求上限;滿了就不再收，記憶體不會無限成長。
const MAXIMUM_REQUESTS_IN_FLIGHT: usize = 32;

/// 依序通道與終端機通道各自的待處理上限。
const ORDERED_QUEUE_CAPACITY: usize = 64;
const TERMINAL_QUEUE_CAPACITY: usize = 64;

/// 把請求分到依序通道(串流、上傳、對話紀錄、取檔)、終端機通道或並行處理。drop 時一併中止。
struct Dispatcher {
    shared: SharedHandlers,
    handshaken: bool,
    ordered: mpsc::Sender<(ClientMessage, Device)>,
    terminal: mpsc::Sender<(ClientMessage, Device)>,
    in_flight: Arc<Semaphore>,
    pane_locks: PaneLocks,
    accepted_requests: AcceptedRequests,
    tasks: JoinSet<()>,
    /// hello 依 app_version 設定，送出段讀。
    legacy_app: Arc<AtomicBool>,
    /// hello 依 accepts_herdr_state 設定，送出段讀。
    herdr_aware: Arc<AtomicBool>,
}

impl Dispatcher {
    fn new(
        shared: SharedHandlers,
        ordered_state: ClientConnection,
        terminal_state: TerminalLane,
        pane_locks: PaneLocks,
        accepted_requests: AcceptedRequests,
        legacy_app: Arc<AtomicBool>,
        herdr_aware: Arc<AtomicBool>,
    ) -> Dispatcher {
        let (ordered, ordered_queue) = mpsc::channel(ORDERED_QUEUE_CAPACITY);
        let (terminal, terminal_queue) = mpsc::channel(TERMINAL_QUEUE_CAPACITY);
        let mut tasks = JoinSet::new();
        tasks.spawn(run_ordered_lane(ordered_state, ordered_queue));
        tasks.spawn(run_terminal_lane(terminal_state, terminal_queue));
        Dispatcher {
            shared,
            handshaken: false,
            ordered,
            terminal,
            in_flight: Arc::new(Semaphore::new(MAXIMUM_REQUESTS_IN_FLIGHT)),
            pane_locks,
            accepted_requests,
            tasks,
            legacy_app,
            herdr_aware,
        }
    }

    async fn dispatch(&mut self, text: &str, device: &Device) {
        while self.tasks.try_join_next().is_some() {}
        let message = match self.shared.admit(text, device, self.handshaken) {
            Ok(message) => message,
            Err(reply) => return self.shared.send(*reply).await,
        };
        match message {
            // 握手前其他請求都被拒，所以 hello 在這裡等完再收下一則。
            ClientMessage::Hello(hello) => {
                let is_legacy = crate::legacy_app::is_legacy_app(hello.app_version.as_deref());
                self.legacy_app.store(is_legacy, Ordering::Release);
                let accepts_herdr_state = hello.accepts_herdr_state == Some(true);
                self.herdr_aware.store(accepts_herdr_state, Ordering::Release);
                let accepts_sources = hello.accepts_agent_sources == Some(true);
                self.shared.agent_sessions.accept_sources(accepts_sources);
                self.shared
                    .agent_sessions
                    .accept_source_controls(hello.accepts_agent_source_controls == Some(true));
                self.shared.agent_sessions.accept_agent_messages(hello.accepts_agent_messages == Some(true));
                self.shared.remember_accepts_sources(device, accepts_sources).await;
                let reply = self
                    .shared
                    .hello(
                        hello.request_id,
                        hello.protocol_version,
                        hello.challenge.as_deref(),
                        device.read_only,
                        accepts_herdr_state,
                    )
                    .await;
                let is_welcome = matches!(reply, ServerMessage::Welcome(_));
                if is_welcome && let Some(name) = hello.device_name.as_deref().and_then(cleaned_device_name) {
                    self.shared.rename_device(device, name).await;
                }
                self.handshaken |= is_welcome;
                self.shared.send(reply).await;
            }
            message => self.dispatch_to_lane(message, device).await,
        }
    }

    async fn dispatch_to_lane(&mut self, message: ClientMessage, device: &Device) {
        match MessageTraits::of(&message).lane {
            Lane::Handshake => unreachable!("hello 在 dispatch 處理"),
            Lane::Terminal => {
                let _ = self.terminal.send((message, device.clone())).await;
            }
            Lane::Ordered => {
                let _ = self.ordered.send((message, device.clone())).await;
            }
            Lane::Concurrent(
                _,
                _,
                Retry::Once {
                    request_id,
                    idempotency_key: Some(idempotency_key),
                },
            ) => {
                let (request_id, idempotency_key) = (request_id.to_owned(), idempotency_key.to_owned());
                self.dispatch_once(message, request_id, idempotency_key, device).await;
            }
            Lane::Concurrent(read_cost, pane_turn, retry) => {
                let runs_to_the_end = retry == Retry::RunsToTheEnd;
                let permit = self.in_flight.clone().acquire_owned().await.expect("semaphore 不會關閉");
                // 在這裡排隊，順位才會跟收到的順序一致。
                let pane_turn = self.enqueue(pane_turn);
                let shared = self.shared.clone();
                let device = device.clone();
                self.tasks.spawn(async move {
                    let mut pane_turn = pane_turn;
                    if let Some(turn) = pane_turn.as_mut() {
                        turn.wait().await;
                    }
                    let heavy_read = if read_cost == ReadCost::Heavy {
                        Some(shared.heavy_reads.clone().acquire_owned().await.expect("semaphore 不會關閉"))
                    } else {
                        None
                    };
                    let work = async move {
                        let without_herdr = MessageTraits::of(&message).without_herdr;
                        if let Some(reply) = shared.reply(message, &device).await {
                            without_herdr.check_reply(&reply);
                            shared.send(reply).await;
                        }
                        drop(heavy_read);
                        drop(pane_turn);
                        drop(permit);
                    };
                    if runs_to_the_end {
                        tokio::spawn(work);
                    } else {
                        work.await;
                    }
                });
            }
        }
    }

    fn enqueue(&self, pane_turn: message_traits::PaneTurn) -> Option<pane_lock::PaneTurn> {
        let pane_id = match pane_turn {
            message_traits::PaneTurn::None => None,
            message_traits::PaneTurn::Pane(pane_id) => Some(pane_id.to_owned()),
            message_traits::PaneTurn::Question(agent_request_id) | message_traits::PaneTurn::Permission(agent_request_id) => {
                self.shared.agent_answers.typing_pane(agent_request_id)
            }
        };
        pane_id.map(|pane_id| self.pane_locks.enqueue(&pane_id))
    }

    /// 帶識別碼的請求：先回已收到;第一次才執行(連線斷了也做完),重送等第一次的結果。
    async fn dispatch_once(&mut self, message: ClientMessage, request_id: String, idempotency_key: String, device: &Device) {
        if idempotency_key.is_empty() || idempotency_key.len() > MAXIMUM_KEY_LENGTH {
            let reply = error(Some(request_id), ErrorCode::InvalidMessage, "idempotency_key must be 1 to 128 bytes");
            return self.shared.send(reply).await;
        }
        let (completion, pending) = match self.accepted_requests.admit(&device.device_id, &idempotency_key, &message) {
            Admission::Conflict => {
                let reply = error(
                    Some(request_id),
                    ErrorCode::InvalidMessage,
                    "idempotency_key was already used for a different request",
                );
                return self.shared.send(reply).await;
            }
            Admission::Repeated(pending) => (None, pending),
            Admission::Fresh(completion, pending) => (Some(completion), pending),
        };
        let accepted = ServerMessage::RequestAccepted(RequestAccepted {
            request_id: request_id.clone(),
            idempotency_key,
            repeated: completion.is_none(),
        });
        self.shared.send(accepted).await;
        if let Some(completion) = completion {
            let permit = self.in_flight.clone().acquire_owned().await.expect("semaphore 不會關閉");
            let pane_turn = match MessageTraits::of(&message).lane {
                Lane::Concurrent(_, pane_turn, _) => self.enqueue(pane_turn),
                Lane::Handshake | Lane::Ordered | Lane::Terminal => None,
            };
            let shared = self.shared.clone();
            let device = device.clone();
            // 不放進這條連線的 tasks:斷線時不中止，重送才拿得到結果。
            tokio::spawn(async move {
                let mut pane_turn = pane_turn;
                if let Some(turn) = pane_turn.as_mut() {
                    turn.wait().await;
                }
                let without_herdr = MessageTraits::of(&message).without_herdr;
                if let Some(reply) = shared.reply(message, &device).await {
                    without_herdr.check_reply(&reply);
                    completion.finish(&reply);
                }
                drop(pane_turn);
                drop(permit);
            });
        }
        let shared = self.shared.clone();
        self.tasks.spawn(async move {
            shared.send(pending.reply(request_id).await).await;
        });
    }
}

/// 一條連線同時進行的重讀取上限(讀檔案、跑 git／codex)。
const MAXIMUM_HEAVY_READS: usize = 2;

async fn run_ordered_lane(mut connection: ClientConnection, mut queue: mpsc::Receiver<(ClientMessage, Device)>) {
    while let Some((message, device)) = queue.recv().await {
        connection.handle(message, &device).await;
    }
}

async fn run_terminal_lane(mut lane: TerminalLane, mut queue: mpsc::Receiver<(ClientMessage, Device)>) {
    while let Some((message, device)) = queue.recv().await {
        if let ClientMessage::PaneTerminalReplay(request) = message {
            lane.replay(request, device.read_only).await;
            continue;
        }
        let without_herdr = MessageTraits::of(&message).without_herdr;
        // 輸入與關閉沒有回應。
        if let Some(reply) = lane.reply(message, &device).await {
            without_herdr.check_reply(&reply);
            let _ = lane.outbound.send(Outbound::Message(reply)).await;
        }
    }
}

fn text_frame(message: &ServerMessage) -> OutboundFrame {
    OutboundFrame::Text(serde_json::to_string(message).expect("協定訊息可序列化"))
}

/// 權杖被拒時的錯誤訊息與 close frame。
fn rejection(code: ErrorCode) -> (ServerMessage, OutboundFrame) {
    let (close_code, reason, message) = match code {
        ErrorCode::DeviceTokenRevoked => (UNAUTHORIZED_CLOSE_CODE, "device_token_revoked", "device token was revoked"),
        ErrorCode::DeviceTokenInvalid => (UNAUTHORIZED_CLOSE_CODE, "device_token_invalid", "missing or unknown device token"),
        ErrorCode::DevicePendingApproval => (UNAUTHORIZED_CLOSE_CODE, "device_pending_approval", "device token is waiting for approval"),
        _ => (INTERNAL_ERROR_CLOSE_CODE, "internal_error", "host service cannot read its device store"),
    };
    (
        error(None, code, message),
        OutboundFrame::Close {
            code: close_code,
            reason: reason.to_owned(),
        },
    )
}

/// 連線一開始權杖就被拒：送出錯誤訊息後以 close code 關閉。
async fn reject(channel: Channel, code: ErrorCode) {
    let Channel { mut incoming, mut outgoing } = channel;
    let (message, frame) = rejection(code);
    let _ = outgoing.send(text_frame(&message)).await;
    let _ = outgoing.send(frame).await;
    // 等 app 回 close 再斷線;直接斷線會讓 app 收到 TCP reset 而讀不到 close code。
    wait_for_close(&mut incoming).await;
}

/// 不必依序處理的請求用的部分;每個請求一份 clone,彼此並行。
#[derive(Clone)]
struct SharedHandlers {
    /// 中繼配對金鑰(#219)。
    relay: crate::relay::RelayControl,
    agent_setup: crate::agent_setup::AgentSetup,
    herdr_setup: crate::herdr_setup::HerdrSetup,
    herdr_update: crate::herdr_update::HerdrUpdate,
    herdr_version_deadline: crate::HerdrVersionDeadline,
    /// 這條連線的入口(`relay.access` 只給 HTTPS／SSH)。
    transport: crate::connection_transport::ConnectionTransport,
    /// 目前連著的 app 連線(`devices.list` 的 `connected_transports`)。
    live_connections: crate::connection_transport::LiveConnections,
    herdr: HerdrClient,
    herdr_cli: HerdrCli,
    agent_state: HerdrState,
    agent_sessions: ConnectionSessions,
    /// 方案用量(整個主機服務共用節流與上次的值)。
    plan_usage: PlanUsage,
    /// slash.list 的對話紀錄解析快取(整個主機服務共用)。
    slash_transcripts: crate::slash_list::TranscriptCache,
    antigravity_models: crate::antigravity_models::AntigravityModels,
    audit: AuditLog,
    log: crate::service_log::ServiceLog,
    outbound: Outbox,
    /// 續接 session 時找對話紀錄的位置。
    transcript_environment: TranscriptEnvironment,
    files: FileAccessEnvironment,
    host_id: Option<String>,
    host_identity: Option<Arc<crate::host_identity::HostIdentity>>,
    push: PushPlugin,
    service_management: Option<ServiceManagement>,
    devices: DeviceStore,
    /// 新裝置待核准的通知與回答(#205)。
    approvals: crate::device_approval::ApprovalHub,
    /// 撤銷後通知被撤銷裝置的連線。
    revocations: broadcast::Sender<String>,
    /// 撤銷時一併結束該裝置的登入 Shell。
    login_shells: LoginShells,
    /// 這條連線已撤銷自己(device.revoke_self)。
    self_revoked: Arc<AtomicBool>,
    /// Send When Done 佇列;觀察者沒啟動時 None。
    observer: Option<AgentObserver>,
    agent_answers: AgentAnswers,
    /// 這條連線的重讀取名額。
    heavy_reads: Arc<Semaphore>,
    /// `agent.prompt` 的附件要在這個資料夾裡。
    uploads: Option<UploadDirectory>,
}

enum OpenTerminal {
    Herdr(PaneTerminal),
    Source(SourceTerminal),
}

/// 一條連線開著的 Pane 終端機;drop 時子行程收尾。
struct TerminalLane {
    agent_sessions: ConnectionSessions,
    herdr: HerdrClient,
    herdr_cli: HerdrCli,
    audit: AuditLog,
    outbound: Outbox,
    /// 以串流識別碼(開啟請求的 request_id)為 key。
    terminals: HashMap<String, OpenTerminal>,
    terminal_frames: mpsc::Sender<ServerMessage>,
    /// Pane 的 headless model(全主機共用，#202)。
    models: TerminalModels,
    /// 登入 Shell(全主機共用;Shell 由主機服務持有，斷線不結束，#208)。
    login_shells: LoginShells,
    /// 這條連線 attach 中的登入 Shell;連線結束時全部 detach。
    attached_shells: AttachedShells,
}

/// 把重播分塊送出，最後送結束標記。
async fn send_replay(outbound: &Outbox, request_id: String, replay: Replay) {
    let summary = replay.summary;
    let (width, height) = (summary.width as i64, summary.height as i64);
    let mut chunks = 0;
    for (index, bytes) in replay.bytes.chunks(CHUNK_BYTES).enumerate() {
        let chunk = ServerMessage::PaneTerminalReplayChunk(PaneTerminalReplayChunk {
            request_id: request_id.clone(),
            index: index as i64,
            width,
            height,
            bytes: BASE64.encode(bytes),
        });
        if outbound.send(Outbound::Message(chunk)).await.is_err() {
            return;
        }
        chunks += 1;
    }
    let end = ServerMessage::PaneTerminalReplayEnd(PaneTerminalReplayEnd {
        request_id,
        chunks,
        width,
        height,
        history_lines: summary.history_lines as i64,
        cursor_row: summary.cursor_row as i64,
        cursor_column: summary.cursor_column as i64,
        cursor_visible: summary.cursor_visible,
        alt_screen: summary.alt_screen,
        mouse_mode: summary.mouse_mode.to_owned(),
        mouse_encoding: summary.mouse_encoding.to_owned(),
        application_cursor: summary.application_cursor,
        application_keypad: summary.application_keypad,
        bracketed_paste: summary.bracketed_paste,
        focus_reporting: summary.focus_reporting,
        alternate_scroll: summary.alternate_scroll,
        kitty_keyboard_flags: Some(i64::from(summary.kitty_keyboard_flags)),
    });
    let _ = outbound.send(Outbound::Message(end)).await;
}

/// 這條連線 attach 中的登入 Shell(Shell 的 id → 轉送輸出的 task)。drop 時全部 detach，Shell 本身不受影響。
#[derive(Default)]
struct AttachedShells(HashMap<String, JoinHandle<()>>);

impl AttachedShells {
    fn insert(&mut self, shell_id: String, task: JoinHandle<()>) {
        self.0.retain(|_, task| !task.is_finished());
        if let Some(previous) = self.0.insert(shell_id, task) {
            previous.abort();
        }
    }

    fn remove(&mut self, shell_id: &str) {
        if let Some(task) = self.0.remove(shell_id) {
            task.abort();
        }
    }

    fn is_attached(&self, shell_id: &str) -> bool {
        self.0.get(shell_id).is_some_and(|task| !task.is_finished())
    }
}

impl Drop for AttachedShells {
    fn drop(&mut self) {
        for task in self.0.values() {
            task.abort();
        }
    }
}

/// 一條 app 連線中要依序處理的狀態(不是 herdr 的 session)。drop 時結束這條連線的 herdr 訂閱。
struct ClientConnection {
    herdr: HerdrClient,
    agent_state: HerdrState,
    audit: AuditLog,
    outbound: Outbox,
    transcripts: TranscriptSession,
    /// 各訂閱的待送佇列。
    subscription_queues: SubscriptionQueues,
    /// 事件串流識別碼 → 轉送 herdr 事件的 task。
    subscriptions: HashMap<String, JoinHandle<()>>,
    /// herdr 剛接受、等訂閱結果送出後才開始轉送的訂閱。
    accepted_subscription: Option<AcceptedSubscription>,
    agent_sessions: ConnectionSessions,
    accepted_source_changes: Option<(String, tokio::sync::watch::Receiver<()>)>,
    files: FileAccessEnvironment,
    /// 主機取檔：對話紀錄裡 Agent 寫出的路徑與版本快取(在 blocking 執行緒用)。
    file_cache: Arc<std::sync::Mutex<FileAccessCache>>,
    file_pacing: RequestPacing,
    /// 主機取檔最近一次從頭讀的快照。
    file_snapshot: Option<FileSnapshot>,
    /// 家目錄的上傳資料夾;找不到家目錄時不能上傳。
    uploads: Option<UploadDirectory>,
    /// 進行中的上傳，以 upload_id(開始請求的 request_id)為 key;連線結束時一併刪掉暫存檔。
    pending_uploads: HashMap<String, PendingUpload>,
    /// 進行中的資料夾上傳(#174),規則同 `pending_uploads`。
    pending_folder_uploads: HashMap<String, PendingFolderUpload>,
    /// 準備中的資料夾取代,以暫存資料夾為 key;連線結束時一併刪掉。
    folder_replacements: HashMap<String, FolderReplacement>,
    /// 把 queue.changed 轉給這條連線的 task。
    queue_changes: Option<JoinHandle<()>>,
    /// Agent 請求訂閱(權限請求)。
    request_streams: RequestStreams,
    /// 新裝置待核准的訂閱(#205)。
    approval_streams: crate::device_approval::ApprovalStreams,
}

impl Drop for ClientConnection {
    fn drop(&mut self) {
        for forwarding in self.subscriptions.values() {
            forwarding.abort();
        }
        if let Some(queue_changes) = &self.queue_changes {
            queue_changes.abort();
        }
    }
}

impl SharedHandlers {
    async fn send(&self, reply: ServerMessage) {
        let _ = self.outbound.send(Outbound::Message(reply)).await;
    }

    /// 解析並檢查一則訊息(稽核寫入、唯讀、握手);Err 是要回的錯誤。
    fn admit(&self, text: &str, device: &Device, handshaken: bool) -> Result<ClientMessage, Box<ServerMessage>> {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Err(Box::new(error(None, ErrorCode::InvalidMessage, "message is not valid JSON")));
        };
        let request_id = value.get("request_id").and_then(Value::as_str).map(str::to_owned);
        let message = match serde_json::from_value::<ClientMessage>(value.clone()) {
            Ok(message) => message,
            Err(decoding_error) => return Err(Box::new(error(request_id, ErrorCode::InvalidMessage, &decoding_error.to_string()))),
        };
        // `Unrecognized` 不能序列化，序列化失敗就代表帶了較新版本的列舉值。
        if serde_json::to_value(&message).is_err() {
            return Err(Box::new(error(request_id, ErrorCode::InvalidMessage, "message has an unrecognized enum value")));
        }
        let traits = MessageTraits::of(&message);
        if traits.is_write {
            // 只記操作種類與目標;串流輸入不記，允許的上傳分塊改在完成或失敗時記一筆 upload。
            // 登入 Shell 允許的請求不記 write:稽核只記 Shell 的開啟與關閉(login_shell.rs)，被拒的(唯讀裝置)照記。
            let recorded = match traits.write_audit {
                WriteAudit::Every => true,
                WriteAudit::RefusedOnly => device.read_only,
            };
            if request_id.is_some() && recorded {
                self.audit.record(
                    AuditEvent::Write {
                        device_id: device.device_id.clone(),
                        operation: value["type"].as_str().unwrap_or_default().to_owned(),
                        workspace_id: value["workspace_id"].as_str().map(str::to_owned),
                        pane_id: match &message {
                            ClientMessage::PermissionAnswer(answer) => self.agent_sessions.request_pane(&answer.agent_request_id),
                            ClientMessage::QuestionAnswer(answer) => self.agent_sessions.request_pane(&answer.agent_request_id),
                            _ => value["pane_id"].as_str().map(str::to_owned),
                        },
                        arguments: match &message {
                            ClientMessage::AgentStart(start) => start.args.as_deref().map(|args| agent_arguments::flag_names(&start.kind, args)),
                            _ => None,
                        },
                        allowed: !device.read_only,
                    },
                    SystemTime::now(),
                );
            }
            if device.read_only {
                return Err(Box::new(error(request_id, ErrorCode::ReadOnlyDevice, "this device is paired read-only")));
            }
        }
        if traits.hello == Hello::Required && !handshaken {
            return Err(Box::new(error(request_id, ErrorCode::HandshakeRequired, "send hello first")));
        }
        let is_out_of_reach = match &traits.panes {
            PaneScope::None => false,
            PaneScope::HerdrOnly(pane_ids) => pane_ids.iter().any(|pane_id| self.agent_sessions.is_from_source(pane_id)),
            PaneScope::AnySource(pane_id) => !self.agent_sessions.may_see(pane_id),
            PaneScope::Controls(pane_id) => !self.agent_sessions.reads_source_controls() && self.agent_sessions.is_from_source(pane_id),
        };
        if is_out_of_reach {
            return Err(Box::new(act_error(request_id, ActFailure::Unsupported)));
        }
        Ok(message)
    }

    /// Claude 與 Codex 的方案用量;`Ok(Err(_))` 是沒有用量可回報與原因。
    async fn usage_of_pane(
        &self,
        agent: AgentKind,
        pane_id: Option<&str>,
        refresh: Option<bool>,
    ) -> Result<Result<ServedUsage, PlanUsageUnavailableReason>, UsageFailure> {
        self.plan_usage.of_pane(&self.agent_sessions, agent, pane_id, refresh == Some(true)).await
    }

    /// Claude 方案用量:位置只由家目錄與 `CLAUDE_CONFIG_DIR` 決定，app 不能指定路徑。
    fn claude_usage(&self) -> ClaudeUsage {
        ClaudeUsage::new(self.transcript_environment.home.clone())
    }

    /// 並行處理的訊息;hello 與依序通道的訊息不會來這裡。
    async fn reply(&self, message: ClientMessage, device: &Device) -> Option<ServerMessage> {
        let reply = match message {
            ClientMessage::HerdrSetup(request) => {
                let progress = self.herdr_setup.begin().await;
                ServerMessage::HerdrSetupResult(HerdrSetupResult {
                    request_id: request.request_id,
                    phase: progress.phase,
                    herdr_state: crate::herdr_setup::readiness(&self.herdr, &self.herdr_cli).await,
                    failure: progress.failure,
                    // 安裝程式的輸出可能帶主機上的資訊,唯讀裝置只看代碼。
                    detail: progress.detail.filter(|_| !device.read_only),
                })
            }
            ClientMessage::HerdrSetupStatus(request) => {
                let progress = self.herdr_setup.progress();
                ServerMessage::HerdrSetupStatusResult(HerdrSetupStatusResult {
                    request_id: request.request_id,
                    phase: progress.phase,
                    herdr_state: crate::herdr_setup::readiness(&self.herdr, &self.herdr_cli).await,
                    failure: progress.failure,
                    // 安裝程式的輸出可能帶主機上的資訊,唯讀裝置只看代碼。
                    detail: progress.detail.filter(|_| !device.read_only),
                })
            }
            ClientMessage::HerdrUpdateCheck(request) => {
                ServerMessage::HerdrUpdateCheckResult(self.herdr_update.check().await.answer(request.request_id, device.read_only))
            }
            ClientMessage::HerdrUpdate(request) => {
                let now = self.herdr_update.begin().await.reported();
                ServerMessage::HerdrUpdateResult(HerdrUpdateResult {
                    request_id: request.request_id,
                    phase: now.phase,
                    from_version: now.from_version,
                    to_version: now.to_version,
                    failure: now.failure,
                    detail: now.detail,
                    command: now.command,
                })
            }
            ClientMessage::HerdrUpdateStatus(request) => {
                let now = self.herdr_update.progress().reported();
                ServerMessage::HerdrUpdateStatusResult(HerdrUpdateStatusResult {
                    request_id: request.request_id,
                    phase: now.phase,
                    from_version: now.from_version,
                    to_version: now.to_version,
                    failure: now.failure,
                    detail: now.detail.filter(|_| !device.read_only),
                    command: now.command.filter(|_| !device.read_only),
                })
            }
            ClientMessage::AdeStatus(request) => ServerMessage::AdeStatusResult(AdeStatusResult {
                request_id: request.request_id,
                ades: self.agent_sessions.ades().await,
            }),
            ClientMessage::AgentSourceProjects(request) => {
                let request_id = request.request_id.clone();
                creation_reply(
                    request_id,
                    self.source_creation().projects(request).await,
                    ServerMessage::AgentSourceProjectsResult,
                )
            }
            ClientMessage::AgentSourceCreateOptions(request) => {
                let request_id = request.request_id.clone();
                creation_reply(
                    request_id,
                    self.source_creation().options(request).await,
                    ServerMessage::AgentSourceCreateOptionsResult,
                )
            }
            ClientMessage::AgentSourceAddProject(request) => {
                let request_id = request.request_id.clone();
                creation_reply(
                    request_id,
                    self.source_creation().add_project(request).await,
                    ServerMessage::AgentSourceAddProjectResult,
                )
            }
            ClientMessage::AgentSourceCreate(request) => {
                let request_id = request.request_id.clone();
                let key = request_key(&device.device_id, Some(&request.idempotency_key));
                match (crate::source_creation::requested(&request), key) {
                    (Some(new), Some(key)) => {
                        let created = self.source_creation().create(request, new, &key).await;
                        creation_reply(request_id, created, ServerMessage::AgentSourceCreateResult)
                    }
                    (None, _) => error(
                        Some(request_id),
                        ErrorCode::InvalidMessage,
                        "give exactly one of chat, project, bot and bot_group",
                    ),
                    (_, None) => error(Some(request_id), ErrorCode::InternalError, "cannot create a request key"),
                }
            }
            ClientMessage::AgentsList(request) => self.agents_list(request.request_id).await,
            ClientMessage::PaneSendKeys(request) => self.pane_send_keys(request).await,
            ClientMessage::PaneSendText(request) => self.pane_send_text(request).await,
            ClientMessage::PaneRead(request) => pane_screen::read(&self.herdr, request).await,
            ClientMessage::PaneScreenState(request) => {
                crate::screen_preview::handle(&self.herdr, &self.agent_state, &self.transcript_environment, request).await
            }
            ClientMessage::AgentControls(request) if self.agent_sessions.is_from_source(&request.pane_id) => {
                let request_id = request.request_id.clone();
                match self.source_controls().read(request).await {
                    Ok(result) => ServerMessage::AgentControlsResult(result),
                    Err(failure) => act_error(Some(request_id), failure),
                }
            }
            ClientMessage::AgentControls(request) => crate::agent_controls::handle(&self.herdr, &self.agent_state, &self.transcript_environment, request).await,
            ClientMessage::AgentControlsSwitch(request) if request.control == AgentSwitchControl::Unrecognized => {
                error(Some(request.request_id), ErrorCode::InvalidMessage, "unknown control")
            }
            ClientMessage::AgentControlsSwitch(request) if self.agent_sessions.is_from_source(&request.pane_id) => {
                let request_id = request.request_id.clone();
                match self.source_controls().switch(request).await {
                    Ok(result) => ServerMessage::AgentControlsSwitchResult(result),
                    Err(failure) => act_error(Some(request_id), failure),
                }
            }
            ClientMessage::AgentControlsSwitch(request) => {
                crate::agent_controls_switch::handle(&self.herdr, &self.agent_state, &self.transcript_environment, request).await
            }
            ClientMessage::AgentStop(request) if self.agent_sessions.is_from_source(&request.pane_id) => self.source_stop(request).await,
            ClientMessage::AgentStop(request) => crate::agent_stop::handle(&self.agent_state, &self.transcript_environment, request).await,
            ClientMessage::AgentBackground(request) if self.agent_sessions.is_from_source(&request.pane_id) => {
                ServerMessage::AgentBackgroundResult(AgentBackgroundResult {
                    request_id: request.request_id,
                    can_stop_one: false,
                    agents: Vec::new(),
                })
            }
            ClientMessage::AgentBackground(request) => crate::agent_stop::list(&self.agent_state, &self.transcript_environment, request).await,
            ClientMessage::PaneReportPresence(request) => crate::pane_presence::report(&self.herdr, request).await,
            ClientMessage::SessionsList(request) => self.sessions_list(request).await,
            ClientMessage::AgentLaunchOptions(request) => self.launch_options(request).await,
            ClientMessage::GitStatus(request) => self.git_status(request).await,
            ClientMessage::GitDiff(request) => self.git_diff(request).await,
            ClientMessage::PermissionAnswer(request) => self.permission_answer(request, device).await,
            ClientMessage::DeviceApprovalAnswer(request) => self.approvals.answer(request, device).await,
            ClientMessage::QuestionAnswer(request) => self.question_answer(request, device).await,
            ClientMessage::QueueList(request) => self.queue_list(request),
            ClientMessage::QueueAdd(request) => self.queue_add(request),
            ClientMessage::QueueRemove(request) => self.queue_remove(request),
            ClientMessage::QueueReorder(request) => self.queue_reorder(request),
            ClientMessage::AgentPrompt(request) if self.agent_sessions.is_from_source(&request.pane_id) => self.source_prompt(request, device).await,
            ClientMessage::AgentPrompt(request) => self.agent_prompt(request).await,
            ClientMessage::DirectoryList(request) => self.directory_list(request).await,
            ClientMessage::FilesRoots(request) => {
                let FilesLocation { state_directory, home } = FilesLocation::of(&self.files);
                blocking(move || files_api::roots(request.request_id, &state_directory, home.as_deref())).await
            }
            ClientMessage::FilesMove(request) => {
                let transfer = Transfer {
                    mode: files_transfer::Mode::Move,
                    request_id: request.request_id,
                    paths: request.paths,
                    destination_directory: request.destination_directory,
                    on_conflict: request.on_conflict,
                };
                self.files_transfer(transfer, device).await
            }
            ClientMessage::FilesCopy(request) => {
                let transfer = Transfer {
                    mode: files_transfer::Mode::Copy,
                    request_id: request.request_id,
                    paths: request.paths,
                    destination_directory: request.destination_directory,
                    on_conflict: request.on_conflict,
                };
                self.files_transfer(transfer, device).await
            }
            ClientMessage::FilesList(request) => {
                let scope = FilesLocation::of(&self.files);
                blocking(move || crate::files_list::list(&scope.load(), request)).await
            }
            ClientMessage::FilesDownload(request) => self.files_download(request, device).await,
            message @ (ClientMessage::FilesDelete(_) | ClientMessage::FilesRename(_)) => {
                let scope = FilesLocation::of(&self.files);
                let (audit, device_id) = (self.audit.clone(), device.device_id.clone());
                blocking(move || crate::files_mutate::handle(message, &scope.load(), &audit, &device_id)).await
            }
            ClientMessage::FilesTextRead(request) => crate::files_text::handle_read(request, &self.files.state_directory, self.files.home.as_deref()).await,
            ClientMessage::FilesTextWrite(request) => {
                crate::files_text::handle_write(request, &self.files.state_directory, self.files.home.as_deref(), &self.audit, &device.device_id).await
            }
            ClientMessage::SlashList(request) => self.slash_list(request).await,
            message @ (ClientMessage::RelayStatus(_) | ClientMessage::RelayInstall(_) | ClientMessage::RelayRemove(_) | ClientMessage::RelayAccess(_)) => {
                crate::relay::messages::handle(&self.relay, self.transport, &self.devices, &self.audit, &self.log, message, device).await
            }
            ClientMessage::PushStatus(request) => push_reply(request.request_id, self.push.status(&request.device_id).await, PushState::status_result),
            ClientMessage::PushInstall(request) => {
                let outcome = self.push.pair(&request.device_id, &request.pairing).await;
                // 記下這支裝置的推播裝置 id:之後有新裝置待核准、它不在線時，用它找推播配對(#205)。
                if outcome.is_ok() {
                    self.remember_push_device(device, Some(request.device_id.clone())).await;
                }
                push_reply(request.request_id, outcome, PushState::paired_result)
            }
            ClientMessage::PushUpdateMuted(request) => {
                let outcome = self
                    .push
                    .update_muted(&request.device_id, request.muted, request.include_preview, request.notify_shell_done)
                    .await;
                if outcome.is_ok() {
                    self.remember_push_device(device, Some(request.device_id.clone())).await;
                }
                push_reply(request.request_id, outcome, PushState::muted_result)
            }
            ClientMessage::PushRemove(request) => {
                let outcome = self.push.unpair(&request.device_id).await;
                if outcome.is_ok() {
                    self.remember_push_device(device, None).await;
                }
                push_reply(request.request_id, outcome, PushState::unpaired_result)
            }
            ClientMessage::UsageCodex(request) => {
                let pane = request.pane_id.as_deref();
                let outcome = self.usage_of_pane(AgentKind::Codex, pane, request.refresh).await;
                match outcome {
                    Ok(Err(reason)) => plan_usage::codex_none(request.request_id, reason),
                    Ok(Ok(served)) => plan_usage::codex_reply(request.request_id, Ok(served)),
                    Err(failure) => plan_usage::codex_reply(request.request_id, Err(failure)),
                }
            }
            ClientMessage::UsageClaude(request) => {
                let pane = request.pane_id.as_deref();
                let outcome = self.usage_of_pane(AgentKind::Claude, pane, request.refresh).await;
                match outcome {
                    Ok(Err(reason)) => plan_usage::claude_none(request.request_id, reason),
                    Ok(Ok(served)) => plan_usage::claude_reply(request.request_id, Ok(served)),
                    Err(failure) => plan_usage::claude_reply(request.request_id, Err(failure)),
                }
            }
            message @ (ClientMessage::UsageSessionContext(_)
            | ClientMessage::ClaudeUsageStatus(_)
            | ClientMessage::ClaudeUsageInstall(_)
            | ClientMessage::ClaudeUsageRemove(_)) => self.claude_usage().handle(message).await,
            message @ (ClientMessage::UsageAntigravity(_)
            | ClientMessage::AntigravityUsageStatus(_)
            | ClientMessage::AntigravityUsageInstall(_)
            | ClientMessage::AntigravityUsageRemove(_)) => {
                let antigravity = AntigravityUsage::new(self.transcript_environment.home.clone());
                if matches!(message, ClientMessage::UsageAntigravity(_)) {
                    self.plan_usage.notify_antigravity(antigravity.notification_readings());
                }
                antigravity.handle(message).await
            }
            message @ (ClientMessage::YouShouldKnowRead(_)
            | ClientMessage::YouShouldKnowAddKnown(_)
            | ClientMessage::YouShouldKnowRemoveKnown(_)
            | ClientMessage::YouShouldKnowKnewIt(_)
            | ClientMessage::YouShouldKnowDismiss(_)
            | ClientMessage::YouShouldKnowLearnMore(_)
            | ClientMessage::YouShouldKnowRestore(_)) => {
                crate::you_should_know::YouShouldKnow::new(self.transcript_environment.home.clone())
                    .handle(message)
                    .await
            }
            message @ (ClientMessage::AgentIntegrationStatus(_) | ClientMessage::AgentIntegrationInstall(_) | ClientMessage::AgentIntegrationRestore(_)) => {
                crate::agent_integration::AgentIntegration::new(self.herdr_cli.clone(), self.transcript_environment.home.clone())
                    .handle(message)
                    .await
            }
            message @ (ClientMessage::AgentActivationStatus(_)
            | ClientMessage::AgentActivationEnable(_)
            | ClientMessage::AgentActivationDisable(_)
            | ClientMessage::AgentActivationRegister(_)) => self.agent_setup.handle(message, device, &self.devices).await,
            message @ (ClientMessage::CodexPaneTitleStatus(_) | ClientMessage::CodexPaneTitleInstall(_) | ClientMessage::CodexPaneTitleRestore(_)) => {
                crate::codex_title_setting::CodexTitleSetting::new(&self.transcript_environment).handle(message)
            }
            message @ (ClientMessage::AgentsInstalled(_) | ClientMessage::ModelCatalogRead(_)) => {
                crate::host_probe::HostProbe::new(&self.transcript_environment).handle(message)
            }
            message @ (ClientMessage::ClaudeHooksStatus(_) | ClientMessage::ClaudeHooksInstall(_) | ClientMessage::ClaudeHooksRemove(_)) => {
                crate::claude_hooks::ClaudeHooks::new(&self.transcript_environment).handle(message).await
            }
            message @ (ClientMessage::AntigravityHooksStatus(_) | ClientMessage::AntigravityHooksInstall(_) | ClientMessage::AntigravityHooksRemove(_)) => {
                crate::antigravity_hooks::AntigravityHooks::new(self.transcript_environment.home.clone())
                    .handle(message)
                    .await
            }
            ClientMessage::HerdrThemeRead(request) => crate::herdr_theme::handle_read(&self.transcript_environment, request),
            message @ (ClientMessage::ThemeReferenceStatus(_) | ClientMessage::ThemeReferenceInstall(_) | ClientMessage::ThemeReferenceRemove(_)) => {
                crate::herdr_theme::ThemeReference::new(&self.transcript_environment).handle(message)
            }
            message @ (ClientMessage::CodexLauncherStatus(_) | ClientMessage::CodexLauncherInstall(_) | ClientMessage::CodexLauncherRemove(_)) => {
                crate::codex_launcher::CodexLauncher::new(&self.transcript_environment).handle(message)
            }
            message @ ClientMessage::AuthorizedKeyRestore(_) => crate::authorized_key::AuthorizedKeyRestore::new(&self.transcript_environment).handle(message),
            ClientMessage::DeviceRevokeSelf(request) => {
                self.device_revoke_self(request.request_id, device).await;
                return None;
            }
            ClientMessage::PushTest(request) => {
                push_test_reply(request.request_id, self.push.send_test(&request.device_id, request.host_name.as_deref()).await)
            }
            ClientMessage::WorkspaceCreate(request) => structure_operations::workspace_create(&self.herdr, request).await,
            ClientMessage::WorkspaceRename(request) => structure_operations::workspace_rename(&self.herdr, request).await,
            ClientMessage::TabRename(request) => structure_operations::tab_rename(&self.herdr, request).await,
            ClientMessage::TabCreate(request) => structure_operations::tab_create(&self.herdr, request).await,
            ClientMessage::TabClose(request) => structure_operations::tab_close(&self.agent_state, request).await,
            ClientMessage::WorkspaceClose(request) => structure_operations::workspace_close(&self.agent_state, request).await,
            ClientMessage::WorktreeCreate(request) => structure_operations::worktree_create(&self.herdr, request).await,
            ClientMessage::AgentStart(request) => {
                let launch = structure_operations::LaunchSources {
                    transcripts: &self.transcript_environment,
                    antigravity: &self.antigravity_models,
                };
                structure_operations::agent_start(&self.herdr, request, &launch, &self.files.state_directory).await
            }
            ClientMessage::HostServiceStatus(request) => {
                remote_management::status(self.service_management.clone(), request.request_id, || self.agent_sessions.agents_working()).await
            }
            ClientMessage::HostServiceUpdate(request) => {
                remote_management::update(self.service_management.clone(), request.request_id, || self.agent_sessions.agents_working()).await
            }
            ClientMessage::HostServiceSetAutoUpdate(request) => {
                remote_management::set_auto_update(self.service_management.clone(), request.request_id, request.enabled).await
            }
            ClientMessage::HostServiceSetChannel(request) => {
                remote_management::set_channel(self.service_management.clone(), request.request_id, request.channel).await
            }
            ClientMessage::DevicesList(request) => self.devices_list(request.request_id, device).await,
            ClientMessage::DevicesRevoke(request) => self.devices_revoke(request.request_id, request.device_id, device).await,
            ClientMessage::Hello(_)
            | ClientMessage::TranscriptLocate(_)
            | ClientMessage::TranscriptWindow(_)
            | ClientMessage::TranscriptFollow(_)
            | ClientMessage::TranscriptUnfollow(_)
            | ClientMessage::TranscriptPreviews(_)
            | ClientMessage::TranscriptSubagent(_)
            | ClientMessage::TranscriptWorkflow(_)
            | ClientMessage::TranscriptWorkflowRun(_)
            | ClientMessage::TranscriptDelegation(_)
            | ClientMessage::ConversationOpen(_)
            | ClientMessage::ConversationOlder(_)
            | ClientMessage::ConversationClose(_)
            | ClientMessage::ConversationPreviews(_)
            | ClientMessage::ConversationSubagent(_)
            | ClientMessage::ConversationAway(_)
            | ClientMessage::ConversationToolOutput(_)
            | ClientMessage::ConversationRunningOutput(_)
            | ClientMessage::EventsSubscribe(_)
            | ClientMessage::EventsUnsubscribe(_)
            | ClientMessage::AgentRequestsSubscribe(_)
            | ClientMessage::AgentRequestsUnsubscribe(_)
            | ClientMessage::PaneTerminalOpen(_)
            | ClientMessage::PaneTerminalInput(_)
            | ClientMessage::PaneTerminalResize(_)
            | ClientMessage::PaneTerminalScroll(_)
            | ClientMessage::PaneTerminalClose(_)
            | ClientMessage::PaneTerminalReplay(_)
            | ClientMessage::ShellOpen(_)
            | ClientMessage::ShellAttach(_)
            | ClientMessage::ShellDetach(_)
            | ClientMessage::ShellInput(_)
            | ClientMessage::ShellResize(_)
            | ClientMessage::ShellClose(_)
            | ClientMessage::ShellList(_)
            | ClientMessage::FileStat(_)
            | ClientMessage::FileRead(_)
            | ClientMessage::FileUploadStart(_)
            | ClientMessage::FileUploadChunk(_)
            | ClientMessage::FolderUploadStart(_)
            | ClientMessage::FolderUploadChunk(_)
            | ClientMessage::FolderReplaceStart(_)
            | ClientMessage::FolderReplaceFinish(_)
            | ClientMessage::FilesMkdir(_)
            | ClientMessage::DeviceApprovalsSubscribe(_) => return None,
        };
        Some(reply)
    }
}

impl ClientConnection {
    async fn handle(&mut self, message: ClientMessage, device: &Device) {
        let without_herdr = MessageTraits::of(&message).without_herdr;
        // Pane 終端機的輸入與關閉沒有回應。
        if let Some(reply) = self.reply(message, device).await {
            without_herdr.check_reply(&reply);
            let _ = self.outbound.send(Outbound::Message(reply)).await;
        }
        // 訂閱結果送出後才開始轉送，事件不會比結果早到。
        if let Some(accepted) = self.accepted_subscription.take() {
            self.start_forwarding(accepted);
        }
        if let Some((stream_id, changes)) = self.accepted_source_changes.take() {
            let forwarding = forward_source_changes(stream_id.clone(), changes, self.subscription_queues.open());
            self.subscriptions.insert(stream_id, tokio::spawn(forwarding));
        }
        self.request_streams.start_accepted();
        self.approval_streams.start_accepted();
    }

    /// 依序通道的訊息;其他訊息不會來這裡。
    async fn reply(&mut self, message: ClientMessage, device: &Device) -> Option<ServerMessage> {
        let reply = match message {
            ClientMessage::TranscriptLocate(request) => self.transcript_locate(request).await,
            ClientMessage::TranscriptWindow(request) => self.transcripts.window(request).await,
            ClientMessage::TranscriptFollow(request) => self.transcripts.follow(request).await,
            ClientMessage::TranscriptUnfollow(request) => self.transcripts.unfollow(request),
            ClientMessage::TranscriptPreviews(request) => self.transcripts.previews(request).await,
            ClientMessage::TranscriptSubagent(request) => self.transcripts.subagent(request).await,
            ClientMessage::TranscriptWorkflow(request) => self.transcripts.workflow(request).await,
            ClientMessage::TranscriptWorkflowRun(request) => self.transcripts.workflow_run(request).await,
            ClientMessage::TranscriptDelegation(request) => self.transcripts.delegation(request).await,
            ClientMessage::ConversationOpen(request) => return self.transcripts.conversation_open(request).await,
            ClientMessage::ConversationOlder(request) => return self.transcripts.conversation_older(request).await,
            ClientMessage::ConversationClose(request) => self.transcripts.conversation_close(request),
            ClientMessage::ConversationPreviews(request) => return self.transcripts.conversation_previews(request).await,
            ClientMessage::ConversationSubagent(request) => self.transcripts.conversation_subagent(request).await,
            ClientMessage::ConversationAway(request) => self.transcripts.conversation_away(request).await,
            ClientMessage::ConversationToolOutput(request) => self.transcripts.conversation_tool_output(request).await,
            ClientMessage::ConversationRunningOutput(request) => self.transcripts.conversation_running_output(request).await,
            ClientMessage::EventsSubscribe(request) => self.events_subscribe(request).await,
            ClientMessage::EventsUnsubscribe(request) => {
                if let Some(forwarding) = self.subscriptions.remove(&request.stream_id) {
                    forwarding.abort();
                }
                ServerMessage::EventsUnsubscribeResult(EventsUnsubscribeResult {
                    request_id: request.request_id,
                })
            }
            ClientMessage::AgentRequestsSubscribe(request) => self.request_streams.subscribe(request, !device.read_only),
            ClientMessage::AgentRequestsUnsubscribe(request) => self.request_streams.unsubscribe(request),
            ClientMessage::DeviceApprovalsSubscribe(request) => self.approval_streams.subscribe(request, device).await,
            ClientMessage::FileStat(request) => self.file_stat(request, device).await,
            ClientMessage::FileRead(request) => self.file_read(request, device).await,
            ClientMessage::FileUploadStart(request) => self.upload_start(request, device).await,
            ClientMessage::FileUploadChunk(request) => self.upload_chunk(request, device).await,
            ClientMessage::FolderUploadStart(request) => self.folder_upload_start(request, device).await,
            ClientMessage::FolderUploadChunk(request) => self.folder_upload_chunk(request, device).await,
            ClientMessage::FilesMkdir(request) => {
                let scope = FilesLocation::of(&self.files);
                let (audit, device_id) = (self.audit.clone(), device.device_id.clone());
                let landing = self.landing(&request.path);
                blocking(move || crate::files_mutate::make_folder(request, &scope.load(), &audit, &device_id, landing.as_deref())).await
            }
            ClientMessage::FolderReplaceStart(request) => self.folder_replace_start(request, device).await,
            ClientMessage::FolderReplaceFinish(request) => self.folder_replace_finish(request, device).await,
            _ => return None,
        };
        Some(reply)
    }
}

impl SharedHandlers {
    async fn rename_device(&self, device: &Device, name: String) {
        let (devices, device_id) = (self.devices.clone(), device.device_id.clone());
        if let Err(error) = blocking(move || devices.rename(&device_id, &name)).await {
            self.log.record(&format!("cannot rename the device: {error}"));
        }
    }

    async fn remember_accepts_sources(&self, device: &Device, accepts: bool) {
        let (devices, device_id) = (self.devices.clone(), device.device_id.clone());
        if let Err(error) = blocking(move || devices.set_accepts_agent_sources(&device_id, accepts)).await {
            self.log.record(&format!("cannot record what the app accepts: {error}"));
        }
    }

    /// 記下(或清掉)發出請求的裝置的推播裝置 id;存不了只寫服務 log。
    async fn remember_push_device(&self, device: &Device, push_device_id: Option<String>) {
        let devices = self.devices.clone();
        let device_id = device.device_id.clone();
        if let Err(error) = blocking(move || devices.set_push_device(&device_id, push_device_id.as_deref())).await {
            self.log.record(&format!("cannot record the push device: {error}"));
        }
    }

    /// 已配對(未撤銷)的裝置，不含權杖。
    async fn devices_list(&self, request_id: String, requester: &Device) -> ServerMessage {
        let devices = self.devices.clone();
        let stored_devices = match blocking(move || devices.devices()).await {
            Ok(stored_devices) => stored_devices,
            Err(storage_error) => {
                return error(
                    Some(request_id),
                    ErrorCode::InternalError,
                    &format!("cannot read device store: {storage_error}"),
                );
            }
        };
        let paired_devices = stored_devices
            .into_iter()
            .filter(|stored| stored.revoked_at.is_none() && stored.approval == crate::device_store::Approval::Approved)
            .map(|stored| PairedDevice {
                current: stored.device_id == requester.device_id,
                name: stored.name,
                read_only: stored.read_only,
                paired_at: rfc3339(stored.paired_at),
                last_connected_at: stored.last_connected_at.map(rfc3339),
                authorized_transport: stored.authorized_transport.map(|transport| transport.as_str().to_owned()),
                connected_transports: Some(
                    self.live_connections
                        .transports_of(&stored.device_id)
                        .into_iter()
                        .map(|transport| transport.as_str().to_owned())
                        .collect(),
                ),
                device_id: stored.device_id,
            })
            .collect();
        ServerMessage::DevicesListResult(DevicesListResult {
            request_id,
            devices: paired_devices,
        })
    }

    /// 撤銷發出請求的裝置自己(同 `POST /v1/revoke`，唯讀裝置也可以):回結果後以 1000 關閉這條連線，同裝置其他連線以 4401 關閉。
    async fn device_revoke_self(&self, request_id: String, device: &Device) {
        let revoked = revoke_own_token(
            &self.devices,
            &self.revocations,
            &self.login_shells,
            &self.audit,
            &self.log,
            &device.device_id,
            || {
                self.self_revoked.store(true, Ordering::Release);
            },
        )
        .await;
        let reply = match revoked {
            Ok(()) => {
                // 撤銷的 app 金鑰立刻從房間清單移除(ADR-0032),先於回覆。
                self.relay.publish_app_keys().await;
                // 撤銷的裝置不再算啟用中的裝置;它是最後一支就還原(#378)。
                self.agent_setup.reconcile_in_background(&self.devices);
                self.send(ServerMessage::DeviceRevokeSelfResult(DeviceRevokeSelfResult {
                    request_id,
                    device_id: device.device_id.clone(),
                }))
                .await;
                let _ = self
                    .outbound
                    .send(Outbound::Close(OutboundFrame::Close {
                        code: SELF_REVOKED_CLOSE_CODE,
                        reason: SELF_REVOKED_CLOSE_REASON.to_owned(),
                    }))
                    .await;
                return;
            }
            Err(RevokeFailure::UnknownDevice) => error(Some(request_id), ErrorCode::DeviceTokenInvalid, "missing or unknown device token"),
            Err(RevokeFailure::Storage(storage_error)) => error(
                Some(request_id),
                ErrorCode::InternalError,
                &format!("cannot update device store: {storage_error}"),
            ),
        };
        self.send(reply).await;
    }

    /// 撤銷指定裝置，並通知它開著的連線主動以 4401 關閉。
    async fn devices_revoke(&self, request_id: String, device_id: String, requester: &Device) -> ServerMessage {
        if device_id == requester.device_id {
            return error(
                Some(request_id),
                ErrorCode::InvalidMessage,
                "a device cannot revoke itself with devices.revoke; use device.revoke_self or POST /v1/revoke",
            );
        }
        let devices = self.devices.clone();
        let target_device_id = device_id.clone();
        match blocking(move || devices.revoke_reporting(&target_device_id, SystemTime::now())).await {
            Ok((_, cancelled_pending)) => {
                if cancelled_pending {
                    self.approvals.cancelled(&device_id);
                }
                self.login_shells.close_all(&device_id, DEVICE_REVOKED);
                let _ = self.revocations.send(device_id.clone());
                // 撤銷的 app 金鑰立刻從房間清單移除(ADR-0032)。
                self.relay.publish_app_keys().await;
                // 待核准的請求從沒啟用過 Agent,不必對帳(也不拖慢結果,核准端先收到結果再收到 closed)。
                if !cancelled_pending {
                    self.agent_setup.reconcile_in_background(&self.devices);
                }
                self.audit.record(
                    AuditEvent::Revoked {
                        device_id: device_id.clone(),
                        by: RevokedBy::App,
                        by_device_id: Some(requester.device_id.clone()),
                    },
                    SystemTime::now(),
                );
                ServerMessage::DevicesRevokeResult(DevicesRevokeResult { request_id, device_id })
            }
            Err(RevokeFailure::UnknownDevice) => error(Some(request_id), ErrorCode::DeviceUnknown, "no paired device has this id"),
            Err(RevokeFailure::Storage(storage_error)) => error(
                Some(request_id),
                ErrorCode::InternalError,
                &format!("cannot update device store: {storage_error}"),
            ),
        }
    }
}

impl TerminalLane {
    /// 終端機通道的訊息;其他訊息不會來這裡。輸入、調整尺寸、捲動與關閉沒有回應。
    async fn reply(&mut self, message: ClientMessage, device: &Device) -> Option<ServerMessage> {
        let reply = match message {
            ClientMessage::PaneTerminalOpen(request) => self.open_terminal(request, device),
            ClientMessage::PaneTerminalInput(input) => {
                if input.bytes.len() > pane_terminal::MAX_INPUT_BASE64_LENGTH {
                    return Some(error(None, ErrorCode::InvalidMessage, "terminal input is larger than 64 KiB"));
                }
                match self.terminals.get_mut(&input.stream_id)? {
                    OpenTerminal::Herdr(terminal) => terminal.input(input.bytes).await,
                    OpenTerminal::Source(terminal) => match BASE64.decode(&input.bytes) {
                        Ok(bytes) => terminal.input(bytes),
                        Err(_) => return Some(error(None, ErrorCode::InvalidMessage, "terminal input is not base64")),
                    },
                }
                return None;
            }
            ClientMessage::PaneTerminalResize(resize) => {
                if !pane_terminal::is_valid_size(resize.columns, resize.rows) {
                    return Some(error(None, ErrorCode::InvalidMessage, "terminal size is out of range"));
                }
                match self.terminals.get_mut(&resize.stream_id)? {
                    OpenTerminal::Herdr(terminal) => terminal.resize(resize.columns, resize.rows).await,
                    OpenTerminal::Source(terminal) => terminal.resize(cells(resize.columns), cells(resize.rows)),
                }
                return None;
            }
            ClientMessage::PaneTerminalScroll(scroll) => {
                let direction = match scroll.direction {
                    TerminalScrollDirection::Up => "up",
                    TerminalScrollDirection::Down => "down",
                    TerminalScrollDirection::Unrecognized => unreachable!("{UNRECOGNIZED_VALUE_REJECTED}"),
                };
                let source = match scroll.source {
                    Some(TerminalScrollSource::PageKey) => "page_key",
                    Some(TerminalScrollSource::Wheel) | None => "wheel",
                    Some(TerminalScrollSource::Unrecognized) => unreachable!("{UNRECOGNIZED_VALUE_REJECTED}"),
                };
                match self.terminals.get_mut(&scroll.stream_id)? {
                    OpenTerminal::Herdr(terminal) => terminal.scroll(direction, scroll.lines, scroll.column, scroll.row, source).await,
                    OpenTerminal::Source(terminal) => terminal.scroll(TerminalScroll {
                        is_up: direction == "up",
                        lines: cells(scroll.lines),
                        column: cells(scroll.column),
                        row: cells(scroll.row),
                        is_page_key: source == "page_key",
                    }),
                }
                return None;
            }
            ClientMessage::PaneTerminalClose(close) => {
                // drop:關閉 stdin(control 等同 release)並結束子行程。
                self.terminals.remove(&close.stream_id);
                return None;
            }
            ClientMessage::ShellOpen(request) => return self.shell_open(request, device).await,
            ClientMessage::ShellAttach(request) => return self.shell_attach(request, device).await,
            ClientMessage::ShellDetach(detach) => {
                self.attached_shells.remove(&detach.shell_id);
                return None;
            }
            ClientMessage::ShellInput(input) => {
                if input.bytes.len() > pane_terminal::MAX_INPUT_BASE64_LENGTH {
                    return Some(error(None, ErrorCode::InvalidMessage, "shell input is larger than 64 KiB"));
                }
                let Ok(bytes) = BASE64.decode(&input.bytes) else {
                    return Some(error(None, ErrorCode::InvalidMessage, "shell input is not base64"));
                };
                // 這條連線沒有 attach 的 shell 不收輸入。
                if self.attached_shells.is_attached(&input.shell_id) {
                    let _ = self.login_shells.input(&device.device_id, &input.shell_id, bytes);
                }
                return None;
            }
            ClientMessage::ShellResize(resize) => {
                if !pane_terminal::is_valid_size(resize.columns, resize.rows) {
                    return Some(error(None, ErrorCode::InvalidMessage, "terminal size is out of range"));
                }
                if self.attached_shells.is_attached(&resize.shell_id) {
                    let _ = self
                        .login_shells
                        .resize(&device.device_id, &resize.shell_id, resize.columns as usize, resize.rows as usize);
                }
                return None;
            }
            ClientMessage::ShellClose(request) => match self.login_shells.close(&device.device_id, &request.shell_id) {
                Ok(()) => ServerMessage::ShellCloseResult(ShellCloseResult {
                    request_id: request.request_id,
                }),
                Err(NotFound) => shell_not_found(request.request_id),
            },
            ClientMessage::ShellList(request) => ServerMessage::ShellListResult(ShellListResult {
                request_id: request.request_id,
                shells: self
                    .login_shells
                    .list(&device.device_id)
                    .into_iter()
                    .map(|shell| ShellInfo {
                        shell_id: shell.shell_id,
                        opened_at: rfc3339(shell.opened_at),
                        attached: shell.attached,
                        columns: shell.columns as i64,
                        rows: shell.rows as i64,
                    })
                    .collect(),
            }),
            _ => return None,
        };
        Some(reply)
    }

    /// 重播(#202):歷史、畫面、游標與輸入模式分成 64 KiB 的塊依序送出，最後送結束標記。
    /// 組重播前先讀完 herdr 的 scrollback 補進 model 的歷史(#408,best-effort,失敗就用 model 已有的);
    /// 翻頁要幾秒,所以放在獨立 task,不卡住這條連線的終端機輸入。
    async fn replay(&self, request: PaneTerminalReplay, read_only: bool) {
        let request_id = request.request_id;
        if self.agent_sessions.is_from_source(&request.target) {
            let (sessions, outbound, access) = (self.agent_sessions.clone(), self.outbound.clone(), terminal_access(read_only));
            tokio::spawn(async move {
                match sessions.read_terminal(&request.target, access).await {
                    Ok(replay) => send_replay(&outbound, request_id, replay).await,
                    Err(failure) => _ = outbound.send(Outbound::Message(act_error(Some(request_id), failure))).await,
                }
            });
            return;
        }
        if !pane_terminal::is_valid_target(&request.target) || self.models.history_state(&request.target).is_none() {
            let message = error(
                Some(request_id),
                ErrorCode::InvalidMessage,
                "no terminal model for this target: open the pane terminal first",
            );
            let _ = self.outbound.send(Outbound::Message(message)).await;
            return;
        }
        let (herdr, models, outbound) = (self.herdr.clone(), self.models.clone(), self.outbound.clone());
        tokio::spawn(async move {
            crate::scrollback::ensure_history(Arc::new(herdr), &models, &request.target).await;
            let replay = models.replay(&request.target);
            let Some(replay) = replay else {
                let message = error(
                    Some(request_id),
                    ErrorCode::InvalidMessage,
                    "no terminal model for this target: open the pane terminal first",
                );
                let _ = outbound.send(Outbound::Message(message)).await;
                return;
            };
            send_replay(&outbound, request_id, replay).await;
        });
    }

    /// 開登入 Shell(#208):由主機服務持有;這條連線就是第一個 attach 者。回應先送，輸出才開始轉送。
    async fn shell_open(&mut self, request: ShellOpen, device: &Device) -> Option<ServerMessage> {
        let request_id = request.request_id;
        if !pane_terminal::is_valid_size(request.columns, request.rows) {
            return Some(error(Some(request_id), ErrorCode::InvalidMessage, "terminal size is out of range"));
        }
        let attachment = match self.login_shells.open(&device.device_id, request.columns as usize, request.rows as usize) {
            Ok(attachment) => attachment,
            Err(OpenFailure::LimitReached) => {
                return Some(error(
                    Some(request_id),
                    ErrorCode::ShellLimitReached,
                    &format!("this device already has {} login shells", crate::login_shell::MAXIMUM_SHELLS_PER_DEVICE),
                ));
            }
            Err(OpenFailure::Revoked) => return Some(error(Some(request_id), ErrorCode::DeviceTokenRevoked, "device token was revoked")),
            Err(OpenFailure::Spawn(message)) => {
                return Some(error(
                    Some(request_id),
                    ErrorCode::InternalError,
                    &format!("cannot start the login shell: {message}"),
                ));
            }
        };
        let result = ServerMessage::ShellOpenResult(ShellOpenResult {
            request_id,
            shell_id: attachment.shell_id.clone(),
        });
        let _ = self.outbound.send(Outbound::Message(result)).await;
        self.forward_shell(attachment);
        None
    }

    /// 接上登入 Shell:attach.result、重播、之後的輸出依序送出，中間不漏不重。
    async fn shell_attach(&mut self, request: ShellAttach, device: &Device) -> Option<ServerMessage> {
        let request_id = request.request_id;
        let size = match (request.columns, request.rows) {
            (Some(columns), Some(rows)) if pane_terminal::is_valid_size(columns, rows) => Some((columns as usize, rows as usize)),
            (None, None) => None,
            _ => return Some(error(Some(request_id), ErrorCode::InvalidMessage, "give both columns and rows, within range")),
        };
        let (replay, attachment) = match self.login_shells.attach(&device.device_id, &request.shell_id, size) {
            Ok(attached) => attached,
            Err(NotFound) => return Some(shell_not_found(request_id)),
        };
        // 這條連線先前對同一個 shell 的 attach 換成這一次。
        self.attached_shells.remove(&request.shell_id);
        let result = ServerMessage::ShellAttachResult(ShellAttachResult {
            request_id: request_id.clone(),
            shell_id: request.shell_id,
        });
        let _ = self.outbound.send(Outbound::Message(result)).await;
        send_replay(&self.outbound, request_id, replay).await;
        self.forward_shell(attachment);
        None
    }

    /// 把 Shell 的事件轉成訊息送給這條連線;Shell 結束或 app 收得太慢時結束轉送(attach 隨 task 結束而放開)。
    fn forward_shell(&mut self, attachment: Attachment) {
        let Attachment { shell_id, mut events, guard } = attachment;
        let outbound = self.outbound.clone();
        let id = shell_id.clone();
        let task = tokio::spawn(async move {
            let _guard = guard;
            loop {
                let (message, last) = match events.recv().await {
                    Ok(ShellEvent::Output(bytes)) => (
                        ServerMessage::ShellOutput(ShellOutput {
                            shell_id: id.clone(),
                            bytes: BASE64.encode(&bytes),
                        }),
                        false,
                    ),
                    Ok(ShellEvent::InputModes(modes)) => (
                        ServerMessage::ShellInputModes(ShellInputModes {
                            shell_id: id.clone(),
                            application_cursor: modes.application_cursor,
                            application_keypad: modes.application_keypad,
                            kitty_keyboard_flags: i64::from(modes.kitty_keyboard_flags),
                            bracketed_paste: modes.bracketed_paste,
                            mouse_mode: modes.mouse_mode.to_owned(),
                            mouse_encoding: modes.mouse_encoding.to_owned(),
                            focus_reporting: modes.focus_reporting,
                            alternate_scroll: modes.alternate_scroll,
                            alt_screen: modes.alt_screen,
                        }),
                        false,
                    ),
                    Ok(ShellEvent::Closed { reason, exit_code }) => (
                        ServerMessage::ShellClosed(ShellClosed {
                            shell_id: id.clone(),
                            reason: reason.to_owned(),
                            exit_code,
                        }),
                        true,
                    ),
                    Err(broadcast::error::RecvError::Lagged(_)) => (
                        ServerMessage::ShellDetached(ShellDetached {
                            shell_id: id.clone(),
                            reason: "too_slow".to_owned(),
                        }),
                        true,
                    ),
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if outbound.send(Outbound::Message(message)).await.is_err() || last {
                    return;
                }
            }
        });
        self.attached_shells.insert(shell_id, task);
    }

    /// 以子行程執行 herdr;唯讀裝置用 observe(只能看)。
    fn open_terminal(&mut self, request: PaneTerminalOpen, device: &Device) -> ServerMessage {
        let request_id = request.request_id.clone();
        if !pane_terminal::is_valid_target(&request.target) || !pane_terminal::is_valid_size(request.columns, request.rows) {
            return error(Some(request_id), ErrorCode::InvalidMessage, "invalid terminal target or size");
        }
        if self.terminals.contains_key(&request_id) {
            return error(Some(request_id), ErrorCode::InvalidMessage, "stream is already open");
        }
        let observe = device.read_only;
        let terminal = if self.agent_sessions.is_from_source(&request.target) {
            if let Err(failure) = self.agent_sessions.check_terminal(&request.target) {
                return act_error(Some(request_id), failure);
            }
            OpenTerminal::Source(SourceTerminal::open(
                self.agent_sessions.clone(),
                request.target.clone(),
                request_id.clone(),
                terminal_access(observe),
                Viewport {
                    size: (cells(request.columns), cells(request.rows)),
                    is_user_opened: request.takeover == Some(true) || request.user_opened == Some(true),
                },
                self.terminal_frames.clone(),
            ))
        } else {
            match PaneTerminal::spawn(&self.herdr_cli, &request, observe, self.terminal_frames.clone(), self.models.clone()) {
                Ok(terminal) => OpenTerminal::Herdr(terminal),
                Err(spawn_error) => return error(Some(request_id), ErrorCode::HerdrUnavailable, &format!("cannot run herdr: {spawn_error}")),
            }
        };
        if !observe {
            // 接上 Pane 是寫入類操作(會改 Pane 尺寸、可能接管):記一筆，不記之後的按鍵。
            self.audit.record(
                AuditEvent::Write {
                    device_id: device.device_id.clone(),
                    operation: "pane.terminal.open".to_owned(),
                    workspace_id: None,
                    pane_id: Some(request.target.clone()),
                    arguments: None,
                    allowed: true,
                },
                SystemTime::now(),
            );
        }
        self.terminals.insert(request_id.clone(), terminal);
        ServerMessage::PaneTerminalOpenResult(PaneTerminalOpenResult {
            request_id: request_id.clone(),
            stream_id: request_id,
            read_only: observe,
        })
    }
}

fn terminal_access(read_only: bool) -> TerminalAccess {
    if read_only { TerminalAccess::View } else { TerminalAccess::Control }
}

fn shell_not_found(request_id: String) -> ServerMessage {
    error(Some(request_id), ErrorCode::ShellNotFound, "no such login shell")
}

impl SharedHandlers {
    /// `files.move`／`files.copy`(#302):邏輯與逐項稽核在 `files_transfer`。
    async fn files_transfer(&self, transfer: Transfer, device: &Device) -> ServerMessage {
        let scope = FilesLocation::of(&self.files);
        let (audit, device_id) = (self.audit.clone(), device.device_id.clone());
        blocking(move || files_transfer::handle(transfer, &scope.load(), &audit, &device_id)).await
    }

    fn queue_list(&self, request: QueueList) -> ServerMessage {
        let Some(observer) = &self.observer else {
            return observer_missing(request.request_id);
        };
        let mut queues = observer.list(request.pane_id.as_deref());
        queues.retain(|queue| self.agent_sessions.may_see(&queue.pane_id));
        ServerMessage::QueueListResult(QueueListResult {
            queues,
            request_id: request.request_id,
        })
    }

    fn queue_add(&self, request: QueueAdd) -> ServerMessage {
        let Some(observer) = &self.observer else {
            return observer_missing(request.request_id);
        };
        if !pane_terminal::is_valid_target(&request.pane_id) || request.text.len() > MAXIMUM_PROMPT_BYTES {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                &format!("invalid pane_id or text larger than {} KiB", MAXIMUM_PROMPT_BYTES / 1024),
            );
        }
        if self.agent_sessions.is_from_source(&request.pane_id)
            && let Err(failure) = self.agent_sessions.check_send(&request.pane_id, &request.expected_session)
        {
            return act_error(Some(request.request_id), failure);
        }
        match observer.add(&request.pane_id, request.text, request.expected_session) {
            Ok(item_id) => ServerMessage::QueueAddResult(QueueAddResult {
                request_id: request.request_id,
                item_id,
            }),
            Err(failure) => queue_error(request.request_id, failure),
        }
    }

    fn queue_remove(&self, request: QueueRemove) -> ServerMessage {
        let Some(observer) = &self.observer else {
            return observer_missing(request.request_id);
        };
        match observer.remove(&request.pane_id, &request.item_id) {
            Ok(()) => ServerMessage::QueueRemoveResult(QueueRemoveResult {
                request_id: request.request_id,
            }),
            Err(failure) => queue_error(request.request_id, failure),
        }
    }

    fn queue_reorder(&self, request: QueueReorder) -> ServerMessage {
        let Some(observer) = &self.observer else {
            return observer_missing(request.request_id);
        };
        match observer.reorder(&request.pane_id, &request.item_ids) {
            Ok(()) => ServerMessage::QueueReorderResult(QueueReorderResult {
                request_id: request.request_id,
            }),
            Err(failure) => queue_error(request.request_id, failure),
        }
    }

    /// 新增聊天可選的模型與推理強度(#413);取不到清單的 Agent 回 unsupported。
    async fn launch_options(&self, request: crate::protocol::AgentLaunchOptions) -> ServerMessage {
        let launcher = crate::launch_options::Launcher::from_kind(&request.kind);
        let options = match launcher {
            Some(launcher) => {
                let process_sets_effort = std::env::var_os("CLAUDE_CODE_EFFORT_LEVEL").is_some_and(|value| !value.is_empty());
                crate::launch_options::read(launcher, &self.transcript_environment, &self.antigravity_models, process_sets_effort).await
            }
            None => None,
        };
        let environment = self.transcript_environment.clone();
        let state_directory = self.files.state_directory.clone();
        let permission_modes = blocking(move || crate::launch_options::permission_modes(launcher?, &environment, &state_directory)).await;
        ServerMessage::AgentLaunchOptionsResult(crate::launch_options::reply(
            request.request_id,
            request.kind,
            launcher,
            options,
            permission_modes,
        ))
    }

    /// 過去的 session(在 blocking 執行緒讀檔):帶 cwd 列那個資料夾的,省略 cwd 列整台主機的(#412)。
    async fn sessions_list(&self, request: SessionsList) -> ServerMessage {
        let environment = self.transcript_environment.clone();
        let mut running_unknown = None;
        let sessions = match request.cwd {
            Some(cwd) => {
                let Some(agent_kind) = request.agent_kind else {
                    return error(Some(request.request_id), ErrorCode::InvalidMessage, "agent_kind is required with cwd");
                };
                if !Path::new(&cwd).is_absolute() {
                    return error(Some(request.request_id), ErrorCode::InvalidMessage, "cwd must be an absolute path");
                }
                blocking(move || session_history::list(&environment, &cwd, agent_kind)).await
            }
            None => {
                // 有來源暫時讀不到時降級:它的不排除、照常列出,並以 running_unknown 告知 app
                let (running, unknown) = self.agent_sessions.running_sessions().await;
                running_unknown = unknown.then_some(true);
                blocking(move || session_history::list_all(&environment, request.agent_kind, &running)).await
            }
        };
        ServerMessage::SessionsListResult(SessionsListResult {
            request_id: request.request_id,
            sessions,
            running_unknown,
        })
    }

    /// git.status／git.diff 只讀各來源目前回報的 Agent 工作目錄。Err 是要回的錯誤。
    async fn reported_working_directory(&self, request_id: &str, cwd: &str) -> Result<PathBuf, Box<ServerMessage>> {
        let folders = self.agent_sessions.working_folders().await;
        let rules = FileAccessRules {
            home: self.files.home.clone(),
            excluded_directories: vec![self.files.state_directory.clone()],
            ..FileAccessRules::default()
        };
        if folders.herdr.iter().any(|folder| folder == cwd) || (folders.sources.iter().any(|folder| folder == cwd) && rules.allows_working_directory(cwd)) {
            return Ok(PathBuf::from(cwd));
        }
        Err(Box::new(match folders.herdr_failure {
            Some(failure) if folders.sources.is_empty() => herdr_error(request_id.to_owned(), SNAPSHOT_METHOD, failure),
            _ => error(
                Some(request_id.to_owned()),
                ErrorCode::CwdNotAllowed,
                "cwd is not the working directory of a reported agent",
            ),
        }))
    }

    async fn git_status(&self, request: GitStatus) -> ServerMessage {
        let cwd = match self.reported_working_directory(&request.request_id, &request.cwd).await {
            Ok(cwd) => cwd,
            Err(reply) => return *reply,
        };
        let state = self.files.state_directory.clone();
        match blocking(move || git_changes::status(&cwd, &state)).await {
            Ok(changes) => ServerMessage::GitStatusResult(GitStatusResult {
                request_id: request.request_id,
                branch: changes.branch,
                files: changes.files,
                incomplete: changes.is_incomplete.then_some(true),
            }),
            Err(failure) => git_error(request.request_id, failure),
        }
    }

    async fn git_diff(&self, request: GitDiff) -> ServerMessage {
        let cwd = match self.reported_working_directory(&request.request_id, &request.cwd).await {
            Ok(cwd) => cwd,
            Err(reply) => return *reply,
        };
        let only = request.path.clone();
        let state = self.files.state_directory.clone();
        match blocking(move || git_changes::diff(&cwd, only.as_deref(), &state)).await {
            Ok(diffs) => ServerMessage::GitDiffResult(GitDiffResult {
                request_id: request.request_id,
                files: diffs.files,
                truncated: diffs.truncated,
                incomplete: diffs.is_incomplete.then_some(true),
            }),
            Err(failure) => git_error(request.request_id, failure),
        }
    }

    async fn pane_send_text(&self, request: PaneSendText) -> ServerMessage {
        if self.agent_sessions.is_from_source(&request.pane_id) {
            let written = self
                .write_source_terminal(
                    &request.request_id,
                    &request.pane_id,
                    request.expected_session.as_deref(),
                    request.expected_screen.is_some(),
                    TerminalInput::Text(request.text),
                )
                .await;
            return match written {
                Ok(outcome) => ServerMessage::PaneSendTextResult(PaneSendTextResult {
                    request_id: request.request_id,
                    outcome: Some(outcome),
                }),
                Err(reply) => *reply,
            };
        }
        if let Err(failure) = pane_guard::check(
            &self.agent_state,
            &request.pane_id,
            request.expected_session.as_deref(),
            request.expected_screen.as_deref(),
        )
        .await
        {
            return guard_error(request.request_id, failure);
        }
        let params = json!({"pane_id": request.pane_id, "text": request.text});
        match self.herdr.request("pane.send_text", params).await {
            Ok(_) => ServerMessage::PaneSendTextResult(PaneSendTextResult {
                request_id: request.request_id,
                outcome: None,
            }),
            Err(failure) => change_error(request.request_id, "pane.send_text", failure),
        }
    }

    async fn write_source_terminal(
        &self,
        request_id: &str,
        pane_id: &str,
        expected_session: Option<&str>,
        expects_screen: bool,
        input: TerminalInput,
    ) -> Result<AgentActionOutcome, Box<ServerMessage>> {
        let invalid = |message: &str| Box::new(error(Some(request_id.to_owned()), ErrorCode::InvalidMessage, message));
        if expects_screen {
            return Err(invalid("expected_screen does not apply to this agent"));
        }
        if matches!(&input, TerminalInput::Text(text) if text.len() > MAXIMUM_PROMPT_BYTES) {
            return Err(invalid("text is larger than 64 KiB"));
        }
        let written = self.agent_sessions.write_terminal(pane_id, expected_session, input).await;
        written
            .map(action_outcome)
            .map_err(|failure| Box::new(act_error(Some(request_id.to_owned()), failure)))
    }

    async fn source_prompt(&self, request: AgentPrompt, device: &Device) -> ServerMessage {
        if request.expected_screen.is_some() {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "expected_screen does not apply to this agent",
            );
        }
        let Some(key) = request_key(&device.device_id, request.idempotency_key.as_deref()) else {
            return error(Some(request.request_id), ErrorCode::InternalError, "cannot create a request key");
        };
        let paths = request.attachments.unwrap_or_default();
        let action = if paths.is_empty() {
            Action::Send { text: request.text }
        } else {
            let stored = |path: &String| self.uploads.as_ref()?.stored_file(path);
            let Some(attachments) = paths.iter().map(stored).collect() else {
                return error(
                    Some(request.request_id),
                    ErrorCode::InvalidMessage,
                    "attachments must be files uploaded with file.upload that are still on this host",
                );
            };
            Action::SendAttached {
                text: request.text,
                attachments,
            }
        };
        match self
            .agent_sessions
            .act(&request.pane_id, request.expected_session.as_deref(), action, &key)
            .await
        {
            Ok(outcome) => ServerMessage::AgentPromptResult(AgentPromptResult {
                request_id: request.request_id,
                delivery: None,
                submit_confirmed: None,
                enter_sent: None,
                outcome: Some(action_outcome(outcome)),
            }),
            Err(failure) => act_error(Some(request.request_id), failure),
        }
    }

    fn source_creation(&self) -> SourceCreation<'_> {
        SourceCreation {
            sessions: &self.agent_sessions,
            home: self.transcript_environment.home.as_deref(),
            state_directory: &self.files.state_directory,
        }
    }

    fn source_controls(&self) -> SourceControls<'_> {
        SourceControls {
            sessions: &self.agent_sessions,
            environment: &self.transcript_environment,
            state_directory: &self.files.state_directory,
        }
    }

    async fn source_stop(&self, request: AgentStop) -> ServerMessage {
        if request.target != AgentStopTarget::Turn {
            return act_error(Some(request.request_id), ActFailure::Unsupported);
        }
        let Some(key) = request_key("", None) else {
            return error(Some(request.request_id), ErrorCode::InternalError, "cannot create a request key");
        };
        match self
            .agent_sessions
            .act(&request.pane_id, request.expected_session.as_deref(), Action::Stop, &key)
            .await
        {
            Ok(outcome) => ServerMessage::AgentStopResult(AgentStopResult {
                request_id: request.request_id,
                target: request.target,
                outcome: match outcome {
                    Outcome::Confirmed | Outcome::StoppedWith(_) => AgentStopOutcome::Stopped,
                    Outcome::Accepted => AgentStopOutcome::Accepted,
                    Outcome::Unproven => AgentStopOutcome::NotStopped,
                },
                background_agents: None,
                background_shells: None,
                leaves_shells: None,
                is_left_on_agent: None,
                stopped_background: match outcome {
                    Outcome::StoppedWith(work) => Some(work.to_protocol()),
                    _ => None,
                },
            }),
            Err(failure) => act_error(Some(request.request_id), failure),
        }
    }

    async fn agent_prompt(&self, request: AgentPrompt) -> ServerMessage {
        if request.attachments.as_ref().is_some_and(|paths| !paths.is_empty()) {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "attachments does not apply to this agent");
        }
        if let Err(failure) = pane_guard::check(
            &self.agent_state,
            &request.pane_id,
            request.expected_session.as_deref(),
            request.expected_screen.as_deref(),
        )
        .await
        {
            return guard_error(request.request_id, failure);
        }
        match herdr_prompt::submit(
            &self.agent_state,
            &request.pane_id,
            &request.text,
            request.expected_session.as_deref(),
            request.wait,
        )
        .await
        {
            Ok(submitted) => ServerMessage::AgentPromptResult(AgentPromptResult {
                request_id: request.request_id,
                delivery: submitted.delivery,
                submit_confirmed: submitted.submit_confirmed,
                enter_sent: submitted.enter_sent,
                outcome: None,
            }),
            Err(failure) => change_error(request.request_id, "agent.prompt", failure),
        }
    }
}

impl ClientConnection {
    /// 開 herdr 訂閱;herdr 接受後先回結果，再開始轉送事件(順序不會顛倒)。
    async fn events_subscribe(&mut self, request: EventsSubscribe) -> ServerMessage {
        if self.subscriptions.contains_key(&request.stream_id) {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "stream_id is already used on this connection",
            );
        }
        let is_source_change = |subscription: &crate::protocol::EventSubscription| subscription.event == AGENT_SOURCES_CHANGED;
        if self.agent_sessions.accepts_sources() && request.subscriptions.iter().any(is_source_change) {
            if !request.subscriptions.iter().all(is_source_change) {
                return error(
                    Some(request.request_id),
                    ErrorCode::InvalidMessage,
                    "agent_sources.changed needs a stream of its own",
                );
            }
            self.accepted_source_changes = Some((request.stream_id.clone(), self.agent_sessions.source_changes()));
            return ServerMessage::EventsSubscribeResult(EventsSubscribeResult {
                request_id: request.request_id,
                stream_id: request.stream_id,
            });
        }
        let subscriptions: Vec<Value> = request
            .subscriptions
            .iter()
            .map(|subscription| match &subscription.pane_id {
                Some(pane_id) => json!({"type": subscription.event, "pane_id": pane_id}),
                None => json!({"type": subscription.event}),
            })
            .collect();
        // 先開始收 session 改變,訂閱成立前後的那次才不會漏。
        let session_changes = self.agent_state.session_changes();
        let wanted = subscriptions.clone();
        let subscription = match self.herdr.subscribe(json!({"subscriptions": subscriptions})).await {
            Ok(subscription) => subscription,
            Err(failure) => return herdr_error(request.request_id, "events.subscribe", failure),
        };
        self.accepted_subscription = Some(AcceptedSubscription {
            stream_id: request.stream_id.clone(),
            subscription,
            wanted,
            session_changes,
        });
        ServerMessage::EventsSubscribeResult(EventsSubscribeResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
        })
    }

    /// 轉送 herdr 事件;herdr 結束訂閱時送 `events.ended`(失敗時帶錯誤碼)。
    /// app 跟不上而超過這個訂閱的待送上限時，丟掉待送的一般事件、以 events_lost 結束，app 重新訂閱並對帳。
    fn start_forwarding(&mut self, accepted: AcceptedSubscription) {
        let AcceptedSubscription {
            stream_id,
            mut subscription,
            wanted,
            mut session_changes,
        } = accepted;
        let queue = self.subscription_queues.open();
        let forwarded_stream_id = stream_id.clone();
        let forwarding = tokio::spawn(async move {
            let mut ended = EventsEnded {
                stream_id: forwarded_stream_id.clone(),
                code: None,
                message: None,
                herdr_code: None,
            };
            loop {
                // 讀一行不能被中途取消:同一個 future 等到讀完,期間順便轉送 session 改變。
                let next = subscription.next_event();
                tokio::pin!(next);
                let read = loop {
                    tokio::select! {
                        read = &mut next => break read,
                        pane_id = next_session_change(&mut session_changes) => {
                            if let Some(event) = session_changed_event(&wanted, &pane_id) {
                                queue.offer(&ServerMessage::SubscribedEvent(SubscribedEvent {
                                    stream_id: forwarded_stream_id.clone(),
                                    event: event.to_owned(),
                                    pane_id: Some(pane_id),
                                }), false);
                            }
                        }
                    }
                };
                match read {
                    Ok(Some(event)) => {
                        let forwarded = ServerMessage::SubscribedEvent(SubscribedEvent {
                            stream_id: forwarded_stream_id.clone(),
                            event: event["event"].as_str().unwrap_or_default().to_owned(),
                            // 有些事件的 pane id 在 data 頂層，有些包在 pane 物件內。
                            pane_id: event["data"]["pane_id"]
                                .as_str()
                                .or_else(|| event["data"]["pane"]["pane_id"].as_str())
                                .map(str::to_owned),
                        });
                        if queue.offer(&forwarded, is_waiting_for_answer(&event)) == Offered::Overflowed {
                            ended.code = Some(ErrorCode::HerdrError);
                            ended.message = Some(SUBSCRIBER_FELL_BEHIND.to_owned());
                            ended.herdr_code = Some(EVENTS_LOST.to_owned());
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(HerdrFailure::Herdr { code, message }) => {
                        ended.code = Some(ErrorCode::HerdrError);
                        ended.message = Some(message);
                        ended.herdr_code = Some(code);
                        break;
                    }
                    Err(HerdrFailure::Unreachable(message) | HerdrFailure::Unavailable(message) | HerdrFailure::UnexpectedResponse(message)) => {
                        ended.code = Some(ErrorCode::HerdrUnavailable);
                        ended.message = Some(message);
                        break;
                    }
                }
            }
            queue.offer(&ServerMessage::EventsEnded(ended), true);
        });
        self.subscriptions.insert(stream_id, forwarding);
    }

    /// 主機取檔的規則:各來源目前回報的工作目錄、這條連線定位過的對話紀錄與主機服務的環境。
    /// herdr 讀不到、又沒有其他來源回報資料夾時照舊回錯誤。
    async fn file_access_rules(&self) -> Result<FileAccessRules, HerdrFailure> {
        let folders = self.agent_sessions.working_folders().await;
        if let Some(failure) = folders.herdr_failure
            && folders.sources.is_empty()
        {
            return Err(failure);
        }
        Ok(FileAccessRules {
            working_directories: folders.herdr.iter().chain(&folders.sources).map(PathBuf::from).collect(),
            home: self.files.home.clone(),
            temporary_directories: self.files.temporary_directory.iter().cloned().collect(),
            transcripts: self.transcripts.located_paths(),
            excluded_directories: vec![self.files.state_directory.clone()],
        })
    }

    /// 套用存取規則並開檔(在 blocking 執行緒);超過頻率上限時先等。
    async fn locate_file(&mut self, path: &str, purpose: Purpose) -> Result<Located, HerdrFailure> {
        let delay = self.file_pacing.delay_for(std::time::Instant::now());
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let rules = self.file_access_rules().await?;
        let cache = self.file_cache.clone();
        let path = path.to_owned();
        Ok(blocking(move || {
            let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            host_files::locate(&path, &rules, &mut cache, purpose)
        })
        .await)
    }

    fn audit_file_access(&self, device: &Device, operation: &'static str, path: &str, result: String, size: Option<u64>) {
        self.audit.record(
            AuditEvent::FileAccess {
                device_id: device.device_id.clone(),
                operation,
                path: path.to_owned(),
                result,
                size,
            },
            SystemTime::now(),
        );
    }
}

impl SharedHandlers {
    /// `files.download`(#299):每塊獨立檢查範圍;第一塊與失敗記稽核(不含內容),中間的塊不記以免洗版。
    async fn files_download(&self, request: crate::protocol::FilesDownload, device: &Device) -> ServerMessage {
        let location = FilesLocation::of(&self.files);
        let (path, offset, request_id) = (request.path.clone(), request.offset, request.request_id.clone());
        let outcome = blocking(move || crate::files_download::read_chunk(&location.load(), &request)).await;
        match outcome {
            Ok(result) => {
                if offset == 0 {
                    self.audit_files(device, "download", path, "ok".to_owned(), Some(result.size as u64));
                }
                ServerMessage::FilesDownloadResult(result)
            }
            Err(failure) => {
                self.audit_files(device, "download", path, files_api::code_name(failure.code), None);
                ServerMessage::ErrorMessage(files_api::sized_error(request_id, failure.code, failure.message, failure.size))
            }
        }
    }

    fn audit_files(&self, device: &Device, action: &'static str, path: String, result: String, size: Option<u64>) {
        files_api::record_action(&self.audit, &device.device_id, action, path, None, result, size);
    }
}

impl SharedHandlers {
    /// 只回子資料夾名稱;排除與 symlink 規則在 `directory_list`。
    async fn directory_list(&self, request: DirectoryList) -> ServerMessage {
        let path = request.path.clone();
        let state_directory = self.files.state_directory.clone();
        let include_files = request.include_files.unwrap_or(false);
        match blocking(move || directory_list::list(&path, &state_directory, include_files)).await {
            Ok(listing) => ServerMessage::DirectoryListResult(DirectoryListResult {
                request_id: request.request_id,
                path: request.path,
                directories: listing.directories,
                truncated: listing.truncated,
                entries: listing.entries.map(|entries| {
                    entries
                        .into_iter()
                        .map(|entry| DirectoryEntry {
                            name: entry.name,
                            is_directory: entry.is_directory,
                            size: entry.size.and_then(|size| i64::try_from(size).ok()),
                            modified_at: entry.modified_at.and_then(|millis| i64::try_from(millis).ok()),
                            is_symlink: entry.is_symlink.then_some(true),
                        })
                        .collect()
                }),
            }),
            Err(ListError::InvalidPath) => error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "path must be an absolute path without . or .. segments",
            ),
            Err(ListError::NotFound) => error(
                Some(request.request_id),
                ErrorCode::DirectoryNotFound,
                "path is not an existing folder on this host",
            ),
            Err(ListError::NotAllowed) => error(
                Some(request.request_id),
                ErrorCode::DirectoryNotAllowed,
                "this folder is excluded from browsing",
            ),
            Err(ListError::Unreadable) => error(Some(request.request_id), ErrorCode::DirectoryUnreadable, "cannot read this folder"),
        }
    }

    /// Claude 的 slash 清單:讀 `CLAUDE_CONFIG_DIR`(沒設就是家目錄 `files.home` 底下的 `.claude`),規則在 `slash_list`。
    /// 帶 `pane_id` 時,專案資料夾與對話紀錄取自那個對話(herdr snapshot 或其他來源的清單;app 不能指定路徑)。
    async fn slash_list(&self, request: crate::protocol::SlashList) -> ServerMessage {
        let home = self.files.home.clone();
        let claude_config_dir = self.transcript_environment.claude_config_dir.clone();
        let codex_home = self.transcript_environment.codex_home.clone();
        let state_directory = self.files.state_directory.clone();
        let cache = self.slash_transcripts.clone();
        // 只有新版 app(帶 per_agent)才依 Pane 的 Agent 回自己的清單;舊版 app 不認得 prefix,一律照舊回 Claude 的清單。
        let per_agent = request.per_agent == Some(true);
        let context = match &request.pane_id {
            Some(pane_id) => {
                let mut context = match self.slash_context(pane_id).await {
                    Ok(context) => context,
                    Err(failure) => return act_error(Some(request.request_id), failure),
                };
                if !per_agent {
                    context.agent = crate::slash_list::Agent::Claude;
                }
                context
            }
            None => crate::slash_list::Context::default(),
        };
        let agent = context.agent;
        let listing = blocking(move || {
            crate::slash_list::list(
                home.as_deref(),
                claude_config_dir.as_deref(),
                codex_home.as_deref(),
                &state_directory,
                &context,
                &cache,
            )
        })
        .await;
        ServerMessage::SlashListResult(crate::protocol::SlashListResult {
            request_id: request.request_id,
            commands: listing.commands,
            disabled_plugins: listing.disabled_plugins,
            truncated: listing.truncated,
            agent: per_agent.then(|| agent.wire_name().to_owned()),
        })
    }

    /// 這個對話的 Agent、專案資料夾與(Claude 才有的)對話紀錄;herdr 的 pane 不在 snapshot 或讀不到 snapshot 時什麼都沒有。
    async fn slash_context(&self, pane_id: &str) -> Result<crate::slash_list::Context, ActFailure> {
        if self.agent_sessions.is_from_source(pane_id) {
            let listed = self.agent_sessions.listed(pane_id)?;
            let kind = listed.agent.as_deref().and_then(AgentKind::from_source);
            if !listed.runs_here || !matches!(kind, Some(AgentKind::Claude | AgentKind::Codex | AgentKind::Antigravity)) {
                return Err(ActFailure::Unsupported);
            }
            return Ok(self.slash_context_of(kind, listed.cwd, listed.agent_session_id));
        }
        let Ok(snapshot) = self.agent_state.snapshot().await else {
            return Ok(crate::slash_list::Context::default());
        };
        let Some(agent) = snapshot.agents.iter().find(|agent| agent.pane_id.as_deref().unwrap_or_default() == pane_id) else {
            return Ok(crate::slash_list::Context::default());
        };
        let kind = agent.agent.as_deref().and_then(AgentKind::from_herdr);
        let session = agent.complete_session().filter(|session| session.kind == "id");
        Ok(self.slash_context_of(kind, agent.cwd.clone(), session.map(|session| session.value)))
    }

    fn slash_context_of(&self, kind: Option<AgentKind>, cwd: Option<String>, session_id: Option<String>) -> crate::slash_list::Context {
        // Windows 的 UNC 路徑一讀就會對外送認證。
        let cwd = cwd.filter(|cwd| crate::host_files::is_absolute_form(cwd));
        let transcript = session_id.filter(|_| kind == Some(AgentKind::Claude)).and_then(|value| {
            let info = AgentSessionInfo {
                agent: "claude".to_owned(),
                cwd: cwd.clone().unwrap_or_default(),
                kind: "id".to_owned(),
                value,
            };
            crate::transcript::locate(&self.transcript_environment, &info).ok()
        });
        crate::slash_list::Context {
            agent: match kind {
                Some(AgentKind::Codex) => crate::slash_list::Agent::Codex,
                Some(AgentKind::Antigravity) => crate::slash_list::Agent::Antigravity,
                _ => crate::slash_list::Agent::Claude,
            },
            project: cwd.map(PathBuf::from),
            transcript,
        }
    }
}

impl ClientConnection {
    async fn file_stat(&mut self, request: FileStat, device: &Device) -> ServerMessage {
        let located = match self.locate_file(&request.path, Purpose::Status).await {
            Ok(located) => located,
            Err(failure) => return herdr_error(request.request_id, SNAPSHOT_METHOD, failure),
        };
        self.audit_file_access(device, "file.stat", &request.path, status_name(located.status()), located.size());
        let can_download = match located.status() {
            FileStatus::File | FileStatus::TooLarge => {
                let (location, path) = (FilesLocation::of(&self.files), request.path);
                Some(blocking(move || crate::files_download::can_download(&location.load(), &path)).await)
            }
            _ => None,
        };
        ServerMessage::FileStatResult(FileStatResult {
            request_id: request.request_id,
            status: located.status(),
            version: located.version().map(str::to_owned),
            size: located.size().map(|size| size as i64),
            can_download,
        })
    }

    /// 從頭讀或還沒有這個版本的快照時重新檢查並建快照;之後的分塊從快照讀。
    async fn file_read(&mut self, request: FileRead, device: &Device) -> ServerMessage {
        let (Ok(offset), Ok(length)) = (u64::try_from(request.offset), u64::try_from(request.length)) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "offset and length must not be negative");
        };
        let reusable = self
            .file_snapshot
            .as_ref()
            .is_some_and(|snapshot| offset > 0 && snapshot.path == request.path && snapshot.version == request.version);
        if !reusable {
            let located = match self.locate_file(&request.path, Purpose::Contents).await {
                Ok(located) => located,
                Err(failure) => return herdr_error(request.request_id, SNAPSHOT_METHOD, failure),
            };
            let (contents, version) = match located {
                Located::File { contents, version, .. } => (contents.unwrap_or_default(), version),
                Located::Unavailable { status, size } => {
                    self.audit_file_access(device, "file.read", &request.path, status_name(status), size);
                    return ServerMessage::FileReadResult(FileReadResult {
                        request_id: request.request_id,
                        status,
                        size: size.map(|size| size as i64),
                        offset: None,
                        bytes: None,
                    });
                }
            };
            let changed = version != request.version;
            let result = if changed { "changed".to_owned() } else { status_name(FileStatus::File) };
            self.audit_file_access(device, "file.read", &request.path, result, Some(contents.len() as u64));
            self.file_snapshot = Some(FileSnapshot {
                path: request.path.clone(),
                version,
                contents,
            });
            if changed {
                return error(Some(request.request_id), ErrorCode::FileChanged, "file changed since its status was read");
            }
        }
        let snapshot = self.file_snapshot.as_ref().expect("剛建好或可沿用的快照");
        ServerMessage::FileReadResult(FileReadResult {
            request_id: request.request_id,
            status: FileStatus::File,
            size: None,
            offset: Some(offset as i64),
            bytes: Some(BASE64.encode(snapshot.chunk(offset, length))),
        })
    }

    async fn upload_start(&mut self, request: FileUploadStart, device: &Device) -> ServerMessage {
        let Some(uploads) = self.uploads.clone() else {
            return error(
                Some(request.request_id),
                ErrorCode::InternalError,
                "host service cannot find the home directory",
            );
        };
        let Ok(size) = u64::try_from(request.size) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "size must not be negative");
        };
        let extension = request.extension.clone();
        match blocking(move || uploads.begin(size, extension.as_deref())).await {
            Ok(pending) => {
                self.pending_uploads.insert(request.request_id.clone(), pending);
                ServerMessage::FileUploadStartResult(FileUploadStartResult {
                    upload_id: request.request_id.clone(),
                    request_id: request.request_id,
                })
            }
            Err(failure) => {
                self.audit_upload(device, None, size, failure.audit_result());
                upload_error(request.request_id, failure)
            }
        }
    }

    fn audit_files_upload(&self, device: &Device, path: String, size: u64, result: String) {
        files_api::record_action(&self.audit, &device.device_id, "upload", path, None, result, Some(size));
    }

    fn audit_upload(&self, device: &Device, path: Option<String>, size: u64, result: &'static str) {
        self.audit.record(
            AuditEvent::Upload {
                device_id: device.device_id.clone(),
                path,
                size,
                result,
            },
            SystemTime::now(),
        );
    }

    /// 依序寫入分塊;失敗時這次上傳作廢(drop 時刪掉暫存檔)。
    async fn upload_chunk(&mut self, request: FileUploadChunk, device: &Device) -> ServerMessage {
        let Some(mut pending) = self.pending_uploads.remove(&request.upload_id) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "unknown upload_id");
        };
        let Ok(bytes) = BASE64.decode(&request.bytes) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "bytes is not base64");
        };
        let offset = u64::try_from(request.offset).unwrap_or(u64::MAX);
        let (pending, outcome) = blocking(move || {
            let outcome = pending.append(offset, &bytes);
            (pending, outcome)
        })
        .await;
        match outcome {
            Ok(ChunkOutcome::Partial { received }) => {
                self.pending_uploads.insert(request.upload_id.clone(), pending);
                ServerMessage::FileUploadChunkResult(FileUploadChunkResult {
                    request_id: request.request_id,
                    upload_id: request.upload_id,
                    received: received as i64,
                    path: None,
                })
            }
            Ok(ChunkOutcome::Stored { received, path }) => {
                let path = path.to_string_lossy().into_owned();
                self.audit_upload(device, Some(path.clone()), pending.size(), "stored");
                ServerMessage::FileUploadChunkResult(FileUploadChunkResult {
                    request_id: request.request_id,
                    upload_id: request.upload_id,
                    received: received as i64,
                    path: Some(path),
                })
            }
            Err(failure) => {
                self.audit_upload(device, None, pending.size(), failure.audit_result());
                upload_error(request.request_id, failure)
            }
        }
    }

    /// 資料夾上傳(#174):檢查全部存取規則，通過才在目標資料夾建暫存檔。
    async fn folder_upload_start(&mut self, request: FolderUploadStart, device: &Device) -> ServerMessage {
        let (Ok(size), Ok(transfer_size)) = (u64::try_from(request.size), u64::try_from(request.transfer_size.unwrap_or(request.size))) else {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "size and transfer_size must not be negative",
            );
        };
        if self.pending_folder_uploads.len() >= MAXIMUM_FOLDER_UPLOADS || self.pending_folder_uploads.contains_key(&request.request_id) {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "too many folder uploads in progress, or the request_id is already in use",
            );
        }
        let state_directory = self.files.state_directory.clone();
        let mut declaration = request.clone();
        // 目的資料夾一律必須在允許根目錄內(#299),之後用解析後的實際路徑;範圍外回 directory_not_allowed(舊 app 也認得)。
        let home = self.files.home.clone();
        let (state, requested) = (state_directory.clone(), request.folder.clone());
        let (landing, name) = (self.landing(&request.folder), request.name.clone());
        let scoped = blocking(move || {
            if !host_files::is_plain_absolute(&requested) {
                return Err((ErrorCode::InvalidMessage, "folder must be an absolute path without . or .. segments"));
            }
            let scope = crate::file_scope::FileScope::load(&state, home.as_deref());
            if let Some(landing) = landing {
                file_replacement::may_land(&scope, &landing, &name)?;
            }
            match scope.resolve_existing(&requested) {
                Ok(scoped) => Ok(Some(scoped.resolved)),
                Err(crate::file_scope::ScopeError::InvalidPath) => Err((ErrorCode::InvalidMessage, "folder must be an absolute path")),
                // 不存在或排除清單:交給下面既有的規則回 directory_not_found／directory_not_allowed。
                Err(crate::file_scope::ScopeError::NotFound) => Ok(None),
                Err(_) => Err((ErrorCode::DirectoryNotAllowed, "folder is outside the allowed roots")),
            }
        })
        .await;
        match scoped {
            Ok(Some(resolved)) => declaration.folder = resolved.to_string_lossy().into_owned(),
            Ok(None) => {}
            Err(refusal) => {
                self.audit_files_upload(device, request.folder, size, files_api::code_name(refusal.0));
                return ServerMessage::ErrorMessage(file_replacement::refusal_message(request.request_id, refusal));
            }
        }
        let started = blocking(move || {
            let pending = PendingFolderUpload::begin(
                &FolderUploadRequest {
                    folder: &declaration.folder,
                    name: &declaration.name,
                    size,
                    transfer_size,
                    encoding: declaration.encoding.unwrap_or(FolderUploadEncoding::Identity),
                    on_conflict: declaration.on_conflict,
                },
                &state_directory,
            )?;
            Ok::<_, FolderUploadFailure>((!pending.check_same_name()?).then_some(pending))
        })
        .await;
        match started {
            Ok(pending) => {
                let conflict = pending.is_none().then_some(FileConflictResult::Skipped);
                match pending {
                    Some(pending) => {
                        self.pending_folder_uploads.insert(request.request_id.clone(), pending);
                    }
                    None => self.audit_files_upload(device, request.folder, size, files_transfer::audit_result(None, conflict)),
                }
                ServerMessage::FolderUploadStartResult(FolderUploadStartResult {
                    upload_id: request.request_id.clone(),
                    request_id: request.request_id,
                    conflict,
                })
            }
            Err(failure) => {
                self.audit_files_upload(device, request.folder.clone(), size, failure.audit_result().to_owned());
                self.audit_upload(device, Some(request.folder), size, failure.audit_result());
                folder_upload_error(request.request_id, failure)
            }
        }
    }

    /// 依序寫入分塊;失敗時這次上傳作廢(drop 時刪掉暫存檔)。
    async fn folder_upload_chunk(&mut self, request: FolderUploadChunk, device: &Device) -> ServerMessage {
        let Some(mut pending) = self.pending_folder_uploads.remove(&request.upload_id) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "unknown upload_id");
        };
        let Ok(bytes) = BASE64.decode(&request.bytes) else {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "bytes is not base64");
        };
        let offset = u64::try_from(request.offset).unwrap_or(u64::MAX);
        let (pending, outcome) = blocking(move || {
            let outcome = pending.append(offset, &bytes);
            (pending, outcome)
        })
        .await;
        match outcome {
            Ok(FolderChunkOutcome::Partial { received }) => {
                self.pending_folder_uploads.insert(request.upload_id.clone(), pending);
                ServerMessage::FolderUploadChunkResult(FolderUploadChunkResult {
                    request_id: request.request_id,
                    upload_id: request.upload_id,
                    received: received as i64,
                    path: None,
                    renamed: None,
                    conflict: None,
                })
            }
            Ok(FolderChunkOutcome::Skipped { received }) => {
                let conflict = Some(FileConflictResult::Skipped);
                self.audit_files_upload(device, pending.folder_display(), pending.size(), files_transfer::audit_result(None, conflict));
                ServerMessage::FolderUploadChunkResult(FolderUploadChunkResult {
                    request_id: request.request_id,
                    upload_id: request.upload_id,
                    received: received as i64,
                    path: None,
                    renamed: None,
                    conflict,
                })
            }
            Ok(FolderChunkOutcome::Stored {
                received,
                path,
                renamed,
                conflict,
            }) => {
                let path = path.to_string_lossy().into_owned();
                self.audit_upload(device, Some(path.clone()), pending.size(), "stored");
                self.audit_files_upload(device, path.clone(), pending.size(), files_transfer::audit_result(None, conflict));
                ServerMessage::FolderUploadChunkResult(FolderUploadChunkResult {
                    request_id: request.request_id,
                    upload_id: request.upload_id,
                    received: received as i64,
                    path: Some(path),
                    renamed: renamed.then_some(true),
                    conflict,
                })
            }
            Err(failure) => {
                self.audit_files_upload(device, pending.folder_display(), pending.size(), failure.audit_result().to_owned());
                self.audit_upload(device, None, pending.size(), failure.audit_result());
                folder_upload_error(request.request_id, failure)
            }
        }
    }

    /// 上傳的資料夾還在暫存位置時,裡面的 `path` 最後的位置。
    fn landing(&self, path: &str) -> Option<PathBuf> {
        self.folder_replacements.values().find_map(|replacement| replacement.landing(Path::new(path)))
    }

    /// 上傳的資料夾先放在暫存位置:給一個暫存資料夾。
    async fn folder_replace_start(&mut self, request: FolderReplaceStart, device: &Device) -> ServerMessage {
        self.folder_replacements.retain(|stage, _| Path::new(stage).exists());
        if self.folder_replacements.len() >= MAXIMUM_FOLDER_REPLACEMENTS {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "too many folders are being replaced");
        }
        let files = FilesLocation::of(&self.files);
        let (folder, name) = (request.folder.clone(), request.name.clone());
        let choice = request.on_conflict;
        match blocking(move || FolderReplacement::begin(&files.load(), &folder, &name, choice)).await {
            Ok(Begun::Skipped(there)) => {
                let conflict = Some(FileConflictResult::Skipped);
                self.audit_folder_replacement(device, there.clone(), None, conflict);
                ServerMessage::FolderReplaceStartResult(FolderReplaceStartResult {
                    request_id: request.request_id,
                    path: there.to_string_lossy().into_owned(),
                    conflict,
                })
            }
            Ok(Begun::Waiting(replacement, conflict)) => {
                let path = replacement.stage().to_string_lossy().into_owned();
                self.folder_replacements.insert(path.clone(), *replacement);
                ServerMessage::FolderReplaceStartResult(FolderReplaceStartResult {
                    request_id: request.request_id,
                    path,
                    conflict: choice.and(conflict),
                })
            }
            Err(refusal) => {
                self.audit_folder_replacement(device, Path::new(&request.folder).join(&request.name), Some(refusal.0), None);
                ServerMessage::ErrorMessage(file_replacement::refusal_message(request.request_id, refusal))
            }
        }
    }

    async fn folder_replace_finish(&mut self, request: FolderReplaceFinish, device: &Device) -> ServerMessage {
        let stage = Path::new(&request.path);
        if self.pending_folder_uploads.values().any(|upload| upload.folder().starts_with(stage)) {
            if self.folder_replacements.get(&request.path).is_some_and(FolderReplacement::is_staging) {
                self.pending_folder_uploads.retain(|_, upload| !upload.folder().starts_with(stage));
                self.folder_replacements.remove(&request.path);
            }
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "a file is still being uploaded into this folder",
            );
        }
        let Some(replacement) = self.folder_replacements.remove(&request.path) else {
            return error(
                Some(request.request_id),
                ErrorCode::FilesNotFound,
                "this connection has no such folder to put in place",
            );
        };
        let target = replacement.target().to_owned();
        let files = FilesLocation::of(&self.files);
        let instead = request.on_conflict;
        match blocking(move || replacement.finish(&files.load(), instead)).await {
            Ok((path, conflict)) => {
                self.audit_folder_replacement(device, target, None, conflict);
                ServerMessage::FolderReplaceFinishResult(FolderReplaceFinishResult {
                    request_id: request.request_id,
                    path: path.to_string_lossy().into_owned(),
                    conflict,
                })
            }
            Err((code, message)) => {
                self.audit_folder_replacement(device, target, Some(code), None);
                error(Some(request.request_id), code, message)
            }
        }
    }

    fn audit_folder_replacement(&self, device: &Device, target: PathBuf, code: Option<ErrorCode>, conflict: Option<FileConflictResult>) {
        let (target, result) = (target.to_string_lossy().into_owned(), files_transfer::audit_result(code, conflict));
        files_api::record_action(&self.audit, &device.device_id, "upload_folder", target, None, result, None);
    }

    /// 對話紀錄只能依 herdr 目前回報的 agent_session 定位(#59)。
    async fn transcript_locate(&mut self, request: TranscriptLocate) -> ServerMessage {
        let snapshot = match self.agent_state.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(failure) => return herdr_error(request.request_id, SNAPSHOT_METHOD, failure),
        };
        let reported = snapshot.agents.iter().find(|agent| {
            agent
                .complete_session()
                .is_some_and(|session| session.kind == request.session.kind && session.value == request.session.value)
        });
        let Some(agent) = reported else {
            return error(Some(request.request_id), ErrorCode::TranscriptNotAllowed, "herdr does not report this session");
        };
        let session = AgentSessionInfo {
            agent: agent.agent.clone().unwrap_or_default(),
            cwd: agent.cwd.clone().unwrap_or_default(),
            kind: request.session.kind,
            value: request.session.value,
        };
        self.transcripts.locate(request.request_id, session, request.header).await
    }
}

impl SharedHandlers {
    async fn pane_send_keys(&self, request: PaneSendKeys) -> ServerMessage {
        if self.agent_sessions.is_from_source(&request.pane_id) {
            let written = self
                .write_source_terminal(
                    &request.request_id,
                    &request.pane_id,
                    request.expected_session.as_deref(),
                    request.expected_screen.is_some(),
                    TerminalInput::Keys(request.keys),
                )
                .await;
            return match written {
                Ok(outcome) => ServerMessage::PaneSendKeysResult(PaneSendKeysResult {
                    request_id: request.request_id,
                    outcome: Some(outcome),
                }),
                Err(reply) => *reply,
            };
        }
        if let Err(failure) = pane_guard::check(
            &self.agent_state,
            &request.pane_id,
            request.expected_session.as_deref(),
            request.expected_screen.as_deref(),
        )
        .await
        {
            return guard_error(request.request_id, failure);
        }
        let params = json!({"pane_id": request.pane_id, "keys": request.keys});
        match self.herdr.request("pane.send_keys", params).await {
            Ok(_) => ServerMessage::PaneSendKeysResult(PaneSendKeysResult {
                request_id: request.request_id,
                outcome: None,
            }),
            Err(failure) => change_error(request.request_id, "pane.send_keys", failure),
        }
    }

    async fn permission_answer(&self, request: PermissionAnswer, device: &Device) -> ServerMessage {
        let (outcome, actual_option, message_delivered) = match self.agent_sessions.answer_permission(&device.device_id, &request).await {
            Ok(answered) => {
                let outcome = match answered.outcome {
                    Outcome::Confirmed | Outcome::StoppedWith(_) => PermissionAnswerOutcome::Delivered,
                    Outcome::Accepted => PermissionAnswerOutcome::Accepted,
                    Outcome::Unproven => PermissionAnswerOutcome::Unconfirmed,
                };
                (outcome, None, answered.message_delivered)
            }
            Err(AnswerRefusal::AnsweredElsewhere(actual)) => {
                let label = actual.and_then(|actual| match actual {
                    Actual::Option(label) => Some(label),
                    Actual::Questions(_) => None,
                });
                (PermissionAnswerOutcome::AnsweredElsewhere, label, None)
            }
            Err(AnswerRefusal::NotFromSources) => return self.herdr_permission_answer(request).await,
            Err(AnswerRefusal::Invalid(reason)) => return error(Some(request.request_id), ErrorCode::InvalidMessage, &reason),
            Err(AnswerRefusal::Act(failure)) => return answer_act_error(request.request_id, failure),
        };
        ServerMessage::PermissionAnswerResult(PermissionAnswerResult {
            request_id: request.request_id,
            agent_request_id: request.agent_request_id,
            outcome: Some(outcome),
            actual_option,
            message_delivered,
        })
    }

    async fn herdr_permission_answer(&self, request: PermissionAnswer) -> ServerMessage {
        match self.agent_answers.permission(&request).await {
            Ok(answered) => ServerMessage::PermissionAnswerResult(PermissionAnswerResult {
                request_id: request.request_id,
                agent_request_id: request.agent_request_id,
                outcome: answered.outcome,
                actual_option: None,
                message_delivered: answered.message_delivered,
            }),
            Err(failure) => answer_error(Some(request.request_id), failure),
        }
    }

    async fn question_answer(&self, request: QuestionAnswer, device: &Device) -> ServerMessage {
        let (outcome, actual_answers) = match self.agent_sessions.answer_question(&device.device_id, &request).await {
            Ok(answered) => {
                let outcome = match answered.outcome {
                    Outcome::Confirmed | Outcome::StoppedWith(_) => QuestionOutcome::Adopted,
                    Outcome::Accepted => QuestionOutcome::Accepted,
                    Outcome::Unproven => QuestionOutcome::Unconfirmed,
                };
                (outcome, None)
            }
            Err(AnswerRefusal::AnsweredElsewhere(actual)) => {
                let answers = actual.and_then(|actual| match actual {
                    Actual::Questions(answers) => Some(answers),
                    Actual::Option(_) => None,
                });
                (QuestionOutcome::AnsweredElsewhere, answers)
            }
            Err(AnswerRefusal::NotFromSources) => return self.herdr_question_answer(request).await,
            Err(AnswerRefusal::Invalid(reason)) => return error(Some(request.request_id), ErrorCode::InvalidMessage, &reason),
            Err(AnswerRefusal::Act(failure)) => return answer_act_error(request.request_id, failure),
        };
        ServerMessage::QuestionAnswerResult(QuestionAnswerResult {
            request_id: request.request_id,
            agent_request_id: request.agent_request_id,
            outcome,
            actual_answers,
            leftover_input: None,
        })
    }

    async fn herdr_question_answer(&self, request: QuestionAnswer) -> ServerMessage {
        match self.agent_answers.question(&request).await {
            Ok(answered) => ServerMessage::QuestionAnswerResult(QuestionAnswerResult {
                request_id: request.request_id,
                agent_request_id: request.agent_request_id,
                outcome: answered.outcome,
                actual_answers: answered.actual_answers,
                leftover_input: answered.leftover_input,
            }),
            Err(failure) => answer_error(Some(request.request_id), failure),
        }
    }

    async fn hello(&self, request_id: String, protocol_version: i64, challenge: Option<&str>, read_only: bool, accepts_herdr_state: bool) -> ServerMessage {
        if protocol_version != PROTOCOL_VERSION {
            let mut unsupported = error_message(
                Some(request_id),
                ErrorCode::ProtocolVersionUnsupported,
                &format!("protocol version {protocol_version} is not supported"),
            );
            unsupported.supported_protocol_versions = Some(vec![PROTOCOL_VERSION]);
            return ServerMessage::ErrorMessage(unsupported);
        }
        let challenge = match challenge.map(crate::host_identity::decode_challenge) {
            Some(None) => {
                return error(
                    Some(request_id),
                    ErrorCode::InvalidMessage,
                    "challenge must be 16 to 64 bytes of lowercase hexadecimal",
                );
            }
            Some(Some(bytes)) => Some(bytes),
            None => None,
        };
        let (herdr, herdr_state) = match self.herdr_server().await {
            Ok(server) => (server, HerdrReadiness::Ready),
            // 看得懂狀態的 app:herdr 不能用也照常握手,herdr 欄位給空值。
            Err(failure) if accepts_herdr_state => {
                // 不再 ping 一次:卡住的 herdr 會讓握手超過 app 的期限。
                let state = match &failure {
                    Some(failure) => crate::herdr_setup::readiness_after(&self.herdr, &self.herdr_cli, failure).await,
                    None => HerdrReadiness::Unknown,
                };
                let empty = HerdrServer {
                    version: String::new(),
                    protocol: 0,
                    capabilities: Vec::new(),
                };
                (empty, state)
            }
            Err(Some(failure)) => return herdr_error(request_id, "ping", failure),
            Err(None) => return error(Some(request_id), ErrorCode::HerdrError, "herdr ping response has no version or protocol"),
        };
        let mut features = vec![
            FEATURE_AGENT_REQUESTS.to_owned(),
            FEATURE_AGENT_QUESTIONS.to_owned(),
            FEATURE_HERDR_THEME.to_owned(),
            FEATURE_CODEX_LAUNCHER.to_owned(),
            FEATURE_WORKFLOW_PARSED.to_owned(),
            FEATURE_CONVERSATION_CHANNEL.to_owned(),
            FEATURE_AGENT_INTEGRATION.to_owned(),
            FEATURE_AGENT_ACTIVATION.to_owned(),
            FEATURE_CODEX_PANE_TITLE.to_owned(),
            FEATURE_DIRECTORY_LIST_FILES.to_owned(),
            FEATURE_YOU_SHOULD_KNOW_ACTIONS.to_owned(),
            FEATURE_FOLDER_UPLOAD.to_owned(),
            FEATURE_PANE_PRESENCE.to_owned(),
            FEATURE_SLASH_LIST_CONTEXT.to_owned(),
            FEATURE_SLASH_LIST_AGENTS.to_owned(),
            FEATURE_SLASH_LIST_SOURCES.to_owned(),
            FEATURE_AUTHORIZED_KEY_RESTORE.to_owned(),
            FEATURE_DEVICE_REVOKE_SELF.to_owned(),
            FEATURE_UPDATE_CHANNEL.to_owned(),
            FEATURE_DENY_REASON.to_owned(),
            FEATURE_TERMINAL_REPLAY.to_owned(),
            FEATURE_LOGIN_SHELL.to_owned(),
            FEATURE_PAGED_TOOL_OUTPUT.to_owned(),
            FEATURE_DELEGATION_INFO.to_owned(),
            FEATURE_DEVICE_APPROVAL.to_owned(),
            FEATURE_PUSH_STATUS_KEY_HASH.to_owned(),
            FEATURE_PUSH_PREVIEW.to_owned(),
            FEATURE_PUSH_SHELL_DONE.to_owned(),
            FEATURE_SHELL_INPUT_MODES.to_owned(),
            FEATURE_CODEX_LIVE.to_owned(),
            FEATURE_CODEX_APPROVAL.to_owned(),
            FEATURE_ANTIGRAVITY_APPROVAL.to_owned(),
            // files.* 全部可用才宣告(#303);沒有任何情境會讓主機服務關掉整個 files 功能,所以無條件宣告。
            FEATURE_FILE_MANAGEMENT.to_owned(),
            FEATURE_FILE_CONFLICTS.to_owned(),
            FEATURE_LARGE_FOLDER_UPLOAD.to_owned(),
            FEATURE_FOLDER_UPLOAD_STAGING.to_owned(),
            // conversation.* 的 AskUserQuestion 工具結果帶結構化 answers 與 outcome(#342);主機一律解析,看不懂回 unknown。
            FEATURE_QUESTION_ANSWERS.to_owned(),
            FEATURE_AGENT_CONTROLS.to_owned(),
            FEATURE_HERDR_SETUP.to_owned(),
            FEATURE_HERDR_UPDATE.to_owned(),
            FEATURE_AGENT_CONTROLS_SWITCH.to_owned(),
            FEATURE_AGENT_CONTROLS_ULTRACODE.to_owned(),
            FEATURE_AGENT_STOP.to_owned(),
            FEATURE_AGENT_STOP_ONE.to_owned(),
            FEATURE_WORKFLOW_STOP.to_owned(),
            FEATURE_RUNNING_TOOL_OUTPUT.to_owned(),
            FEATURE_ADE_STATUS.to_owned(),
            FEATURE_ADE_CREATES.to_owned(),
            FEATURE_GIT_RENAMES.to_owned(),
            FEATURE_AGENT_CONTROLS_SWITCH_WORKING.to_owned(),
            // 沒有 hook 時主機判讀畫面並送畫面來源的 permission/question 請求(#346);主機一律判讀,看不懂回 unknown。
            FEATURE_SCREEN_REQUESTS.to_owned(),
            // pane.screen_state:即時預覽與建議提示詞由主機判讀(#347);看不懂回 unknown,Agent 沒有的回 unsupported。
            FEATURE_PANE_SCREEN_STATE.to_owned(),
            // pane.screen_state 的 agents_pane 與 status_bar 項目(#348);看不懂回 unknown,Agent 沒有的回 unsupported。
            FEATURE_PANE_SCREEN_AGENTS_STATUS.to_owned(),
            // conversation.* 的使用者訊息多帶 uploads(圖片與檔案清單,#349);看不懂回 unknown。
            FEATURE_UPLOADS.to_owned(),
            FEATURE_AGENT_MESSAGES.to_owned(),
            FEATURE_CONVERSATION_SUGGESTION.to_owned(),
            // conversation.* 的 toolCall 片段多帶 displayName(#349)。
            FEATURE_TOOL_DISPLAY_NAME.to_owned(),
            // 有模型 id 的地方一律帶顯示名稱(#349)。
            FEATURE_MODEL_DISPLAY.to_owned(),
            // agents.list 的 agents[] 與 panes[] 多帶 title_is_default 與 session_title(#349)。
            FEATURE_TITLE_IS_DEFAULT.to_owned(),
            // agent_requests 的 permission 多帶主機排好的 preview(#349)。
            FEATURE_APPROVAL_PREVIEW.to_owned(),
            FEATURE_APPROVAL_COMPLETENESS.to_owned(),
            // pane.terminal.closed 的 code(#350):結束原因由主機分類,認不得的是 unknown 並記診斷。
            FEATURE_PANE_TERMINAL_CLOSE_CODES.to_owned(),
            FEATURE_SESSIONS_LIST_ALL.to_owned(),
            FEATURE_AGENT_LAUNCH_OPTIONS.to_owned(),
            FEATURE_LAUNCH_PERMISSION_MODES.to_owned(),
            FEATURE_PAIRED_DEVICE_DETAILS.to_owned(),
        ];
        // 中繼模式只有主機服務啟用時才宣告(#219)。
        if self.relay.enabled() {
            features.push(FEATURE_RELAY_MODE.to_owned());
            features.push(FEATURE_RELAY_ACCESS.to_owned());
        }
        // shell 活動由觀察者查(沒有觀察者就沒有結果)，沒有就不宣告。
        if self.observer.is_some() {
            features.push(FEATURE_SHELL_ACTIVITY.to_owned());
        }
        if self.agent_sessions.accepts_sources() {
            features.push(FEATURE_AGENT_SOURCES.to_owned());
            features.push(FEATURE_AGENT_TERMINAL_FIT.to_owned());
            features.push(FEATURE_AGENT_SOURCE_USAGE.to_owned());
            features.push(FEATURE_AGENT_SOURCE_CREATE.to_owned());
            features.push(FEATURE_AGENT_SOURCE_CREATE_CHAT.to_owned());
            features.push(FEATURE_AGENT_BACKGROUND_WORK.to_owned());
        }
        if self.agent_sessions.reads_source_controls() {
            features.push(FEATURE_AGENT_SOURCE_CONTROLS.to_owned());
        }
        // 身分金鑰存不了時不宣告功能，app 不會期待公鑰。
        let host_identity = self.host_identity.as_ref().map(|identity| identity.public(challenge.as_deref()));
        if host_identity.is_some() {
            features.push(FEATURE_HOST_IDENTITY.to_owned());
        }
        ServerMessage::Welcome(Welcome {
            request_id,
            protocol_version: PROTOCOL_VERSION,
            host_service_version: env!("CARGO_PKG_VERSION").to_owned(),
            herdr,
            read_only,
            home_directory: self.files.home.as_ref().map(|home| home.to_string_lossy().into_owned()),
            host_id: self.host_id.clone(),
            features: Some(features),
            host_identity,
            herdr_state: accepts_herdr_state.then_some(herdr_state),
            host_os: accepts_herdr_state.then(|| std::env::consts::OS.to_owned()),
        })
    }

    /// herdr 伺服器的版本與能力;`Err(None)` 是回應缺欄位。
    async fn herdr_server(&self) -> Result<HerdrServer, Option<HerdrFailure>> {
        let pong = self.herdr.request("ping", json!({})).await.map_err(Some)?;
        let (Some(version), Some(protocol)) = (pong["version"].as_str(), pong["protocol"].as_i64()) else {
            return Err(None);
        };
        let mut capabilities: Vec<String> = pong["capabilities"]
            .as_object()
            .map(|flags| {
                flags
                    .iter()
                    .filter(|(_, enabled)| enabled.as_bool() == Some(true))
                    .map(|(name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default();
        capabilities.sort();
        Ok(HerdrServer {
            version: version.to_owned(),
            protocol,
            capabilities,
        })
    }

    /// herdr 版本是附帶資訊(#472),不能拖慢清單:`ping` 與 snapshot 同時送出,清單讀到後最多再等
    /// `herdr_version_deadline`,到期就省略欄位;丟掉 `ping` 的 future 即關掉它的連線。清單失敗不等版本。
    async fn agents_list(&self, request_id: String) -> ServerMessage {
        let server = self.herdr_server();
        let listing = self.agent_sessions.herdr().listing(request_id.clone());
        tokio::pin!(server, listing);
        // 與 welcome 同一個來源;每次都問、不快取,herdr 更新或重啟後不會留舊版本。
        let mut answered = None;
        let result = loop {
            tokio::select! {
                result = &mut listing => break result,
                server = &mut server, if answered.is_none() => answered = Some(server),
            }
        };
        let mut list = match result {
            Ok(mut list) => {
                list.herdr = match answered {
                    Some(server) => server.ok(),
                    None => tokio::select! {
                        biased;
                        server = &mut server => server.ok(),
                        () = (self.herdr_version_deadline.0)() => None,
                    },
                };
                list
            }
            // 有其他來源,或根本沒裝 herdr:清單照給。herdr 有裝卻讀不到、又沒有別的來源時照舊回錯誤。
            Err(failure) => {
                // 沒裝 herdr 的空清單只給看得懂 `herdr_state` 的 app,否則他不知道為什麼是空的。
                if !self.agent_sessions.has_other_sources()
                    && !(self.outbound.herdr_aware.load(Ordering::Acquire) && crate::herdr_setup::is_absent(Some(&self.herdr), &self.herdr_cli).await)
                {
                    return herdr_error(request_id, SNAPSHOT_METHOD, failure);
                }
                AgentsListResult {
                    herdr_state: Some(crate::herdr_setup::readiness_after(&self.herdr, &self.herdr_cli, &failure).await),
                    ..agents_list_result(request_id, &HerdrSnapshot::default(), self.agent_state.shell_activity())
                }
            }
        };
        self.agent_sessions.add_other_sources(&mut list);
        ServerMessage::AgentsListResult(list)
    }
}

impl From<HerdrRect> for LayoutRect {
    fn from(rect: HerdrRect) -> Self {
        LayoutRect {
            x: rect.x.unwrap_or_default(),
            y: rect.y.unwrap_or_default(),
            width: rect.width.unwrap_or_default(),
            height: rect.height.unwrap_or_default(),
        }
    }
}

pub(crate) fn sendable_status(status: Option<AgentStatus>) -> AgentStatus {
    match status {
        None | Some(AgentStatus::Unrecognized) => AgentStatus::Unknown,
        Some(status) => status,
    }
}

pub(crate) fn agents_list_result(request_id: String, snapshot: &HerdrSnapshot, shell_activity: &ShellActivity) -> AgentsListResult {
    let workspaces = snapshot
        .workspaces
        .iter()
        .map(|workspace| Workspace {
            workspace_id: workspace.workspace_id.clone().unwrap_or_default(),
            label: workspace.label.clone().unwrap_or_default(),
        })
        .collect();
    let tabs = snapshot
        .tabs
        .iter()
        .map(|tab| Tab {
            tab_id: tab.tab_id.clone().unwrap_or_default(),
            workspace_id: tab.workspace_id.clone().unwrap_or_default(),
            label: tab.label.clone().unwrap_or_default(),
        })
        .collect();
    let panes = snapshot
        .panes
        .iter()
        .map(|pane| {
            // 只有有 Agent 的 Pane 才有 session 標題(純終端機 Pane 的標題是 shell 的)。
            let title = pane
                .agent
                .as_deref()
                .map(|agent| session_title::interpret(AgentKind::from_herdr(agent), None, pane.terminal_title_stripped.as_deref()));
            Pane {
                shell_activity: shell_activity_of(pane, shell_activity),
                pane_id: pane.pane_id.clone().unwrap_or_default(),
                terminal_id: pane.terminal_id.clone(),
                workspace_id: pane.workspace_id.clone().unwrap_or_default(),
                tab_id: pane.tab_id.clone().unwrap_or_default(),
                focused: pane.focused.unwrap_or_default(),
                cwd: pane.cwd.clone(),
                foreground_cwd: pane.foreground_cwd.clone(),
                agent: pane.agent.clone(),
                agent_status: sendable_status(pane.agent_status),
                terminal_title: pane.terminal_title.clone(),
                title_is_default: title.as_ref().map(|title| title.title_is_default),
                session_title: title.and_then(|title| title.session_title),
                terminal_title_stripped: pane.terminal_title_stripped.clone(),
                agent_session: pane.complete_session(),
            }
        })
        .collect();
    let layouts = snapshot
        .layouts
        .iter()
        .map(|layout| Layout {
            workspace_id: layout.workspace_id.clone().unwrap_or_default(),
            tab_id: layout.tab_id.clone().unwrap_or_default(),
            zoomed: layout.zoomed.unwrap_or_default(),
            area: layout.area.into(),
            focused_pane_id: layout.focused_pane_id.clone(),
            panes: layout
                .panes
                .iter()
                .map(|pane| LayoutPane {
                    pane_id: pane.pane_id.clone().unwrap_or_default(),
                    focused: pane.focused.unwrap_or_default(),
                    rect: pane.rect.into(),
                })
                .collect(),
            splits: layout
                .splits
                .iter()
                .map(|split| LayoutSplit {
                    id: split.id.clone().unwrap_or_default(),
                    direction: split.direction.clone().unwrap_or_default(),
                    ratio: split.ratio.unwrap_or_default(),
                    rect: split.rect.into(),
                })
                .collect(),
        })
        .collect();
    let agents = snapshot
        .agents
        .iter()
        .map(|agent| {
            let title = session_title::interpret(
                agent.agent.as_deref().and_then(AgentKind::from_herdr),
                None,
                agent.terminal_title_stripped.as_deref(),
            );
            Agent {
                pane_id: agent.pane_id.clone().unwrap_or_default(),
                workspace_id: agent.workspace_id.clone().unwrap_or_default(),
                tab_id: agent.tab_id.clone().unwrap_or_default(),
                agent: agent.agent.clone(),
                status: sendable_status(agent.agent_status),
                title: agent.terminal_title_stripped.clone(),
                title_is_default: Some(title.title_is_default),
                session_title: title.session_title,
                chat_kind: None,
                group_name: None,
                group_member_count: None,
                background_work: None,
                activity: None,
                cwd: agent.cwd.clone(),
                session: agent.complete_session(),
                source: None,
                source_name: None,
                capabilities: None,
                conversation: None,
            }
        })
        .collect();
    AgentsListResult {
        request_id,
        workspaces,
        tabs: Some(tabs),
        panes: Some(panes),
        layouts: Some(layouts),
        agents,
        agent_sources: None,
        herdr_state: None,
        herdr: None,
    }
}

/// 沒有 Agent 的 Pane 才有 shell 活動(有 Agent 的看 agent_status)。
fn shell_activity_of(pane: &HerdrPane, activity: &ShellActivity) -> Option<ShellActivityState> {
    if pane.agent.is_some() {
        return None;
    }
    activity
        .working(pane.pane_id.as_deref().unwrap_or_default())
        .map(|working| if working { ShellActivityState::Working } else { ShellActivityState::Idle })
}

pub(crate) fn herdr_error(request_id: String, method: &str, failure: HerdrFailure) -> ServerMessage {
    if failure.is_unknown_method(method) {
        return ServerMessage::ErrorMessage(ErrorMessage {
            minimum_herdr_version: minimum_version(method).map(str::to_owned),
            ..error_message(
                Some(request_id),
                ErrorCode::HerdrCapabilityMissing,
                &format!("herdr server does not support {method}"),
            )
        });
    }
    match failure {
        HerdrFailure::Unreachable(message) | HerdrFailure::Unavailable(message) => error(Some(request_id), ErrorCode::HerdrUnavailable, &message),
        HerdrFailure::UnexpectedResponse(message) => error(Some(request_id), ErrorCode::HerdrError, &message),
        HerdrFailure::Herdr { code, message } => {
            let mut herdr_error = error_message(Some(request_id), ErrorCode::HerdrError, &message);
            herdr_error.herdr_code = Some(code);
            ServerMessage::ErrorMessage(herdr_error)
        }
    }
}

/// 會改變主機的請求交給 herdr 時失敗;連同有沒有可能已經送到 herdr。
pub(crate) fn change_error(request_id: String, method: &str, failure: HerdrFailure) -> ServerMessage {
    let reach = failure.reach();
    telling_reach(herdr_error(request_id, method, failure), reach)
}

/// 在錯誤註明這次的改變有沒有可能已經送到 herdr。
pub(crate) fn telling_reach(mut reply: ServerMessage, reach: Reach) -> ServerMessage {
    if let ServerMessage::ErrorMessage(error) = &mut reply {
        error.may_have_reached_herdr = match reach {
            Reach::Never => Some(false),
            Reach::Maybe => Some(true),
            Reach::Refused => None,
        };
    }
    reply
}

/// 新增失敗一律是什麼都還沒送出。
fn creation_reply<T>(request_id: String, result: Result<T, ActFailure>, reply: impl FnOnce(T) -> ServerMessage) -> ServerMessage {
    result.map_or_else(|failure| telling_reach(act_error(Some(request_id), failure), Reach::Never), reply)
}

fn action_outcome(outcome: Outcome) -> AgentActionOutcome {
    match outcome {
        Outcome::Confirmed | Outcome::StoppedWith(_) => AgentActionOutcome::Confirmed,
        Outcome::Accepted => AgentActionOutcome::Accepted,
        Outcome::Unproven => AgentActionOutcome::Unproven,
    }
}

fn act_error(request_id: Option<String>, failure: ActFailure) -> ServerMessage {
    let (code, message) = match &failure {
        ActFailure::Unavailable => (ErrorCode::AgentSourceUnavailable, "the agent source is not available"),
        ActFailure::Unsupported => (ErrorCode::AgentActionUnsupported, "this agent does not support the action"),
        ActFailure::Changed => (ErrorCode::PaneChanged, "the conversation is no longer the expected one"),
        ActFailure::Gone | ActFailure::AnsweredElsewhere(_) => (ErrorCode::AgentRequestUnknown, "the request is no longer waiting"),
        ActFailure::Refused(reason) => (ErrorCode::AgentActionRefused, reason.as_str()),
    };
    error(request_id, code, message)
}

fn answer_act_error(request_id: String, failure: ActFailure) -> ServerMessage {
    match failure {
        ActFailure::Changed => error(Some(request_id), ErrorCode::AgentRequestChanged, "the request has changed"),
        failure => act_error(Some(request_id), failure),
    }
}

/// 送出前比對不通過時的錯誤：對象變了回 pane_changed,讀不到 herdr 照一般 herdr 錯誤。
pub(crate) fn guard_error(request_id: String, failure: GuardFailure) -> ServerMessage {
    match failure {
        GuardFailure::Changed(message) => error(Some(request_id), ErrorCode::PaneChanged, &message),
        GuardFailure::Herdr { method, failure } => telling_reach(herdr_error(request_id, method, failure), Reach::Never),
    }
}

/// app 跟不上而丟事件時，沿用 herdr 丟事件的錯誤碼:0.55.x 的 app 已會重新訂閱並對帳。
const EVENTS_LOST: &str = "events_lost";
const SUBSCRIBER_FELL_BEHIND: &str = "the app fell behind; the host service dropped events it could not deliver";

/// Agent 停下來等核准或回答的事件：超量時也不丟。
fn is_waiting_for_answer(event: &Value) -> bool {
    let is_status_change = event["event"]
        .as_str()
        .is_some_and(|name| name.replace('.', "_") == "pane_agent_status_changed");
    is_status_change && event["data"]["agent_status"] == "blocked"
}

/// 收下、等回應送出後開始轉送的事件訂閱。
struct AcceptedSubscription {
    stream_id: String,
    subscription: HerdrSubscription,
    /// app 訂了哪些(herdr 的訂閱物件)。
    wanted: Vec<Value>,
    session_changes: Option<tokio::sync::broadcast::Receiver<String>>,
}

/// 下一個 session 改變的 Pane;沒有來源時永遠等著。漏掉的略過(app 本來就定期重讀)。
async fn next_session_change(changes: &mut Option<tokio::sync::broadcast::Receiver<String>>) -> String {
    if let Some(receiver) = changes {
        loop {
            match receiver.recv().await {
                Ok(pane_id) => return pane_id,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    std::future::pending().await
}

/// session 改變要補送哪個 herdr 事件:只用 app 訂過、舊版也認得的名稱(app 收到任何事件都重讀快照)。
fn session_changed_event(wanted: &[Value], pane_id: &str) -> Option<&'static str> {
    let asked = |kind: &str| {
        wanted
            .iter()
            .any(|subscription| subscription["type"] == kind && subscription["pane_id"].as_str().is_none_or(|asked| asked == pane_id))
    };
    if asked("pane.agent_detected") {
        Some("pane_agent_detected")
    } else {
        asked("pane.agent_status_changed").then_some("pane.agent_status_changed")
    }
}

async fn forward_source_changes(stream_id: String, mut changes: tokio::sync::watch::Receiver<()>, queue: SubscriptionQueue) {
    let changed = ServerMessage::SubscribedEvent(SubscribedEvent {
        stream_id,
        event: AGENT_SOURCES_CHANGED.to_owned(),
        pane_id: None,
    });
    while changes.changed().await.is_ok() {
        queue.send(&changed).await;
    }
}

/// 佇列變更推給這條連線(跟不上而漏掉的就略過，app 可再 queue.list)。
fn forward_queue_changes(mut changes: tokio::sync::broadcast::Receiver<ServerMessage>, agent_sessions: ConnectionSessions, outbound: Outbox) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(ServerMessage::QueueChanged(change)) if !agent_sessions.may_see(&change.queue.pane_id) => {}
                Ok(change) => {
                    if outbound.send(Outbound::Message(change)).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    })
}

fn observer_missing(request_id: String) -> ServerMessage {
    error(Some(request_id), ErrorCode::InternalError, "the agent observer is not running")
}

fn queue_error(request_id: String, failure: QueueFailure) -> ServerMessage {
    match failure {
        QueueFailure::Full => error(
            Some(request_id),
            ErrorCode::QueueFull,
            &format!("this pane already has {MAXIMUM_QUEUED_PROMPTS} queued prompts"),
        ),
        QueueFailure::UnknownItem => error(Some(request_id), ErrorCode::QueueItemUnknown, "item_id is not in this queue"),
        QueueFailure::Storage(message) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

fn git_error(request_id: String, failure: GitFailure) -> ServerMessage {
    match failure {
        GitFailure::NotRepository => error(Some(request_id), ErrorCode::NotGitRepository, "cwd is not inside a git working tree"),
        GitFailure::Read(message) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

/// `FileStatus` 的協定名稱(稽核紀錄用)。
fn status_name(status: FileStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// 推播外掛代裝的結果轉成回應或錯誤。
fn push_reply(request_id: String, outcome: Result<PushState, PushFailure>, result: impl FnOnce(String, PushState) -> ServerMessage) -> ServerMessage {
    match outcome {
        Ok(state) => result(request_id, state),
        Err(failure) => push_error(request_id, failure),
    }
}

/// 推播請求失敗的錯誤回應。
fn push_error(request_id: String, failure: PushFailure) -> ServerMessage {
    match failure {
        PushFailure::InvalidRequest(message) => error(Some(request_id), ErrorCode::InvalidMessage, message),
        PushFailure::HerdrUnavailable(message) => error(Some(request_id), ErrorCode::HerdrUnavailable, &message),
        PushFailure::Herdr(message) => error(Some(request_id), ErrorCode::PushPluginFailed, &message),
        PushFailure::NotPaired => error(Some(request_id), ErrorCode::PushNotPaired, "this device has no push pairing on this host"),
        PushFailure::SendFailed(message) => error(Some(request_id), ErrorCode::PushSendFailed, &message),
        PushFailure::Internal(message) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

/// 測試通知的結果轉成回應或錯誤。
fn push_test_reply(request_id: String, outcome: Result<(), PushFailure>) -> ServerMessage {
    match outcome {
        Ok(()) => ServerMessage::PushTestResult(PushTestResult { request_id }),
        Err(failure) => push_error(request_id, failure),
    }
}

fn upload_error(request_id: String, failure: UploadFailure) -> ServerMessage {
    match failure {
        UploadFailure::TooLarge(message) => error(Some(request_id), ErrorCode::UploadTooLarge, &message),
        UploadFailure::Invalid(message) => error(Some(request_id), ErrorCode::InvalidMessage, message),
        UploadFailure::Storage(storage_error) => error(Some(request_id), ErrorCode::InternalError, &format!("cannot write the upload: {storage_error}")),
    }
}

fn folder_upload_error(request_id: String, failure: FolderUploadFailure) -> ServerMessage {
    match failure {
        FolderUploadFailure::TooLarge(message) => error(Some(request_id), ErrorCode::UploadTooLarge, &message),
        FolderUploadFailure::Invalid(message) => error(Some(request_id), ErrorCode::InvalidMessage, &message),
        FolderUploadFailure::UnusableName => ServerMessage::ErrorMessage(file_replacement::refusal_message(request_id, file_replacement::UNUSABLE_NAME)),
        FolderUploadFailure::NotFound => error(Some(request_id), ErrorCode::DirectoryNotFound, "folder is not an existing folder on this host"),
        FolderUploadFailure::NotAllowed(message) => error(Some(request_id), ErrorCode::DirectoryNotAllowed, message),
        FolderUploadFailure::KindMismatch => error(Some(request_id), ErrorCode::FilesKindMismatch, "a folder with the same name is there"),
        FolderUploadFailure::Storage(storage_error) => {
            let code = match files_api::io_code(&storage_error) {
                code @ (ErrorCode::FilesDiskFull | ErrorCode::FilesInUse) => code,
                _ => ErrorCode::InternalError,
            };
            error(Some(request_id), code, &format!("cannot write the upload: {storage_error}"))
        }
    }
}

/// 協定的格數是 i64;負數當 0。
fn cells(count: i64) -> usize {
    usize::try_from(count).unwrap_or(0)
}

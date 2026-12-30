//! 新增聊天與 workspace／worktree 操作(raychiutw/purrdr.host#15):檢查參數後轉送 herdr 本機 socket 的對應方法。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::agent_arguments;
use crate::agent_kind::AgentKind;
use crate::connection::{change_error, error};
use crate::herdr_client::HerdrClient;
use crate::herdr_snapshot::{HerdrSnapshot, HerdrWorkspace};
use crate::herdr_state::HerdrState;
use crate::host_policy;
use crate::http::blocking;
use crate::launch_options;
use crate::pane_terminal;
use crate::protocol::{
    AgentStart, AgentStartResult, ClaudePermissionMode, ErrorCode, ResumableAgentKind, ServerMessage, TabClose, TabCloseResult, TabCreate, TabCreateResult,
    TabRename, TabRenameResult, Workspace, WorkspaceClose, WorkspaceCloseResult, WorkspaceCreate, WorkspaceCreateResult, WorkspaceRename,
    WorkspaceRenameResult, WorktreeCreate, WorktreeCreateResult,
};
use crate::session_history;
use crate::transcript::TranscriptEnvironment;

/// 建立 workspace 或 worktree 時 herdr 可能要等 shell 與 git;比 app 的 60 秒期限短，app 放棄前先收到結果或錯誤。
const CREATION_WAIT: Duration = Duration::from_secs(50);
/// 關閉被擋下後最多再花這麼久查是哪幾個 worktree,查不到也要回覆。
const OPEN_WORKTREES_WAIT: Duration = Duration::from_secs(5);

/// workspace 名稱的長度上限(字元)。
const MAX_LABEL_LENGTH: usize = 200;

/// 分支名稱的長度上限(bytes)。
const MAX_BRANCH_LENGTH: usize = 200;

/// herdr agent.start 接受的 timeout_ms(大於 3 秒、最多 5 分鐘)。
const AGENT_START_TIMEOUT_MS: std::ops::RangeInclusive<i64> = 3001..=300_000;

/// 沒帶 timeout_ms 時 herdr 等 Agent 就緒的時間。
const DEFAULT_AGENT_START_TIMEOUT_MS: u64 = 30_000;

/// 輪詢 Agent 是否就緒的間隔。
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(300);

/// 在主機上的資料夾建立 workspace,回傳 root pane。
pub async fn workspace_create(herdr: &HerdrClient, request: WorkspaceCreate) -> ServerMessage {
    if has_control_characters(&request.cwd) || !Path::new(&request.cwd).is_absolute() {
        return invalid(request.request_id, "cwd must be an absolute path");
    }
    if !is_existing_folder(&request.cwd).await {
        return error(
            Some(request.request_id),
            ErrorCode::DirectoryNotFound,
            "cwd is not an existing folder on this host",
        );
    }
    if request.label.as_deref().is_some_and(|label| !is_valid_label(label)) {
        return invalid(request.request_id, "label must not be blank or contain control characters");
    }
    let mut params = json!({"cwd": request.cwd, "focus": false});
    if let Some(label) = request.label {
        params["label"] = json!(label);
    }
    match herdr.request_waiting("workspace.create", params, CREATION_WAIT).await {
        Ok(result) => {
            let (workspace_id, root_pane_id) = created_workspace(&result);
            ServerMessage::WorkspaceCreateResult(WorkspaceCreateResult {
                request_id: request.request_id,
                workspace_id,
                root_pane_id,
            })
        }
        Err(failure) => change_error(request.request_id, "workspace.create", failure),
    }
}

/// 重新命名 workspace,回傳 herdr 實際保存的名稱。
pub async fn workspace_rename(herdr: &HerdrClient, request: WorkspaceRename) -> ServerMessage {
    if !is_valid_id(&request.workspace_id) || !is_valid_label(&request.label) {
        return invalid(request.request_id, "invalid workspace_id or label");
    }
    let params = json!({"workspace_id": request.workspace_id, "label": request.label});
    match herdr.request("workspace.rename", params).await {
        Ok(result) => ServerMessage::WorkspaceRenameResult(WorkspaceRenameResult {
            request_id: request.request_id,
            label: result["workspace"]["label"].as_str().map(str::to_owned),
        }),
        Err(failure) => change_error(request.request_id, "workspace.rename", failure),
    }
}

/// 重新命名 tab,回傳 herdr 實際保存的名稱(herdr 回的 result 沒有 tab.label 時省略)。
pub async fn tab_rename(herdr: &HerdrClient, request: TabRename) -> ServerMessage {
    if !is_valid_id(&request.tab_id) || !is_valid_label(&request.label) {
        return invalid(request.request_id, "invalid tab_id or label");
    }
    let params = json!({"tab_id": request.tab_id, "label": request.label});
    match herdr.request("tab.rename", params).await {
        Ok(result) => ServerMessage::TabRenameResult(TabRenameResult {
            request_id: request.request_id,
            label: result["tab"]["label"].as_str().map(str::to_owned),
        }),
        Err(failure) => change_error(request.request_id, "tab.rename", failure),
    }
}

/// 在既有 workspace 新增 tab,回傳 tab 與 root pane。
pub async fn tab_create(herdr: &HerdrClient, request: TabCreate) -> ServerMessage {
    if !is_valid_id(&request.workspace_id) || request.label.as_deref().is_some_and(|label| !is_valid_label(label)) {
        return invalid(request.request_id, "invalid workspace_id or label");
    }
    let mut params = json!({"workspace_id": request.workspace_id, "focus": false});
    if let Some(label) = request.label {
        params["label"] = json!(label);
    }
    match herdr.request("tab.create", params).await {
        Ok(result) => ServerMessage::TabCreateResult(TabCreateResult {
            request_id: request.request_id,
            tab_id: result["tab"]["tab_id"].as_str().unwrap_or_default().to_owned(),
            root_pane_id: result["root_pane"]["pane_id"].as_str().unwrap_or_default().to_owned(),
        }),
        Err(failure) => change_error(request.request_id, "tab.create", failure),
    }
}

/// 關閉 tab。
pub async fn tab_close(herdr: &HerdrClient, request: TabClose) -> ServerMessage {
    if !is_valid_id(&request.tab_id) {
        return invalid(request.request_id, "invalid tab_id");
    }
    match herdr.request("tab.close", json!({"tab_id": request.tab_id})).await {
        Ok(_) => ServerMessage::TabCloseResult(TabCloseResult {
            request_id: request.request_id,
        }),
        Err(failure) => change_error(request.request_id, "tab.close", failure),
    }
}

/// 關閉 workspace(不連同 worktree 群組)。
pub(crate) async fn workspace_close(herdr: &HerdrState, request: WorkspaceClose) -> ServerMessage {
    if !is_valid_id(&request.workspace_id) {
        return invalid(request.request_id, "invalid workspace_id");
    }
    match herdr.client().request("workspace.close", json!({"workspace_id": request.workspace_id})).await {
        Ok(_) => ServerMessage::WorkspaceCloseResult(WorkspaceCloseResult {
            request_id: request.request_id,
        }),
        Err(failure) => {
            let mut reply = change_error(request.request_id, "workspace.close", failure);
            if let ServerMessage::ErrorMessage(error) = &mut reply
                && error.herdr_code.as_deref() == Some("workspace_group_close_required")
            {
                let snapshot = tokio::time::timeout(OPEN_WORKTREES_WAIT, herdr.snapshot()).await;
                error.open_worktrees = snapshot
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|snapshot| open_worktrees(&snapshot, &request.workspace_id));
            }
            reply
        }
    }
}

/// 擋住關閉 `closing` 的 worktree,判斷和 herdr 0.9.4 之後相同:`closing` 是主要的 checkout,同一個 repo 的其他 Workspace 都是 worktree。
/// 被擋下之後列表又變了、欄位不全,都是不知道。
fn open_worktrees(snapshot: &HerdrSnapshot, closing: &str) -> Option<Vec<Workspace>> {
    let is_closing = |workspace: &&HerdrWorkspace| workspace.workspace_id.as_deref() == Some(closing);
    let main = snapshot.workspaces.iter().find(is_closing)?.worktree.as_ref()?;
    let repo = main.repo_key.as_deref().filter(|_| main.is_linked == Some(false))?;
    let others = snapshot.workspaces.iter().filter(|workspace| !is_closing(workspace));
    let open = others
        .filter_map(|workspace| workspace.worktree.as_ref().map(|worktree| (workspace, worktree)))
        .filter(|(_, worktree)| worktree.repo_key.as_deref().is_none_or(|key| key == repo))
        .map(|(workspace, worktree)| {
            let is_known = worktree.repo_key.is_some() && worktree.is_linked == Some(true);
            is_known.then_some(Workspace {
                workspace_id: workspace.workspace_id.clone()?,
                label: workspace.label.clone()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!open.is_empty()).then_some(open)
}

/// 以 workspace 的 repo 建立 worktree 並開成新的 workspace。
pub async fn worktree_create(herdr: &HerdrClient, request: WorktreeCreate) -> ServerMessage {
    if !is_valid_id(&request.workspace_id) || !is_valid_branch(&request.branch) {
        return invalid(request.request_id, "invalid workspace_id or branch");
    }
    let params = json!({"workspace_id": request.workspace_id, "branch": request.branch, "focus": false});
    match herdr.request_waiting("worktree.create", params, CREATION_WAIT).await {
        Ok(result) => {
            let (workspace_id, root_pane_id) = created_workspace(&result);
            ServerMessage::WorktreeCreateResult(WorktreeCreateResult {
                request_id: request.request_id,
                workspace_id,
                root_pane_id,
            })
        }
        Err(failure) => change_error(request.request_id, "worktree.create", failure),
    }
}

/// 啟動 Agent 時要讀的主機資料:對話紀錄與設定的位置、Antigravity 的模型清單。
pub struct LaunchSources<'a> {
    pub transcripts: &'a TranscriptEnvironment,
    pub antigravity: &'a crate::antigravity_models::AntigravityModels,
}

/// 在 pane 的 shell 啟動 Agent。
pub async fn agent_start(herdr: &HerdrClient, request: AgentStart, launch: &LaunchSources<'_>, state_directory: &Path) -> ServerMessage {
    let transcripts = launch.transcripts;
    let timeout_is_valid = request.timeout_ms.is_none_or(|timeout| AGENT_START_TIMEOUT_MS.contains(&timeout));
    if !is_valid_id(&request.pane_id) || !is_valid_id(&request.name) || !is_valid_agent_kind(&request.kind) || !timeout_is_valid {
        return invalid(request.request_id, "invalid pane_id, name, kind or timeout_ms");
    }
    let agent = AgentKind::from_herdr(&request.kind);
    if request.permission_mode.is_some() && agent != Some(AgentKind::Claude) {
        return invalid(request.request_id, "permission_mode is only for claude");
    }
    let resume = match request.resume_session.as_deref().map(|session| resume_kind(agent, session)) {
        None => None,
        Some(Some(resume)) => Some(resume),
        Some(None) => return invalid(request.request_id, "resume_session needs a claude or codex session id (letters, digits and -)"),
    };
    let checked = match agent_arguments::check(&request.kind, request.args.as_deref().unwrap_or_default()) {
        Ok(checked) => checked,
        Err(position) => return argument_not_allowed(request.request_id, &format!("args[{position}] is not allowed for {}", request.kind)),
    };
    if checked.resumes && resume.is_some() {
        return argument_not_allowed(request.request_id, "args cannot resume together with resume_session");
    }
    if checked.permission_mode.is_some() && request.permission_mode.is_some() {
        return argument_not_allowed(request.request_id, "args cannot repeat permission_mode");
    }
    let asks_bypass = request.permission_mode == Some(ClaudePermissionMode::BypassPermissions)
        || checked.permission_mode.as_deref() == Some(agent_arguments::BYPASS_PERMISSIONS);
    if asks_bypass {
        let directory = state_directory.to_owned();
        if !blocking(move || host_policy::allows_bypass_permissions(&directory)).await {
            return error(
                Some(request.request_id),
                ErrorCode::BypassPermissionsDisabled,
                "bypassPermissions is turned off on this host",
            );
        }
    }
    let selected = match chosen_launch_options(&request, &checked.arguments, launch, resume.is_some() || checked.resumes).await {
        Ok(selected) => selected,
        Err(reply) => return *reply,
    };
    let resumed_session = match (resume.clone(), checked.resume_session.clone()) {
        (Some((_, session)), _) | (None, Some(session)) => Some(session),
        (None, None) => None,
    };
    if let Some(session) = resumed_session {
        let environment = transcripts.clone();
        if !blocking(move || session_exists(&environment, agent, &session)).await {
            return error(
                Some(request.request_id),
                ErrorCode::TranscriptAbsent,
                "no transcript for the session to resume on this host",
            );
        }
    }
    let mut params = json!({"name": request.name, "kind": request.kind, "pane_id": request.pane_id});
    let mut args = Vec::new();
    // Codex 固定帶 --no-daemon(herdr 官方建議);續接時順序是 `codex --no-daemon resume <id>`。
    if agent == Some(AgentKind::Codex) {
        args.push(json!("--no-daemon"));
    }
    if let Some(permission_mode) = request.permission_mode {
        args.extend([json!("--permission-mode"), json!(permission_mode)]);
    }
    args.extend(selected.into_iter().map(Value::String));
    args.extend(checked.arguments.into_iter().map(Value::String));
    match resume {
        Some((ResumableAgentKind::Claude, session)) => args.extend([json!("--resume"), json!(session)]),
        Some((ResumableAgentKind::Codex, session)) => args.extend([json!("resume"), json!(session)]),
        Some((ResumableAgentKind::Unrecognized, _)) | None => {}
    }
    if !args.is_empty() {
        params["args"] = json!(args);
    }
    let mut herdr_wait = Duration::from_millis(DEFAULT_AGENT_START_TIMEOUT_MS);
    if let Some(timeout) = request.timeout_ms {
        params["timeout_ms"] = json!(timeout);
        herdr_wait = Duration::from_millis(timeout.unsigned_abs());
    }
    // 絕不比 herdr 先放棄：否則 app 重試會在同一個 pane 再啟動一個 Agent。
    match herdr.request_waiting("agent.start", params, herdr_wait + CREATION_WAIT).await {
        Ok(_) => {
            let launch_pending = wait_until_launched(herdr, &request.name, herdr_wait).await;
            ServerMessage::AgentStartResult(AgentStartResult {
                request_id: request.request_id,
                launch_pending,
            })
        }
        Err(failure) => change_error(request.request_id, "agent.start", failure),
    }
}

/// 啟動時選的模型與推理強度(#413):值只收主機自己清單裡的,旗標由主機產生;沒選就是空的。
async fn chosen_launch_options(
    request: &AgentStart,
    arguments: &[String],
    launch: &LaunchSources<'_>,
    resumes: bool,
) -> Result<Vec<String>, Box<ServerMessage>> {
    if request.model.is_none() && request.effort.is_none() {
        return Ok(Vec::new());
    }
    let id = || request.request_id.clone();
    let Some(launcher) = launch_options::Launcher::from_kind(&request.kind) else {
        return Err(Box::new(error(
            Some(id()),
            ErrorCode::LaunchOptionsUnsupported,
            "this agent has no launch options",
        )));
    };
    if request.effort.is_some() && !launcher.has_effort() {
        return Err(Box::new(invalid(id(), "effort is part of the model name for this agent")));
    }
    if launch_options::conflicts_with_args(launcher, arguments, request.model.is_some(), request.effort.is_some()) {
        return Err(Box::new(argument_not_allowed(id(), "args cannot repeat model or effort")));
    }
    let process_sets_effort = std::env::var_os("CLAUDE_CODE_EFFORT_LEVEL").is_some_and(|value| !value.is_empty());
    let Some(options) = launch_options::read(launcher, launch.transcripts, launch.antigravity, process_sets_effort).await else {
        return Err(Box::new(error(
            Some(id()),
            ErrorCode::LaunchOptionsUnsupported,
            "no model list for this agent on this host",
        )));
    };
    if resumes {
        let support = launcher.resume_support();
        if (request.model.is_some() && !support.model) || (request.effort.is_some() && !support.effort) {
            return Err(Box::new(error(
                Some(id()),
                ErrorCode::LaunchOptionsUnsupported,
                "this agent does not apply model or effort when resuming",
            )));
        }
    }
    if let Err(message) = launch_options::validate(&options, request.model.as_deref(), request.effort.as_deref()) {
        return Err(Box::new(error(Some(id()), ErrorCode::ValueNotOffered, message)));
    }
    Ok(launch_options::flags(launcher, request.model.as_deref(), request.effort.as_deref()))
}

/// herdr 的 agent.start 立刻回成功(agent 帶 launch_pending)，不等就緒:輪詢 agent.get 到 launch_pending 消失(回 false)、
/// 停在 blocked(例如資料夾尚未信任，等不到就緒，回 true)或超過 budget(回 true);讀不到狀態時保守回 true。
async fn wait_until_launched(herdr: &HerdrClient, name: &str, budget: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let Ok(result) = herdr.request("agent.get", json!({"target": name})).await else {
            return true;
        };
        let agent = &result["agent"];
        if agent["launch_pending"].as_bool() != Some(true) {
            return false;
        }
        if agent["agent_status"] == "blocked" || tokio::time::Instant::now() >= deadline {
            return true;
        }
        tokio::time::sleep(LAUNCH_POLL_INTERVAL).await;
    }
}

/// 可以續接的 Agent 與安全的 session id;不行時 None。
fn resume_kind(agent: Option<AgentKind>, session: &str) -> Option<(ResumableAgentKind, String)> {
    let kind = match agent? {
        AgentKind::Claude => ResumableAgentKind::Claude,
        AgentKind::Codex => ResumableAgentKind::Codex,
        _ => return None,
    };
    session_history::is_safe_id(session).then(|| (kind, session.to_owned()))
}

/// herdr 以 kind 當執行檔名稱，只收小寫英數字。
fn is_valid_agent_kind(kind: &str) -> bool {
    !kind.is_empty() && kind.len() <= 32 && kind.chars().all(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
}

/// 擋掉會被當成選項或 git 不接受的名稱;其餘交給 git 判斷。
fn is_valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= MAX_BRANCH_LENGTH
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch
            .chars()
            .any(|character| character.is_whitespace() || character.is_control() || matches!(character, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}

/// herdr 的 workspace／pane id:規則同 Pane 終端機的 target。
fn is_valid_id(id: &str) -> bool {
    pane_terminal::is_valid_target(id)
}

/// herdr 遇到不存在的資料夾會改開家目錄，所以先確認。
async fn is_existing_folder(cwd: &str) -> bool {
    let folder = PathBuf::from(cwd);
    blocking(move || folder.is_dir()).await
}

fn is_valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.chars().count() <= MAX_LABEL_LENGTH && !has_control_characters(label)
}

fn has_control_characters(text: &str) -> bool {
    text.chars().any(char::is_control)
}

/// 要續接的 session 在這台主機有對話紀錄(herdr 對不存在的 session 一樣回已啟動)。
fn session_exists(environment: &TranscriptEnvironment, agent: Option<AgentKind>, session: &str) -> bool {
    match agent {
        Some(AgentKind::Claude) => session_history::exists(environment, ResumableAgentKind::Claude, session),
        Some(AgentKind::Codex) => session_history::exists(environment, ResumableAgentKind::Codex, session),
        Some(AgentKind::Antigravity) => session_history::antigravity_conversation_exists(environment, session),
        _ => false,
    }
}

fn argument_not_allowed(request_id: String, message: &str) -> ServerMessage {
    error(Some(request_id), ErrorCode::AgentArgumentNotAllowed, message)
}

fn invalid(request_id: String, message: &str) -> ServerMessage {
    error(Some(request_id), ErrorCode::InvalidMessage, message)
}

/// `workspace_created` 與 `worktree_created` 共用的 workspace id 與 root pane id。
fn created_workspace(result: &Value) -> (String, String) {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    (text(&result["workspace"]["workspace_id"]), text(&result["root_pane"]["pane_id"]))
}

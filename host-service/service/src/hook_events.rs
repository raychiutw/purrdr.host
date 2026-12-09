//! Claude hook 事件的入口(raychiutw/purrdr.host#128、purrdr.ios#ADR-0020):`POST /v1/hook`。
//!
//! hook(`claude_hook.rs`)以主機服務資料夾裡的 `hook-token` 認證，只有本人讀得到。收到事件只依工具呼叫的開始、結束與一輪結束
//! 通知 `agent_requests`(權限請求與提問靠它知道 TUI 是否先答);不讀取也不保存對話紀錄(ADR-0024)。

use std::io;
use std::path::{Component, Path};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use subtle::ConstantTimeEq;

use crate::agent_requests::Resolution;
use crate::device_store::{create_private_directory, write_private_file};
use crate::http::{ServiceContext, bearer_token, error_response};
use crate::permission_request::{AntigravityHookRequest, PermissionHookRequest};
use crate::protocol::ErrorCode;
use crate::text_format::hex;
use crate::transcript;

/// hook 交事件的路徑(POST,`Authorization: Bearer <hook 權杖>`)。
pub const HOOK_PATH: &str = "/v1/hook";
/// `PermissionRequest` hook 交權限請求並等回答的路徑(長連線:回 200 帶 hook 輸出，或 204 什麼都不輸出)。
pub const PERMISSION_PATH: &str = "/v1/hook/permission";

/// Antigravity 的 `PreToolUse` hook(`antigravity_hook.rs`)交工具呼叫並等回答的路徑(長連線，回應同 [`PERMISSION_PATH`])。
pub const ANTIGRAVITY_PERMISSION_PATH: &str = "/v1/hook/antigravity";

const TOKEN_FILE: &str = "hook-token";
const TOKEN_BYTES: usize = 32;
/// 事件本文上限;hook 只送幾個欄位。
const MAX_BODY_BYTES: usize = 64 * 1024;
/// 權限請求本文上限(含工具輸入，例如要寫入的檔案內容)。
const MAX_PERMISSION_BODY_BYTES: usize = 2 << 20;

/// hook 送來的事件(只含需要的欄位，不含工具輸入與輸出)。
#[derive(Debug, Deserialize)]
pub(crate) struct HookEvent {
    /// Claude 的 `hook_event_name`(PreToolUse、PostToolUse、Stop…)。
    pub event: String,
    pub session_id: String,
    pub transcript_path: String,
    /// herdr 的 `HERDR_PANE_ID`:只驗證有帶(沒帶回 400)，沒有人讀它。
    #[serde(rename = "pane_id")]
    pub _pane_id: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// `PreToolUse` 的工具輸入指紋(`claude_hook::input_digest`);權限請求靠它對上 `tool_use_id`。
    #[serde(default)]
    pub tool_input_digest: Option<String>,
}

/// 讀主機服務資料夾裡的 hook 權杖;沒有時產生新的並存成只有本人可讀的檔案。
pub(crate) fn load_or_create_token(state_directory: &Path) -> io::Result<String> {
    load_or_create_named_token(state_directory, TOKEN_FILE)
}

/// 同上,檔名由呼叫端決定(橋接權杖也用這個)。
pub(crate) fn load_or_create_named_token(state_directory: &Path, file_name: &str) -> io::Result<String> {
    let path = state_directory.join(file_name);
    match std::fs::read_to_string(&path) {
        Ok(saved) if !saved.trim().is_empty() => return Ok(saved.trim().to_owned()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut random = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let token = hex(&random);
    create_private_directory(state_directory)?;
    let temporary = state_directory.join(format!("{file_name}.tmp"));
    write_private_file(&temporary, token.as_bytes())?;
    std::fs::rename(&temporary, &path)?;
    Ok(token)
}

/// 對話紀錄路徑要是 Claude 專案資料夾裡的 `.jsonl`(不含 `..`、symlink 也不能指到外面)。
fn allowed_transcript(path: &str, projects: &Path) -> bool {
    let path = Path::new(path);
    let lexical = path.is_absolute()
        && path.extension().is_some_and(|extension| extension == "jsonl")
        && path
            .components()
            .all(|component| !matches!(component, Component::ParentDir | Component::CurDir))
        && path.starts_with(projects);
    if !lexical {
        return false;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(projects)) {
        (Ok(real), Ok(real_projects)) => real.starts_with(real_projects),
        // 檔案還不存在(新 session 的第一個事件):沒有東西可讀，也沒有 symlink 可繞。
        (Err(_), _) => true,
        (Ok(_), Err(_)) => false,
    }
}

/// hook 權杖不能用的原因。
enum HookTokenRejection {
    /// 主機服務沒有 hook 權杖(存不了)。
    Unavailable,
    /// 帶來的權杖不對。
    Invalid,
}

impl HookTokenRejection {
    /// 協定沒有 hook 專用的錯誤碼，權杖不對沿用 `device_token_invalid`(HTTP 401);內部以這個型別與裝置權杖區分。
    fn into_response(self) -> Response {
        match self {
            HookTokenRejection::Unavailable => error_response(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::InternalError, "hook token is not available"),
            HookTokenRejection::Invalid => error_response(StatusCode::UNAUTHORIZED, ErrorCode::DeviceTokenInvalid, "hook token is not valid"),
        }
    }
}

/// 驗證 hook 權杖;不合格時回要送的錯誤。
fn authorize(context: &ServiceContext, headers: &HeaderMap) -> Result<(), Box<Response>> {
    check_hook_token(context.hook_token.as_deref(), &bearer_token(headers).unwrap_or_default()).map_err(|rejection| Box::new(rejection.into_response()))
}

fn check_hook_token(expected: Option<&str>, presented: &str) -> Result<(), HookTokenRejection> {
    let expected = expected.ok_or(HookTokenRejection::Unavailable)?;
    if bool::from(presented.as_bytes().ct_eq(expected.as_bytes())) {
        Ok(())
    } else {
        Err(HookTokenRejection::Invalid)
    }
}

/// 對話紀錄要在 Claude 專案資料夾裡;不合格時回要送的錯誤。
fn authorize_transcript(context: &ServiceContext, transcript_path: &str) -> Result<(), Box<Response>> {
    authorize_transcript_in(
        transcript_path,
        &transcript::claude_projects(&context.transcripts),
        "transcript is not in the Claude projects folder",
    )
}

fn authorize_transcript_in(transcript_path: &str, folder: &Path, message: &str) -> Result<(), Box<Response>> {
    if allowed_transcript(transcript_path, folder) {
        return Ok(());
    }
    Err(Box::new(error_response(StatusCode::BAD_REQUEST, ErrorCode::TranscriptNotAllowed, message)))
}

pub(crate) async fn hook(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(rejection) = authorize(&context, &headers) {
        return *rejection;
    }
    let Some(event) = (body.len() <= MAX_BODY_BYTES)
        .then(|| serde_json::from_slice::<HookEvent>(&body).ok())
        .flatten()
    else {
        return error_response(StatusCode::BAD_REQUEST, ErrorCode::InvalidMessage, "body must be a hook event");
    };
    if let Err(rejection) = authorize_transcript(&context, &event.transcript_path) {
        return *rejection;
    }
    note_request_progress(&context, &event);
    StatusCode::NO_CONTENT.into_response()
}

/// 工具呼叫的開始、結束與一輪結束，決定等著的權限請求是不是已經被 TUI 答掉或不再有人等。
fn note_request_progress(context: &ServiceContext, event: &HookEvent) {
    match (event.event.as_str(), &event.tool_name, &event.tool_use_id, &event.tool_input_digest) {
        ("PreToolUse", Some(tool_name), Some(tool_use_id), Some(digest)) => {
            context.agent_requests.tool_started(&event.session_id, tool_name, digest, tool_use_id);
        }
        ("PostToolUse", _, Some(tool_use_id), _) => context.agent_requests.tool_finished(&event.session_id, tool_use_id),
        ("Stop", ..) => context.agent_requests.turn_ended(&event.session_id),
        _ => {}
    }
}

/// `PermissionRequest` hook:登記請求、等裝置回答。回答、TUI 先答、Agent 離開(hook 行程被結束，連線斷掉)、
/// 逾時，哪個先到哪個贏;沒有回答時回 204，hook 什麼都不輸出，Claude 照常在 TUI 問(逾時不放行)。
pub(crate) async fn permission(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(rejection) = authorize(&context, &headers) {
        return *rejection;
    }
    let Some(request) = (body.len() <= MAX_PERMISSION_BODY_BYTES)
        .then(|| serde_json::from_slice::<PermissionHookRequest>(&body).ok())
        .flatten()
    else {
        return error_response(StatusCode::BAD_REQUEST, ErrorCode::InvalidMessage, "body must be a permission request");
    };
    if let Err(rejection) = authorize_transcript(&context, &request.transcript_path) {
        return *rejection;
    }
    let seed = crate::question_request::seed(&request).unwrap_or_else(|| request.into_seed());
    let waiting = match context.agent_requests.open(seed) {
        Ok(waiting) => waiting,
        Err(failure) => {
            context.log.record(&format!("permission request was not opened: {failure}"));
            return StatusCode::NO_CONTENT.into_response();
        }
    };
    match waiting.wait(context.approval_wait).await {
        Resolution::Answered(output) => ([(CONTENT_TYPE, "application/json")], output.to_string()).into_response(),
        Resolution::Closed => StatusCode::NO_CONTENT.into_response(),
    }
}

/// Antigravity 的 `PreToolUse` hook(raychiutw/purrdr.host#207):沒有裝置在收權限請求就立刻回 204(hook 不輸出，
/// agy 照自己的規則決定);有就登記請求、等裝置回答。回答、Agent 離開(Esc 結束 hook 程序，連線斷掉)、最後一個裝置離開、
/// 逾時，哪個先到哪個贏;沒有回答時回 204。hook 在等時 agy 不顯示 TUI 提示，所以不能讓沒人看的請求一直等。
pub(crate) async fn antigravity_permission(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(rejection) = authorize(&context, &headers) {
        return *rejection;
    }
    let Some(request) = (body.len() <= MAX_PERMISSION_BODY_BYTES)
        .then(|| serde_json::from_slice::<AntigravityHookRequest>(&body).ok())
        .flatten()
    else {
        return error_response(StatusCode::BAD_REQUEST, ErrorCode::InvalidMessage, "body must be an Antigravity tool call");
    };
    if let Err(rejection) = authorize_transcript_in(
        &request.transcript_path,
        &transcript::antigravity_brain(&context.transcripts),
        "transcript is not in the Antigravity brain folder",
    ) {
        return *rejection;
    }
    let waiting = match context.agent_requests.open_when_listened(request.into_seed()) {
        Ok(Some(waiting)) => waiting,
        Ok(None) => return StatusCode::NO_CONTENT.into_response(),
        Err(failure) => {
            context.log.record(&format!("Antigravity tool call was not opened: {failure}"));
            return StatusCode::NO_CONTENT.into_response();
        }
    };
    match waiting.wait(context.approval_wait).await {
        Resolution::Answered(output) => ([(CONTENT_TYPE, "application/json")], output.to_string()).into_response(),
        Resolution::Closed => StatusCode::NO_CONTENT.into_response(),
    }
}

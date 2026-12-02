//! Claude hook 事件的入口(raychiutw/purrdr.host#128、ADR-0020):`POST /v1/hook`。
//!
//! hook(`claude_hook.rs`)以主機服務資料夾裡的 `hook-token` 認證，只有本人讀得到。收到事件就把該 session 的對話紀錄
//! 收進事件日誌(分批文字，內容以對話紀錄為準，同一則訊息不會重複記),並把事件發給 [`HookEvents`] 的訂閱者
//! (手機核准、提問等後續功能接在這裡)。

use std::io;
use std::path::{Component, Path};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::agent_kind::AgentKind;
use crate::device_store::{create_private_directory, write_private_file};
use crate::http::{ServiceContext, bearer_token, blocking, error_response};
use crate::protocol::ErrorCode;
use crate::text_format::hex;
use crate::transcript::{self, TranscriptFailure};

/// hook 交事件的路徑(POST,`Authorization: Bearer <hook 權杖>`)。
pub const HOOK_PATH: &str = "/v1/hook";

const TOKEN_FILE: &str = "hook-token";
const TOKEN_BYTES: usize = 32;
/// 事件本文上限;hook 只送幾個欄位。
const MAX_BODY_BYTES: usize = 64 * 1024;
/// 訂閱者落後時最多留幾個事件。
const EVENT_CAPACITY: usize = 256;

/// hook 送來的事件(只含需要的欄位，不含工具輸入與輸出)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HookEvent {
    /// Claude 的 `hook_event_name`(PreToolUse、PostToolUse、Stop…)。
    pub event: String,
    pub session_id: String,
    pub transcript_path: String,
    #[serde(default)]
    pub cwd: Option<String>,
    /// herdr 的 `HERDR_PANE_ID`。
    pub pane_id: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
}

/// 收到的 hook 事件，供其他功能訂閱。
#[derive(Clone)]
pub(crate) struct HookEvents {
    sender: tokio::sync::broadcast::Sender<HookEvent>,
}

impl Default for HookEvents {
    fn default() -> Self {
        HookEvents {
            sender: tokio::sync::broadcast::channel(EVENT_CAPACITY).0,
        }
    }
}

impl HookEvents {
    #[allow(dead_code, reason = "手機核准與提問(raychiutw/purrdr.host#129、#151)訂閱事件")]
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
        self.sender.subscribe()
    }

    fn publish(&self, event: HookEvent) {
        let _ = self.sender.send(event);
    }
}

/// 讀主機服務資料夾裡的 hook 權杖;沒有時產生新的並存成只有本人可讀的檔案。
pub(crate) fn load_or_create_token(state_directory: &Path) -> io::Result<String> {
    let path = state_directory.join(TOKEN_FILE);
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
    let temporary = state_directory.join(format!("{TOKEN_FILE}.tmp"));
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

pub(crate) async fn hook(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(expected) = context.hook_token.as_deref() else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::InternalError, "hook token is not available");
    };
    let presented = bearer_token(&headers).unwrap_or_default();
    if !bool::from(presented.as_bytes().ct_eq(expected.as_bytes())) {
        return error_response(StatusCode::UNAUTHORIZED, ErrorCode::DeviceTokenInvalid, "hook token is not valid");
    }
    let Some(event) = (body.len() <= MAX_BODY_BYTES)
        .then(|| serde_json::from_slice::<HookEvent>(&body).ok())
        .flatten()
    else {
        return error_response(StatusCode::BAD_REQUEST, ErrorCode::InvalidMessage, "body must be a hook event");
    };
    let projects = transcript::claude_projects(&context.transcripts);
    if !allowed_transcript(&event.transcript_path, &projects) {
        return error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::TranscriptNotAllowed,
            "transcript is not in the Claude projects folder",
        );
    }
    if let Some(journal) = context.journal.clone() {
        let path = event.transcript_path.clone();
        match blocking(move || journal.ingest(&path, AgentKind::Claude)).await {
            Ok(()) | Err(TranscriptFailure::Absent) => {}
            Err(failure) => context.log.record(&format!("hook event: transcript was not ingested: {failure:?}")),
        }
    }
    context.hook_events.publish(event);
    StatusCode::NO_CONTENT.into_response()
}

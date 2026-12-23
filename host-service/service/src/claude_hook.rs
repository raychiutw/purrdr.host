//! `purrdr-host-service claude-hook`:Claude Code 的 hook 指令(raychiutw/purrdr.host#128、purrdr.ios#ADR-0020)。
//!
//! 只對 herdr Pane 內的 session 作用(`HERDR_ENV=1` 且有 `HERDR_PANE_ID`);把事件的必要欄位以
//! `POST /v1/hook` 交給本機的主機服務(埠取自 `running.json`、權杖取自 `hook-token`)。任何出錯都放手：
//! 結束碼 0、不輸出，Claude 照常運作;連線與等待都有短逾時，不拖慢 Claude。
//!
//! 例外是 `PermissionRequest`(raychiutw/purrdr.host#129):交給主機服務後一直等裝置回答，有回答就把決定印到 stdout;
//! 沒有回答(TUI 先答、逾時、主機服務停掉、連線出錯)就什麼都不輸出，Claude 照常在 TUI 問。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use crate::hook_events::{HOOK_PATH, PERMISSION_PATH};
use crate::running_service;
use crate::state_directory::default_state_directory;

/// 讀 stdin 的上限;Claude 的輸入含工具輸入，可能很大，超過就放手。
pub(crate) const MAX_INPUT_BYTES: u64 = 4 << 20;
/// 整個請求的逾時(主機服務在本機，正常是幾毫秒)。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// 權限請求只限制連線時間;等回答的時間由 Claude 的 `timeout` 與主機服務決定。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 這個程序的環境:herdr Pane 資訊與家目錄。
pub struct HookEnvironment {
    pub pane_id: Option<String>,
    pub in_herdr: bool,
    pub home: Option<PathBuf>,
}

impl HookEnvironment {
    pub fn from_process() -> Self {
        let variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        HookEnvironment {
            pane_id: variable("HERDR_PANE_ID"),
            in_herdr: variable("HERDR_ENV").as_deref() == Some("1"),
            home: variable(home_variable).map(PathBuf::from),
        }
    }
}

/// 以這個程序的環境執行;永遠回成功。
pub fn run_from_process() -> ExitCode {
    let environment = HookEnvironment::from_process();
    if environment.in_herdr && environment.pane_id.is_some() {
        let mut input = Vec::new();
        if std::io::stdin().take(MAX_INPUT_BYTES).read_to_end(&mut input).is_ok()
            && let Ok(Some(output)) = std::panic::catch_unwind(|| forward(&environment, &input))
        {
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(output.as_bytes()).and_then(|()| stdout.flush());
        }
    }
    ExitCode::SUCCESS
}

/// 把事件交給主機服務;失敗不回報。權限請求有回答時回傳要印出的決定。
fn forward(environment: &HookEnvironment, input: &[u8]) -> Option<String> {
    let pane_id = environment.pane_id.as_deref()?;
    let parsed: Value = serde_json::from_slice(input).ok()?;
    let waits_for_answer = parsed.get("hook_event_name").and_then(Value::as_str) == Some("PermissionRequest");
    let (path, payload) = if waits_for_answer {
        (PERMISSION_PATH, permission_payload(&parsed, pane_id)?)
    } else {
        (HOOK_PATH, payload(&parsed, pane_id)?)
    };
    post(environment, path, &payload, waits_for_answer)
}

/// 以 hook 權杖把 `payload` 交給本機的主機服務。`waits_for_answer` 時只限制連線時間(等回答的時間由 Agent 的
/// `timeout` 與主機服務決定)，回 200 時回傳本文(要印給 Agent 的決定);其他情況一律 `None`。
pub(crate) fn post(environment: &HookEnvironment, path: &str, payload: &Value, waits_for_answer: bool) -> Option<String> {
    let state_directory = default_state_directory(environment.home.as_deref()?);
    let port = running_service::read(&state_directory)?.port;
    let token = read_token(&state_directory)?;
    let mut response = http_agent(waits_for_answer)
        .post(&format!("http://127.0.0.1:{port}{path}"))
        .header("Authorization", &format!("Bearer {token}"))
        .content_type("application/json")
        .send(payload.to_string())
        .ok()?;
    if waits_for_answer && response.status() == 200 {
        return response.body_mut().read_to_string().ok().filter(|output| !output.trim().is_empty());
    }
    None
}

/// [`post`] 用的 HTTP client;公開是為了讓測試驗實際採用的逾時(hook 是另一個程序,注入不了時鐘)。
pub fn http_agent(waits_for_answer: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder().http_status_as_error(false);
    if waits_for_answer {
        config.timeout_connect(Some(CONNECT_TIMEOUT)).build().into()
    } else {
        config.timeout_global(Some(REQUEST_TIMEOUT)).build().into()
    }
}

fn read_token(state_directory: &Path) -> Option<String> {
    let token = std::fs::read_to_string(state_directory.join("hook-token")).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// 工具輸入的指紋:`PreToolUse`(有 `tool_use_id`)與 `PermissionRequest`(沒有)靠它對上同一次工具呼叫。
pub fn input_digest(tool_input: &Value) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(tool_input.to_string().as_bytes());
    crate::text_format::hex(&digest[..16])
}

/// 權限請求要讓裝置看到工具輸入與 Claude 的選項,所以整個帶過去(只送到本機的主機服務)。
fn permission_payload(parsed: &Value, pane_id: &str) -> Option<Value> {
    let text = |key: &str| parsed.get(key).and_then(Value::as_str);
    let mut payload = session_payload(parsed, pane_id)?;
    payload["tool_name"] = json!(text("tool_name")?);
    payload["tool_input"] = parsed.get("tool_input").cloned().unwrap_or(Value::Null);
    payload["permission_suggestions"] = parsed.get("permission_suggestions").cloned().unwrap_or_else(|| json!([]));
    Some(payload)
}

/// 每種 hook 輸入都有的欄位:session、對話紀錄路徑與 herdr Pane。
fn session_payload(parsed: &Value, pane_id: &str) -> Option<Value> {
    let text = |key: &str| parsed.get(key).and_then(Value::as_str);
    Some(json!({
        "session_id": text("session_id")?,
        "transcript_path": text("transcript_path")?,
        "pane_id": pane_id,
    }))
}

/// Claude 交給 hook 的輸入只取要用的欄位(工具輸入只留指紋，不送內容)。
fn payload(parsed: &Value, pane_id: &str) -> Option<Value> {
    let text = |key: &str| parsed.get(key).and_then(Value::as_str);
    let mut payload = session_payload(parsed, pane_id)?;
    payload["event"] = json!(text("hook_event_name")?);
    for (field, key) in [("cwd", "cwd"), ("tool_name", "tool_name"), ("tool_use_id", "tool_use_id")] {
        if let Some(value) = text(key) {
            payload[field] = json!(value);
        }
    }
    if let Some(tool_input) = parsed.get("tool_input") {
        payload["tool_input_digest"] = json!(input_digest(tool_input));
    }
    Some(payload)
}

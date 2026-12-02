//! `purrdr-host-service claude-hook`:Claude Code 的 hook 指令(raychiutw/purrdr.host#128、ADR-0020)。
//!
//! 只對 herdr Pane 內的 session 作用(`HERDR_ENV=1` 且有 `HERDR_PANE_ID`);把事件的必要欄位以
//! `POST /v1/hook` 交給本機的主機服務(埠取自 `running.json`、權杖取自 `hook-token`)。任何出錯都放手：
//! 結束碼 0、不輸出，Claude 照常運作;連線與等待都有短逾時，不拖慢 Claude。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use crate::hook_events::HOOK_PATH;
use crate::running_service;
use crate::state_directory::default_state_directory;

/// 讀 stdin 的上限;Claude 的輸入含工具輸入，可能很大，超過就放手。
const MAX_INPUT_BYTES: u64 = 4 << 20;
/// 整個請求的逾時(主機服務在本機，正常是幾毫秒)。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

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
        if std::io::stdin().take(MAX_INPUT_BYTES).read_to_end(&mut input).is_ok() {
            let _ = std::panic::catch_unwind(|| forward(&environment, &input));
        }
    }
    ExitCode::SUCCESS
}

/// 把事件交給主機服務;失敗不回報。
fn forward(environment: &HookEnvironment, input: &[u8]) -> Option<()> {
    let pane_id = environment.pane_id.as_deref()?;
    let payload = payload(input, pane_id)?;
    let state_directory = default_state_directory(environment.home.as_deref()?);
    let port = running_service::read(&state_directory)?.port;
    let token = read_token(&state_directory)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    agent
        .post(&format!("http://127.0.0.1:{port}{HOOK_PATH}"))
        .header("Authorization", &format!("Bearer {token}"))
        .content_type("application/json")
        .send(payload.to_string())
        .ok()
        .map(|_| ())
}

fn read_token(state_directory: &Path) -> Option<String> {
    let token = std::fs::read_to_string(state_directory.join("hook-token")).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// Claude 交給 hook 的輸入只取要用的欄位(不含工具輸入與輸出)。
fn payload(input: &[u8], pane_id: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_slice(input).ok()?;
    let text = |key: &str| parsed.get(key).and_then(Value::as_str);
    let mut payload = json!({
        "event": text("hook_event_name")?,
        "session_id": text("session_id")?,
        "transcript_path": text("transcript_path")?,
        "pane_id": pane_id,
    });
    for (field, key) in [("cwd", "cwd"), ("tool_name", "tool_name"), ("tool_use_id", "tool_use_id")] {
        if let Some(value) = text(key) {
            payload[field] = json!(value);
        }
    }
    Some(payload)
}

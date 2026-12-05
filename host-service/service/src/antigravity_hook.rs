//! `purrdr-host-service antigravity-hook`:Antigravity(`agy`)的 `PreToolUse` hook 指令(raychiutw/purrdr.host#207)。
//!
//! 只對 herdr Pane 內的 session 作用(`HERDR_ENV=1` 且有 `HERDR_PANE_ID`);把工具呼叫交給本機的主機服務
//! (`POST /v1/hook/antigravity`,埠與權杖同 `claude-hook`)，等手機回答。有回答就把決定印到 stdout
//! (允許是 `{"decision":"auto_approve"}`、拒絕是 `{"decision":"deny","reason":…}`);沒有回答(沒有裝置在等、
//! 逾時、主機服務停掉、連線出錯)就**什麼都不輸出**,結束碼 0。
//!
//! agy 1.5.25 實測(`fixtures/antigravity-1.5.25/hooks/README.md`):沒有輸出、輸出不是 JSON、結束碼非 0、
//! 逾時都等於 hook 沒意見，agy 照自己的權限規則決定(需要時在 TUI 問);輸出 `{}` 反而會被當成拒絕，所以不能印。
//! hook 在等的時候 agy 不會顯示 TUI 核准提示(畫面是「Running command…」,Esc 可中斷並結束 hook 程序)。

use std::io::{Read, Write};
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::claude_hook::{HookEnvironment, MAX_INPUT_BYTES, post};
use crate::hook_events::ANTIGRAVITY_PERMISSION_PATH;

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

fn forward(environment: &HookEnvironment, input: &[u8]) -> Option<String> {
    let pane_id = environment.pane_id.as_deref()?;
    let parsed: Value = serde_json::from_slice(input).ok()?;
    post(environment, ANTIGRAVITY_PERMISSION_PATH, &payload(&parsed, pane_id)?, true)
}

/// agy 的 hook 輸入(camelCase)只取要用的欄位;工具輸入整個帶過去，讓裝置看得到要執行什麼(只送到本機的主機服務)。
fn payload(parsed: &Value, pane_id: &str) -> Option<Value> {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    if parsed.get("hookEventName").and_then(Value::as_str) != Some("PreToolUse") {
        return None;
    }
    let tool_call = parsed.get("toolCall")?;
    Some(json!({
        "session_id": text(parsed, "conversationId")?,
        "transcript_path": text(parsed, "transcriptPath")?,
        "pane_id": pane_id,
        "tool_name": text(tool_call, "name")?,
        "tool_call_id": text(tool_call, "id"),
        "tool_input": tool_call.get("args").cloned().unwrap_or_else(|| json!({})),
    }))
}

//! 沒辦法詢問時的安裝與 `--json` 輸出(raychiutw/purrdr.host#84)。
//!
//! 不詢問的條件只有:沒有終端機、`CI` 環境變數、`--yes`／`PURRDR_YES=1`、`--json`。
//! 刻意不偵測 `CLAUDECODE` 或其他特定 AI agent(見 spec #80)。

use serde_json::{Value, json};

use super::settings::{InstallSettings, Sourced};
use super::system::HostSystem;
use super::{InstallError, InstallOptions, Installed, Installer};

/// 要不要用終端機詢問使用者。`assume_yes` 已含 `PURRDR_YES=1`;`--json` 隱含不詢問。
pub fn asks_questions(assume_yes: bool, json: bool, environment: impl Fn(&str) -> Option<String>, stdin_terminal: bool, stdout_terminal: bool) -> bool {
    let in_ci = environment("CI").is_some_and(|value| !matches!(value.trim(), "" | "0" | "false"));
    !assume_yes && !json && !in_ci && stdin_terminal && stdout_terminal
}

/// 不詢問地安裝;安裝沒有需要同意的事,`--yes` 只用來跳過互動選單。
pub fn install_without_prompting<S: HostSystem>(installer: &mut Installer<S>, options: &InstallOptions) -> Result<Installed, InstallError> {
    installer.install(options)
}

fn sourced<T: Into<Value> + Clone>(setting: &Sourced<T>) -> Value {
    json!({ "value": setting.value.clone().into(), "source": setting.source.as_str() })
}

fn settings_json(settings: &InstallSettings) -> Value {
    json!({
        "port": sourced(&settings.port),
        "herdr_session": sourced(&settings.herdr_session),
        "auto_update": sourced(&settings.auto_update),
        "add_to_path": sourced(&settings.add_to_path),
    })
}

/// `--json` 成功時的輸出:各設定的值與來源、警告、配對指令與 SSH 橋接的執行檔。
pub fn success_json(installed: &Installed) -> Value {
    let command = installed.pair_command.strip_suffix(" pair").unwrap_or(&installed.pair_command);
    json!({
        "ok": true,
        "settings": settings_json(&installed.settings),
        "warnings": installed.warnings,
        "pair_command": installed.pair_command,
        "bridge_executable": installed.bridge_executable,
        "ignored_options": installed.ignored_options.iter().map(|option| json!({
            "name": option.name,
            "replacement": format!("{} {}", command, option.replacement),
        })).collect::<Vec<_>>(),
    })
}

/// `--json` 失敗時的輸出:錯誤種類與說明，加上重跑指令;已解析到設定時(`settings`)也帶上各項的值與來源。
pub fn failure_json(error: &InstallError, rerun: &str, settings: Option<&InstallSettings>) -> Value {
    let mut output = json!({
        "ok": false,
        "error": { "kind": error.kind(), "message": error.explain(rerun) },
        "rerun_command": rerun,
    });
    if let Some(settings) = settings {
        output["settings"] = settings_json(settings);
    }
    output
}

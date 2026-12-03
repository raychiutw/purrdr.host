//! `purrdr-host-service antigravity-statusline`:agy 的 status line 指令(raychiutw/purrdr.host#142)。
//!
//! 先存下用得到的欄位(`antigravity_usage::usage_record`／`session_record`),存檔失敗一律略過;
//! 再把同一份輸入交給使用者原本的 status line(`original-command`,安裝時從使用者自己的設定取得，不來自 app),
//! 輸出與結束碼原樣交回 agy。沒有原本的 status line 時不輸出。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::antigravity_usage::{FEATURE_DIRECTORY, SESSION_RETENTION, session_record, usage_record};
use crate::atomic_file::write_atomically;

/// 以這個程序的家目錄(Unix `HOME`、Windows `USERPROFILE`)執行。
pub fn run_from_process() -> ExitCode {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(variable).filter(|home| !home.is_empty()).map(PathBuf::from);
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        input.clear();
    }
    if let Some(home) = &home {
        save(home, &input);
    }
    match home.and_then(|home| original_command(&home)) {
        Some(command) => run_original(&command, &input, working_directory(&input)),
        None => ExitCode::SUCCESS,
    }
}

fn save(home: &Path, input: &[u8]) {
    let Ok(parsed) = serde_json::from_slice::<Value>(input) else { return };
    let captured_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    let directory = home.join(FEATURE_DIRECTORY);
    if let Some((session_id, record)) = session_record(&parsed, captured_at) {
        let sessions = directory.join("sessions");
        let _ = write_atomically(&sessions.join(format!("{session_id}.json")), record.to_string().as_bytes());
        prune_sessions(&sessions);
    }
    if let Some(record) = usage_record(&parsed, captured_at) {
        let _ = write_atomically(&directory.join("usage.json"), record.to_string().as_bytes());
    }
}

/// 清掉超過保存期限沒更新的 session 檔。
fn prune_sessions(sessions: &Path) {
    let Ok(entries) = fs::read_dir(sessions) else { return };
    for entry in entries.flatten() {
        let expired = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > SESSION_RETENTION);
        if expired && entry.path().extension().is_some_and(|extension| extension == "json") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn original_command(home: &Path) -> Option<String> {
    let command = fs::read_to_string(home.join(FEATURE_DIRECTORY).join("original-command")).ok()?;
    let command = command.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

/// agy 回報的工作目錄(輸入的 `cwd`);Windows 的包裝指令先 `cd` 到執行檔資料夾，原本的 status line 要切回這裡。
fn working_directory(input: &[u8]) -> Option<PathBuf> {
    let parsed = serde_json::from_slice::<Value>(input).ok()?;
    let directory = PathBuf::from(parsed.get("cwd")?.as_str()?);
    directory.is_dir().then_some(directory)
}

/// 以 shell 執行原本的 status line(同 app 舊腳本的 `sh -c`),輸入結尾補一個換行。
fn run_original(command: &str, input: &[u8], working_directory: Option<PathBuf>) -> ExitCode {
    let mut shell = if cfg!(windows) { Command::new("cmd") } else { Command::new("sh") };
    shell.args(if cfg!(windows) { ["/C", command] } else { ["-c", command] });
    if let Some(directory) = working_directory {
        shell.current_dir(directory);
    }
    let Ok(mut child) = shell.stdin(Stdio::piped()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).spawn() else {
        return ExitCode::FAILURE;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let mut line = input.to_vec();
        line.push(b'\n');
        // 原本的 status line 不讀輸入就結束時會 broken pipe,不影響它的輸出。
        let _ = stdin.write_all(&line);
    }
    match child.wait() {
        Ok(status) => status.code().map_or(ExitCode::FAILURE, |code| ExitCode::from(code.clamp(0, 255) as u8)),
        Err(_) => ExitCode::FAILURE,
    }
}

//! 續接歷史 session(raychiutw/purrdr.host#32):列出工作資料夾過去的 Claude／Codex session,與確認 session 存在。
//!
//! 只讀對話紀錄檔的修改時間與開頭(找第一則使用者訊息當摘要),不回傳其他內容。

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::protocol::{HistorySession, ResumableAgentKind};
use crate::text_format::rfc3339;
use crate::transcript::{self, TranscriptEnvironment, TranscriptFailure};

/// 最多列出幾個 session。
const MAXIMUM_SESSIONS: usize = 50;
/// 摘要的字數上限。
const SUMMARY_CHARACTERS: usize = 120;
/// 找第一則使用者訊息時最多讀多少 bytes(Codex 的 session_meta 一行就可能很長)。
const SCAN_BYTES: u64 = 1024 * 1024;

/// session id:英數字與 `-`(與定位對話紀錄的規則相同),且不能以 `-` 開頭(會被 Agent 當成選項)。
pub(crate) fn is_safe_id(id: &str) -> bool {
    transcript::require_safe_id(id).is_ok() && !id.starts_with('-')
}

/// 這個資料夾過去的 session,依修改時間新到舊。
pub(crate) fn list(environment: &TranscriptEnvironment, cwd: &str, kind: ResumableAgentKind) -> Vec<HistorySession> {
    match kind {
        ResumableAgentKind::Claude => claude_sessions(environment, cwd),
        ResumableAgentKind::Codex => codex_sessions(environment, &CodexFilter::Folder(cwd), &HashSet::new()),
        ResumableAgentKind::Unrecognized => Vec::new(),
    }
}

/// 整台主機最近的 session(raychiutw/purrdr.host#412),跨資料夾、跨 Agent,依修改時間新到舊,最多 `MAXIMUM_SESSIONS` 筆。
/// `kind` 為 `None` 時 Claude 與 Codex 都列;`running` 是目前有 Pane 在跑的 session id,不列出。
pub(crate) fn list_all(environment: &TranscriptEnvironment, kind: Option<ResumableAgentKind>, running: &HashSet<String>) -> Vec<HistorySession> {
    let mut sessions = Vec::new();
    if matches!(kind, None | Some(ResumableAgentKind::Claude)) {
        sessions.extend(claude_all_sessions(environment, running));
    }
    if matches!(kind, None | Some(ResumableAgentKind::Codex)) {
        sessions.extend(codex_sessions(environment, &CodexFilter::Anywhere, running));
    }
    // rfc3339 是固定寬度的 UTC 文字,字串比較就是時間先後。
    sessions.sort_by(|left, right| right.modified.cmp(&left.modified).then_with(|| left.id.cmp(&right.id)));
    sessions.truncate(MAXIMUM_SESSIONS);
    sessions
}

/// 這個 session 的對話紀錄是否存在(續接前確認;herdr 對不存在的 session 一樣回已啟動)。
pub(crate) fn exists(environment: &TranscriptEnvironment, kind: ResumableAgentKind, id: &str) -> bool {
    match kind {
        ResumableAgentKind::Claude => transcript::locate_claude_original(environment, id, "").is_file(),
        ResumableAgentKind::Codex => matches!(transcript::locate_codex(environment, id, None), Ok(_) | Err(TranscriptFailure::Ambiguous)),
        ResumableAgentKind::Unrecognized => false,
    }
}

/// Antigravity CLI 的這段對話是否有對話紀錄(`--conversation` 恢復前確認)。
pub(crate) fn antigravity_conversation_exists(environment: &TranscriptEnvironment, id: &str) -> bool {
    let conversation = transcript::AgentSessionInfo {
        agent: "agy".to_owned(),
        cwd: String::new(),
        kind: "id".to_owned(),
        value: id.to_owned(),
    };
    transcript::locate(environment, &conversation).is_ok_and(|path| path.is_file())
}

fn claude_sessions(environment: &TranscriptEnvironment, cwd: &str) -> Vec<HistorySession> {
    let folder = transcript::claude_projects(environment).join(transcript::claude_project_folder(cwd));
    let mut files = claude_files(&folder, &HashSet::new());
    newest_first(&mut files);
    files
        .into_iter()
        .take(MAXIMUM_SESSIONS)
        .map(|(id, path, modified)| {
            let message = first_line_matching(&path, claude_user_message);
            session(id, modified, message, ResumableAgentKind::Claude, cwd.to_owned())
        })
        .collect()
}

/// 整台主機的 Claude session:先只用檔案修改時間排序,再依序讀開頭取 cwd 與摘要,湊滿為止(不開所有檔案)。
fn claude_all_sessions(environment: &TranscriptEnvironment, running: &HashSet<String>) -> Vec<HistorySession> {
    let mut files: Vec<(String, PathBuf, SystemTime)> = std::fs::read_dir(transcript::claude_projects(environment))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.is_dir()))
        .flat_map(|project| claude_files(&project.path(), running))
        .collect();
    newest_first(&mut files);
    let mut sessions = Vec::new();
    for (id, path, modified) in files {
        if sessions.len() == MAXIMUM_SESSIONS {
            break;
        }
        let (cwd, message) = claude_head(&path);
        // 讀不到真實資料夾就無法知道要在哪裡續接,不列出。
        let Some(cwd) = cwd else { continue };
        sessions.push(session(id, modified, message, ResumableAgentKind::Claude, cwd));
    }
    sessions
}

/// 資料夾下的 `<id>.jsonl`(id 安全、不在 `skipped` 內),附修改時間。
fn claude_files(folder: &Path, skipped: &HashSet<String>) -> Vec<(String, PathBuf, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".jsonl")?.to_owned();
            let metadata = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            (is_safe_id(&id) && !skipped.contains(&id)).then(|| (id, path, metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect()
}

/// 對話紀錄開頭(最多 `SCAN_BYTES`)的工作資料夾與第一則使用者訊息;兩個都找到就停。
fn claude_head(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(file) = File::open(path) else {
        return (None, None);
    };
    let mut cwd = None;
    let mut message = None;
    for line in BufReader::new(file.take(SCAN_BYTES)).split(b'\n').map_while(Result::ok) {
        let Ok(line) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if cwd.is_none() {
            cwd = line["cwd"].as_str().filter(|cwd| !cwd.is_empty()).map(str::to_owned);
        }
        if message.is_none() {
            message = claude_user_message(&line);
        }
        if cwd.is_some() && message.is_some() {
            break;
        }
    }
    (cwd, message)
}

/// Codex 要列哪些 rollout。
enum CodexFilter<'a> {
    /// 只列這個工作資料夾的。
    Folder(&'a str),
    /// 整台主機。
    Anywhere,
}

fn codex_sessions(environment: &TranscriptEnvironment, filter: &CodexFilter, running: &HashSet<String>) -> Vec<HistorySession> {
    let mut paths = Vec::new();
    transcript::collect_files(
        &transcript::codex_home(environment).join("sessions"),
        transcript::CODEX_SEARCH_DEPTH,
        &mut paths,
    );
    let mut files: Vec<(String, PathBuf, SystemTime)> = paths
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        })
        .map(|path| {
            let modified = std::fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (String::new(), path, modified)
        })
        .collect();
    newest_first(&mut files);
    let mut sessions = Vec::new();
    for (_, path, modified) in files {
        if sessions.len() == MAXIMUM_SESSIONS {
            break;
        }
        let Some(meta) = first_line_matching(&path, |line| (line["type"] == "session_meta").then(|| line["payload"].clone())) else {
            continue;
        };
        let Some(id) = meta["id"].as_str().filter(|id| is_safe_id(id) && !running.contains(*id)) else {
            continue;
        };
        let Some(cwd) = meta["cwd"].as_str().filter(|cwd| match filter {
            CodexFilter::Folder(folder) => cwd == folder,
            CodexFilter::Anywhere => !cwd.is_empty(),
        }) else {
            continue;
        };
        let message = first_line_matching(&path, codex_user_message);
        sessions.push(session(id.to_owned(), modified, message, ResumableAgentKind::Codex, cwd.to_owned()));
    }
    sessions
}

fn newest_first(files: &mut [(String, PathBuf, SystemTime)]) {
    files.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.1.cmp(&right.1)));
}

fn session(id: String, modified: SystemTime, message: Option<String>, kind: ResumableAgentKind, cwd: String) -> HistorySession {
    HistorySession {
        id,
        modified: rfc3339(modified),
        summary: message.as_deref().map(summary).filter(|summary| !summary.is_empty()),
        agent_kind: Some(kind),
        cwd: Some(cwd),
    }
}

/// 空白合併、截到 `SUMMARY_CHARACTERS` 字。
fn summary(message: &str) -> String {
    message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(SUMMARY_CHARACTERS)
        .collect()
}

/// 檔案開頭(最多 `SCAN_BYTES`)第一個 `pick` 回 Some 的 JSON 行。
fn first_line_matching<T>(path: &Path, pick: impl Fn(&Value) -> Option<T>) -> Option<T> {
    let reader = BufReader::new(File::open(path).ok()?.take(SCAN_BYTES));
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
        .find_map(|line| pick(&line))
}

/// Claude:使用者自己打的文字，略過 isMeta、`<…>` 開頭(指令與系統注入)、中斷提示與工具結果。
fn claude_user_message(line: &Value) -> Option<String> {
    if line["type"] != "user" || line["isMeta"] == true {
        return None;
    }
    let content = &line["message"]["content"];
    let text = content.as_str().or_else(|| {
        let first = content.as_array()?.first()?;
        (first["type"] == "text").then(|| first["text"].as_str()).flatten()
    })?;
    typed_by_user(text).then(|| text.to_owned())
}

/// Codex:`user_message` 事件，或使用者角色的 `input_text`(略過 `<…>` 開頭的環境與指示)。
fn codex_user_message(line: &Value) -> Option<String> {
    let payload = &line["payload"];
    let text = match (line["type"].as_str(), payload["type"].as_str()) {
        (Some("event_msg"), Some("user_message")) => payload["message"].as_str(),
        (Some("response_item"), Some("message")) if payload["role"] == "user" => {
            payload["content"].as_array()?.iter().find(|part| part["type"] == "input_text")?["text"].as_str()
        }
        _ => None,
    }?;
    typed_by_user(text).then(|| text.to_owned())
}

fn typed_by_user(text: &str) -> bool {
    let trimmed = text.trim_start();
    !trimmed.is_empty() && !trimmed.starts_with('<') && !trimmed.starts_with("[Request interrupted")
}

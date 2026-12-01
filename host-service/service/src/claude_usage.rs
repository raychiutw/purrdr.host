//! Claude 舊 status line 包裝的還原與每個 session 的 context(raychiutw/purrdr.host#62、#64、#141)。
//!
//! 0.56.0 起方案用量走 API(`claude_cli.rs`),不再安裝包裝;已裝的(app 經 SSH 或舊主機服務)在主機服務啟動時與
//! `claude_usage.install`／`remove` 還原。還原依 app 的 `ClaudePlanUsageHost`／`ReversibleHostWrite`
//! (purrdr.ios,ADR-0002)同一套規則與檔案:
//! - 包裝腳本與原本的指令放在 `~/.purrdr/claude-usage/`(`statusline.sh`／`statusline.ps1`、`original-command`);
//! - `journal.json` 是 app 的 `HostWriteJournal`(`version`、`entries[{path, original, installed, installedDigest}]`、
//!   `createdDirectories`;`original`／`installed` 是標準 base64,`path` 相對家目錄);
//!   `installed`(安裝後完整內容)與 `installedDigest`(安裝後內容的 SHA-256,小寫 hex,purrdr.ios#789／#790)
//!   至少有一個,兩者都在時以內容為準;
//! - 還原時設定檔仍是安裝寫入的樣子 → 換回安裝前的 bytes,否則只撤掉 `statusLine` 的修改(merge)。
//!
//! 讀取:`sessions/<session_id>.json`(每個 session 的 context)與 `usage.json`(只剩用量推播讀，#145 改掉),
//! 腳本寫的格式見 `claude-usage/statusline.sh`。

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::connection::error;
use crate::protocol::{
    ClaudeUsageInstallResult, ClaudeUsageRemoveResult, ClaudeUsageStatusResult, ClientMessage, ErrorCode, PlanUsagePeriod, PlanUsagePeriodKind, ServerMessage,
    SessionContext, UsageSessionContextResult,
};

/// 舊包裝寫進 `statusLine.command` 的指令(同 app 的 `wrapperCommand`)。
const SHELL_COMMAND: &str = "~/.purrdr/claude-usage/statusline.sh";
const POWERSHELL_SCRIPT: &str = ".purrdr/claude-usage/statusline.ps1";
/// 安裝紀錄裡設定檔的路徑(相對家目錄,同 app)。
const SETTINGS_KEY: &str = ".claude/settings.json";
const FEATURE_DIRECTORY: &str = ".purrdr/claude-usage";
/// 單一用量檔的大小上限(status line 輸入通常不到 10 KB)。
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// `usage.session_context` 一次最多的 session 數。
pub(crate) const MAX_SESSIONS: usize = 50;

/// 同一時間只處理一個還原(兩支裝置同時按時不會交錯)。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 舊包裝目前的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClaudeUsageState {
    pub wrapper_active: bool,
    pub claude_found: bool,
}

#[derive(Debug)]
pub(crate) enum ClaudeUsageFailure {
    InvalidRequest(&'static str),
    /// 設定檔不是(嚴格的)JSON 物件。
    SettingsNotJson,
    /// 檔案不能安全地修改(安裝紀錄壞了、不是一般檔案、讀取後被改過…)。
    WriteFailed(String),
    Internal(String),
}

impl From<std::io::Error> for ClaudeUsageFailure {
    fn from(error: std::io::Error) -> Self {
        ClaudeUsageFailure::WriteFailed(error.to_string())
    }
}

// MARK: - 安裝紀錄(app 的 HostWriteJournal)

/// `~/.purrdr/claude-usage/journal.json`。
#[derive(Debug, Deserialize)]
pub(crate) struct Journal {
    #[serde(rename = "createdDirectories", default)]
    pub(crate) created_directories: Option<Vec<String>>,
    pub(crate) entries: Vec<JournalEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct JournalEntry {
    /// 安裝後的完整內容;新格式的紀錄可省略,改以 `installed_digest` 比對。
    #[serde(default, deserialize_with = "optional_base64_bytes")]
    pub(crate) installed: Option<Vec<u8>>,
    /// 安裝後內容的 SHA-256(小寫 hex)。
    #[serde(default, rename = "installedDigest")]
    pub(crate) installed_digest: Option<String>,
    /// 安裝前的內容;沒有表示原本不存在。
    #[serde(default, deserialize_with = "optional_base64_bytes")]
    pub(crate) original: Option<Vec<u8>>,
    pub(crate) path: String,
}

impl JournalEntry {
    /// 目前的檔案內容是否就是安裝寫入的樣子:有 `installed` 以內容比對,否則以 SHA-256 比對。
    /// 兩者都沒有的紀錄讀取時就已拒絕(`read_journal`)。
    pub(crate) fn matches_installed(&self, current: &[u8]) -> bool {
        match (&self.installed, &self.installed_digest) {
            (Some(installed), _) => installed == current,
            (None, Some(digest)) => {
                let actual: String = Sha256::digest(current).iter().map(|byte| format!("{byte:02x}")).collect();
                actual.eq_ignore_ascii_case(digest)
            }
            (None, None) => false,
        }
    }
}

fn optional_base64_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|text| STANDARD.decode(text).map_err(serde::de::Error::custom))
        .transpose()
}

// MARK: - 檔案狀態

/// 檔案讀到的樣子(同 app 的 `HostFileState`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileState {
    Missing,
    /// 檔案所在的資料夾不存在。
    MissingDirectory,
    File(Vec<u8>),
    /// 不是一般檔案或讀不到。
    Unusable,
}

impl FileState {
    pub(crate) fn read(path: &Path) -> FileState {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= 16 * MAX_FILE_BYTES => match fs::read(path) {
                Ok(bytes) => FileState::File(bytes),
                Err(_) => FileState::Unusable,
            },
            Ok(_) => FileState::Unusable,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if path.parent().is_some_and(Path::is_dir) {
                    FileState::Missing
                } else {
                    FileState::MissingDirectory
                }
            }
            Err(_) => FileState::Unusable,
        }
    }

    /// 檔案現有的內容(不存在是 `None`)。
    pub(crate) fn contents(&self) -> Option<&[u8]> {
        match self {
            FileState::File(bytes) => Some(bytes),
            _ => None,
        }
    }
}

// MARK: - 設定檔

/// 只接受 Claude Code 也讀得了的嚴格 JSON 物件。
pub(crate) fn json_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn status_line_command(settings: Option<&[u8]>) -> Option<String> {
    let object = json_object(settings?)?;
    Some(object.get("statusLine")?.get("command")?.as_str()?.to_owned())
}

/// 是 Purrdr 的包裝(任一種主機的;同 app 的 `isWrapper`)。
fn is_wrapper(command: Option<&str>) -> bool {
    let Some(command) = command else { return false };
    command == SHELL_COMMAND || (command.starts_with("powershell.exe ") && command.ends_with(&format!("/{POWERSHELL_SCRIPT}'")))
}

/// 排版同 Foundation `JSONSerialization`(prettyPrinted、sortedKeys):兩格縮排、`"鍵" : 值`、空容器 `{\n\n}`;
/// 結尾換行。app 與主機服務寫出的設定檔因此排版一致。
pub(crate) fn render_settings(object: &Map<String, Value>) -> Vec<u8> {
    let mut output = String::new();
    render(&Value::Object(object.clone()), 0, &mut output);
    output.push('\n');
    output.into_bytes()
}

fn render(value: &Value, depth: usize, output: &mut String) {
    let padding = "  ".repeat(depth);
    match value {
        Value::Object(object) if object.is_empty() => output.push_str(&format!("{{\n\n{padding}}}")),
        Value::Array(items) if items.is_empty() => output.push_str(&format!("[\n\n{padding}]")),
        Value::Object(object) => {
            output.push_str("{\n");
            // 鍵依字母排序(同 sortedKeys;不依賴 serde_json 的 Map 順序，preserve_order 開著時是插入順序)。
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push_str(",\n");
                }
                output.push_str(&format!("{padding}  {} : ", Value::String(key.clone())));
                render(item, depth + 1, output);
            }
            output.push_str(&format!("\n{padding}}}"));
        }
        Value::Array(items) => {
            output.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push_str(",\n");
                }
                output.push_str(&format!("{padding}  "));
                render(item, depth + 1, output);
            }
            output.push_str(&format!("\n{padding}]"));
        }
        scalar => output.push_str(&scalar.to_string()),
    }
}

// MARK: - 寫檔

/// 以暫存檔寫好再換上(讀的一方不會讀到寫一半的檔);已存在的檔案沿用原本的權限,symlink 寫到它指向的檔案。
pub(crate) fn write_atomically(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if let Some(directory) = target.parent() {
        fs::create_dir_all(directory)?;
    }
    let name = target.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    // 每次寫入各用自己的暫存檔名(行程 id 加隨機字尾):同時有兩個寫入也不會互相覆蓋或誤刪對方的暫存檔。
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|error| std::io::Error::other(error.to_string()))?;
    let suffix: String = suffix.iter().map(|byte| format!("{byte:02x}")).collect();
    let temporary = target.with_file_name(format!(".{name}.{}.{suffix}.purrdr-tmp", std::process::id()));
    let written = (|| {
        fs::write(&temporary, contents)?;
        if let Ok(existing) = fs::metadata(&target) {
            fs::set_permissions(&temporary, existing.permissions())?;
        }
        fs::rename(&temporary, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// 讀取之後檔案沒被改過才寫(compare-and-swap;同 app 的 `expecting: .version`):`expected` 是讀到的內容。
pub(crate) fn write_unless_changed(path: &Path, expected: &FileState, contents: &[u8]) -> Result<(), ClaudeUsageFailure> {
    if &FileState::read(path) != expected {
        return Err(changed(path));
    }
    Ok(write_atomically(path, contents)?)
}

pub(crate) fn changed(path: &Path) -> ClaudeUsageFailure {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    ClaudeUsageFailure::WriteFailed(format!("{name} changed since it was read"))
}

// MARK: - 主機端

#[derive(Debug, Clone)]
pub(crate) struct ClaudeUsage {
    home: Option<PathBuf>,
}

impl ClaudeUsage {
    pub fn new(home: Option<PathBuf>) -> Self {
        ClaudeUsage { home }
    }

    fn home(&self) -> Result<&Path, ClaudeUsageFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| ClaudeUsageFailure::Internal("the home directory is unknown".to_owned()))
    }

    fn directory(&self) -> Result<PathBuf, ClaudeUsageFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    /// Claude Code 的設定資料夾:固定 `~/.claude`(同 app 的 `ClaudePlanUsageHost.settingsPath`,不看 `CLAUDE_CONFIG_DIR`),
    /// 安裝紀錄裡的路徑因此永遠是相對家目錄的 `.claude/settings.json`,app 才還原得了。
    fn config_directory(&self) -> Result<PathBuf, ClaudeUsageFailure> {
        Ok(self.home()?.join(".claude"))
    }

    fn settings_path(&self) -> Result<PathBuf, ClaudeUsageFailure> {
        Ok(self.config_directory()?.join("settings.json"))
    }

    fn read_journal(&self) -> Result<Option<Journal>, ClaudeUsageFailure> {
        let path = self.directory()?.join("journal.json");
        match FileState::read(&path) {
            FileState::File(bytes) => serde_json::from_slice::<Journal>(&bytes)
                .ok()
                // 每個項目至少要有安裝後的內容或它的雜湊,否則還原時沒有依據判斷使用者是否改過。
                .filter(|journal| {
                    journal
                        .entries
                        .iter()
                        .all(|entry| entry.installed.is_some() || entry.installed_digest.is_some())
                })
                .map(Some)
                .ok_or_else(|| ClaudeUsageFailure::WriteFailed("the install journal is unreadable".to_owned())),
            FileState::Unusable => Err(ClaudeUsageFailure::WriteFailed("the install journal is unreadable".to_owned())),
            FileState::Missing | FileState::MissingDirectory => Ok(None),
        }
    }

    /// 安裝紀錄壞了也回報(之後才還原得了)。
    fn state(&self) -> Result<ClaudeUsageState, ClaudeUsageFailure> {
        self.read_journal()?;
        let settings = FileState::read(&self.settings_path()?);
        Ok(ClaudeUsageState {
            wrapper_active: is_wrapper(status_line_command(settings.contents()).as_deref()),
            claude_found: self.config_directory()?.is_dir(),
        })
    }

    pub async fn status(&self) -> Result<ClaudeUsageState, ClaudeUsageFailure> {
        let _serial = SERIAL.lock().await;
        self.state()
    }

    /// 還原原本的設定，移除 `~/.purrdr/claude-usage/`。沒有安裝紀錄時什麼都不做。
    pub async fn restore(&self) -> Result<ClaudeUsageState, ClaudeUsageFailure> {
        let _serial = SERIAL.lock().await;
        let Some(journal) = self.read_journal()? else {
            return self.state();
        };
        // 先算好每個檔案要變成什麼(含路徑檢查與 merge),全部算得出來才動手。
        let mut changes: Vec<(PathBuf, FileState, Option<Vec<u8>>)> = Vec::new();
        for entry in &journal.entries {
            let path = self.entry_path(&entry.path)?;
            let state = FileState::read(&path);
            let current = match &state {
                FileState::File(current) => current,
                // 安裝後使用者自己刪掉了:尊重使用者，不再建立。
                FileState::Missing | FileState::MissingDirectory => continue,
                FileState::Unusable => {
                    return Err(ClaudeUsageFailure::WriteFailed(
                        "settings.json is not a regular file or cannot be read".to_owned(),
                    ));
                }
            };
            let target = if entry.matches_installed(current) {
                entry.original.clone()
            } else {
                Some(merge(current, entry.original.as_deref())?)
            };
            if target.as_deref() != Some(current.as_slice()) {
                changes.push((path, state.clone(), target));
            }
        }
        for (path, expected, target) in changes {
            match target {
                Some(contents) => write_unless_changed(&path, &expected, &contents)?,
                None => {
                    if FileState::read(&path) != expected {
                        return Err(changed(&path));
                    }
                    fs::remove_file(&path)?;
                }
            }
        }
        // 自己建的資料夾由深到淺，空了才移除(使用者後來放了東西就保留)。
        for directory in journal.created_directories.iter().flatten().rev() {
            if let Some(path) = self.relative_path(directory) {
                let _ = fs::remove_dir(path);
            }
        }
        match fs::remove_dir_all(self.directory()?) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.state()
    }

    /// 家目錄底下、只由一般路徑段組成的相對路徑(不接受 `..` 與絕對路徑)。
    fn relative_path(&self, text: &str) -> Option<PathBuf> {
        let path = Path::new(text);
        let safe = !text.is_empty() && path.components().all(|component| matches!(component, Component::Normal(_)));
        safe.then(|| self.home.as_ref().map(|home| home.join(path))).flatten()
    }

    /// 安裝紀錄裡的路徑換成要還原的檔案:只能是相對家目錄的 `.claude/settings.json`。
    fn entry_path(&self, text: &str) -> Result<PathBuf, ClaudeUsageFailure> {
        if text == SETTINGS_KEY {
            return self.settings_path();
        }
        Err(ClaudeUsageFailure::WriteFailed(
            "the install journal names a file that is not Claude's settings.json".to_owned(),
        ))
    }

    // MARK: - 協定

    /// 處理 `usage.session_context` 與 `claude_usage.*` 請求(其他訊息不會送到這裡)。`installed` 一律 true:
    /// 用量不再需要安裝(舊 app 依它顯示「未安裝」);`install` 不再安裝，與 `remove` 一樣還原舊包裝。
    pub async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::UsageSessionContext(request) => match self.session_context(&request.session_ids) {
                Ok(sessions) => ServerMessage::UsageSessionContextResult(UsageSessionContextResult {
                    request_id: request.request_id,
                    sessions,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::ClaudeUsageStatus(request) => match self.status().await {
                Ok(state) => ServerMessage::ClaudeUsageStatusResult(ClaudeUsageStatusResult {
                    request_id: request.request_id,
                    installed: true,
                    wrapper_active: state.wrapper_active,
                    claude_found: state.claude_found,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::ClaudeUsageInstall(request) => match self.restore().await {
                Ok(state) => ServerMessage::ClaudeUsageInstallResult(ClaudeUsageInstallResult {
                    request_id: request.request_id,
                    installed: true,
                    wrapper_active: state.wrapper_active,
                    claude_found: state.claude_found,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::ClaudeUsageRemove(request) => match self.restore().await {
                Ok(state) => ServerMessage::ClaudeUsageRemoveResult(ClaudeUsageRemoveResult {
                    request_id: request.request_id,
                    installed: true,
                    wrapper_active: state.wrapper_active,
                    claude_found: state.claude_found,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not a Claude usage request"),
        }
    }

    // MARK: - 讀取用量

    /// 舊包裝留下的方案用量(`usage.json`,只剩用量推播讀)。沒有檔案、檔案壞掉都是空的。
    pub fn plan_usage_periods(&self) -> Result<Vec<PlanUsagePeriod>, ClaudeUsageFailure> {
        let directory = self.directory()?;
        let Some(file) = read_json_file(&directory.join("usage.json")) else {
            return Ok(Vec::new());
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_secs_f64());
        let limits = &file["status_line_input"]["rate_limits"];
        let mut periods = Vec::new();
        for (key, kind) in [("five_hour", PlanUsagePeriodKind::FiveHour), ("seven_day", PlanUsagePeriodKind::Week)] {
            let Some(used) = limits[key]["used_percentage"].as_f64().filter(|used| used.is_finite()) else {
                continue;
            };
            let resets = epoch_seconds(&limits[key]["resets_at"]);
            // 已過重置時間:那個視窗已經重置，檔案裡的比例過時了。
            if resets.is_some_and(|resets| resets <= now) {
                continue;
            }
            periods.push(PlanUsagePeriod {
                kind,
                used_percentage: used.clamp(0.0, 100.0),
                resets_at: resets.and_then(format_time),
            });
        }
        Ok(periods)
    }

    /// 每個 session 的 context(`sessions/<session_id>.json`),依請求順序;一次 1–50 個。
    pub fn session_context(&self, ids: &[String]) -> Result<Vec<SessionContext>, ClaudeUsageFailure> {
        let sessions = self.directory()?.join("sessions");
        if ids.is_empty() {
            return Err(ClaudeUsageFailure::InvalidRequest("session_ids must not be empty"));
        }
        if ids.len() > MAX_SESSIONS {
            return Err(ClaudeUsageFailure::InvalidRequest("too many session_ids"));
        }
        if !ids.iter().all(|id| is_valid_session_id(id)) {
            return Err(ClaudeUsageFailure::InvalidRequest(
                "session_ids must be 1-128 characters of A-Za-z0-9._- and not . or ..",
            ));
        }
        // Antigravity 的包裝也存同格式的 session 檔(#142);session id 是 UUID,兩邊不會撞名。
        let antigravity_sessions = self.home()?.join(crate::antigravity_usage::SESSIONS_DIRECTORY);
        Ok(ids
            .iter()
            .filter_map(|id| read_session(&sessions, id).or_else(|| read_session(&antigravity_sessions, id)))
            .map(|(_, session)| session)
            .collect())
    }
}

fn failure_reply(request_id: String, failure: ClaudeUsageFailure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        ClaudeUsageFailure::InvalidRequest(message) => error(request_id, ErrorCode::InvalidMessage, message),
        ClaudeUsageFailure::SettingsNotJson => error(request_id, ErrorCode::ClaudeSettingsNotJson, "Claude settings.json is not a valid JSON object"),
        ClaudeUsageFailure::WriteFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        ClaudeUsageFailure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

/// 使用者在安裝後又改過設定:只撤掉 `statusLine` 的修改(使用者已換掉 status line 就不動),其他內容保留。
fn merge(current: &[u8], original: Option<&[u8]>) -> Result<Vec<u8>, ClaudeUsageFailure> {
    let mut object = json_object(current).ok_or(ClaudeUsageFailure::SettingsNotJson)?;
    if !is_wrapper(status_line_command(Some(current)).as_deref()) {
        return Ok(current.to_vec());
    }
    match original
        .and_then(json_object)
        .and_then(|original| original.get("statusLine").filter(|value| value.is_object()).cloned())
    {
        Some(status_line) => object.insert("statusLine".to_owned(), status_line),
        None => object.remove("statusLine"),
    };
    Ok(render_settings(&object))
}

// MARK: - 用量檔

/// 與包裝腳本同一條規則:1–128 個 `A-Za-z0-9._-`,不是 `.` 或 `..`。
pub(crate) fn is_valid_session_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id != "." && id != ".." && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// 只讀資料夾裡的一般檔案(不跟隨 symlink)並解析成 JSON;太大、讀不到、壞掉都是 `None`。
pub(crate) fn read_json_file(path: &Path) -> Option<Value> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub(crate) fn epoch_seconds(value: &Value) -> Option<f64> {
    value.as_f64().filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// 轉成 RFC 3339;`SystemTime` 表示不了的時間(例如 `1e30`)當作沒有,不 panic。
pub(crate) fn format_time(seconds: f64) -> Option<String> {
    let time = UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))?;
    // humantime 只格式化到年 9999 之前;超過一樣當作沒有。
    (time <= UNIX_EPOCH + Duration::from_secs(253_402_300_799)).then(|| humantime::format_rfc3339_seconds(time).to_string())
}

/// 一個 session 檔;回傳 captured_at(排序用)與內容。
pub(crate) fn read_session(directory: &Path, id: &str) -> Option<(f64, SessionContext)> {
    let file = read_json_file(&directory.join(format!("{id}.json")))?;
    let captured = epoch_seconds(&file["captured_at"])?;
    let captured_at = format_time(captured)?;
    let context = &file["status_line_input"]["context_window"];
    let size = context["context_window_size"].as_i64().or_else(|| {
        context["context_window_size"]
            .as_f64()
            .filter(|size| size.fract() == 0.0 && size.abs() < 9e15)
            .map(|size| size as i64)
    });
    Some((
        captured,
        SessionContext {
            session_id: id.to_owned(),
            captured_at,
            used_percentage: context["used_percentage"]
                .as_f64()
                .filter(|used| used.is_finite())
                .map(|used| used.clamp(0.0, 100.0)),
            context_window_size: size.filter(|size| *size >= 0),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_purrdrs_own_commands_are_wrappers() {
        assert!(is_wrapper(Some(SHELL_COMMAND)));
        assert!(!is_wrapper(None));
        assert!(!is_wrapper(Some("echo hi")));
        assert!(!is_wrapper(Some("powershell.exe -File 'C:/x/other.ps1'")));
        assert!(!is_wrapper(Some("~/.purrdr/claude-usage/statusline.sh --extra")));
    }

    #[test]
    fn a_changed_file_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, "a").unwrap();
        let read = FileState::read(&path);
        fs::write(&path, "changed by someone else").unwrap();

        assert!(matches!(write_unless_changed(&path, &read, b"mine"), Err(ClaudeUsageFailure::WriteFailed(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), "changed by someone else");
        assert!(write_unless_changed(&path, &FileState::read(&path), b"mine").is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    }

    #[test]
    fn temporary_files_are_unique_per_write_and_cleaned_up_on_failure() {
        let directory = tempfile::tempdir().unwrap();
        // 舊的固定暫存檔名被一個資料夾佔住:每次寫入各用自己的暫存檔名,不會撞到。
        fs::create_dir(directory.path().join(".settings.json.purrdr-tmp")).unwrap();
        let path = directory.path().join("settings.json");
        write_atomically(&path, b"one").unwrap();
        write_atomically(&path, b"two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");

        // 目標是資料夾所以改名失敗:暫存檔要被清掉。
        let blocked = directory.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("keep"), "x").unwrap();
        assert!(write_atomically(&blocked, b"nope").is_err());
        let leftovers: Vec<String> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("purrdr-tmp") && name != ".settings.json.purrdr-tmp")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}

//! Claude Code hook 的安裝與還原(raychiutw/purrdr.host#128、purrdr.ios#ADR-0020)。
//!
//! 只在 `~/.claude/settings.json` 的 `hooks` 加入 Purrdr 自己的項目(指令是主機服務執行檔的 `claude-hook` 子命令，
//! 見 `claude_hook.rs`),使用者的其他設定與 hook 一概不動。安裝前的內容記在 `~/.purrdr/claude-hooks/journal.json`
//! (app 的 `HostWriteJournal` 格式,只存 `installedDigest`);還原時設定檔仍是安裝寫入的樣子就換回原本的 bytes,
//! 否則只撤掉自己的項目。設定被鎖(組織管理設定、`disableAllHooks`、唯讀)就不裝並說明原因。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{ClaudeUsageFailure, FileState, Journal, json_object, render_settings, write_unless_changed};
use crate::connection::error;
use crate::protocol::{ClaudeHooksInstallResult, ClaudeHooksRemoveResult, ClaudeHooksStatusResult, ClientMessage, ErrorCode, ServerMessage};
use crate::transcript::TranscriptEnvironment;

/// 設定檔裡認出自己項目的片段。
pub(crate) const OWN_MARKER: &str = "purrdr-host-service claude-hook";
/// 包裝資料夾(相對家目錄):放安裝紀錄。
const FEATURE_DIRECTORY: &str = ".purrdr/claude-hooks";
/// 安裝紀錄裡設定檔的路徑(相對家目錄)。
const SETTINGS_KEY: &str = ".claude/settings.json";
const SETTINGS_PATH_FIELD: &str = "settingsPath";
const EXECUTABLE: &str = "~/.purrdr/host-service/bin/purrdr-host-service";
/// 要接的事件與 `timeout`(秒;Claude 不寫就是 600 秒)。`PermissionRequest` 要等手機回答，明寫 24 小時
/// (raychiutw/purrdr.host#126:Claude 照設定值砍 hook,2,700 秒實測仍有效);其餘只是通知。
pub(crate) const HOOK_EVENTS: [(&str, u64); 4] = [("PreToolUse", 10), ("PostToolUse", 10), ("Stop", 10), ("PermissionRequest", 86_400)];

/// 寫進設定的 hook 版本(`claude_hooks.status` 的 `hook_version`):事件集合或指令內容改變時加一,安裝時記進安裝紀錄。
/// 1:PreToolUse／PostToolUse／Stop／PermissionRequest 四個事件。
pub(crate) const HOOK_VERSION: u64 = 1;

/// 同一個行程裡一次只改一次設定。
static SERIAL: Mutex<()> = Mutex::new(());

/// 寫進設定的 hook 指令:執行檔不在(升級中、已移除)就安靜結束，結束碼一律 0，Claude 照常運作。
fn hook_command() -> String {
    format!("[ -x {EXECUTABLE} ] && {EXECUTABLE} claude-hook; exit 0")
}

/// hook 的目前狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaudeHooksState {
    pub hooks_active: bool,
    pub claude_found: bool,
    pub locked_reason: Option<String>,
    /// 目前版本要接、設定裡還沒有 Purrdr 項目的事件(照 `HOOK_EVENTS` 順序);空表示已是最新。
    pub missing_events: Vec<String>,
    /// 安裝紀錄裡的 hook 版本;沒安裝、紀錄不見或是版本欄位出現之前裝的就是 None(未知)。
    pub hook_version: Option<i64>,
}

#[derive(Debug)]
pub(crate) enum ClaudeHooksFailure {
    NotFound,
    SettingsNotJson,
    WriteFailed(String),
    Internal(String),
}

impl From<ClaudeUsageFailure> for ClaudeHooksFailure {
    fn from(failure: ClaudeUsageFailure) -> Self {
        match failure {
            ClaudeUsageFailure::SettingsNotJson => ClaudeHooksFailure::SettingsNotJson,
            ClaudeUsageFailure::WriteFailed(message) => ClaudeHooksFailure::WriteFailed(message),
            ClaudeUsageFailure::InvalidRequest(message) => ClaudeHooksFailure::Internal(message.to_owned()),
            ClaudeUsageFailure::Internal(message) => ClaudeHooksFailure::Internal(message),
        }
    }
}

impl From<std::io::Error> for ClaudeHooksFailure {
    fn from(error: std::io::Error) -> Self {
        ClaudeHooksFailure::WriteFailed(error.to_string())
    }
}

impl ClaudeHooksFailure {
    /// 啟用 Agent 用的分類:設定檔讀不懂是 `Locked`,其餘 `Failed`。
    pub(crate) fn item_failure(&self) -> crate::agent_setup::ItemFailure {
        use crate::agent_setup::{ItemFailure, SetupItem::ClaudeHook as ITEM};
        match self {
            ClaudeHooksFailure::NotFound => ItemFailure::failed(ITEM, "not_found", "~/.claude does not exist"),
            ClaudeHooksFailure::SettingsNotJson => ItemFailure::locked(ITEM, "settings_not_json", "Claude settings.json is not a valid JSON object"),
            ClaudeHooksFailure::WriteFailed(message) => ItemFailure::failed(ITEM, "write_failed", message.clone()),
            ClaudeHooksFailure::Internal(message) => ItemFailure::failed(ITEM, "internal_error", message.clone()),
        }
    }
}

/// Claude hook 安裝的主機端。
#[derive(Debug, Clone)]
pub(crate) struct ClaudeHooks {
    home: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR`;沒有時是 `~/.claude`。
    config_directory: Option<PathBuf>,
    managed_settings: Option<PathBuf>,
}

impl ClaudeHooks {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        ClaudeHooks {
            home: environment.home.clone(),
            config_directory: environment.claude_config_dir.clone(),
            managed_settings: environment.claude_managed_settings.clone(),
        }
    }

    /// 解除安裝主機服務:還原不看組織設定。
    pub fn for_uninstall(home: PathBuf, config_directory: Option<PathBuf>) -> Self {
        ClaudeHooks {
            home: Some(home),
            config_directory,
            managed_settings: None,
        }
    }

    fn home(&self) -> Result<&Path, ClaudeHooksFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| ClaudeHooksFailure::Internal("the home directory is unknown".to_owned()))
    }

    fn directory(&self) -> Result<PathBuf, ClaudeHooksFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    fn settings_path(&self) -> Result<PathBuf, ClaudeHooksFailure> {
        Ok(match &self.config_directory {
            Some(directory) => directory.join("settings.json"),
            None => self.home()?.join(SETTINGS_KEY),
        })
    }

    fn journal_path(&self) -> Result<PathBuf, ClaudeHooksFailure> {
        Ok(self.directory()?.join("journal.json"))
    }

    fn read_journal(&self) -> Result<Option<Journal>, ClaudeHooksFailure> {
        let unreadable = || ClaudeHooksFailure::WriteFailed("the install journal is unreadable".to_owned());
        match FileState::read(&self.journal_path()?) {
            FileState::File(bytes) => serde_json::from_slice::<Journal>(&bytes)
                .ok()
                .filter(|journal| {
                    journal
                        .entries
                        .iter()
                        .all(|entry| entry.installed.is_some() || entry.installed_digest.is_some())
                })
                .map(Some)
                .ok_or_else(unreadable),
            FileState::Unusable => Err(unreadable()),
            FileState::Missing | FileState::MissingDirectory => Ok(None),
        }
    }

    fn write_journal(&self, settings_path: &Path, original: Option<&[u8]>, installed: &[u8]) -> Result<(), ClaudeHooksFailure> {
        let digest: String = Sha256::digest(installed).iter().map(|byte| format!("{byte:02x}")).collect();
        let mut entry = json!({"path": SETTINGS_KEY, "installedDigest": digest});
        if let Some(original) = original {
            entry["original"] = json!(STANDARD.encode(original));
        }
        let mut journal = json!({"version": 1, "entries": [entry], "createdDirectories": [], "hookVersion": HOOK_VERSION});
        if let Some(path) = std::path::absolute(settings_path)?.to_str() {
            journal[SETTINGS_PATH_FIELD] = json!(path);
        }
        Ok(write_atomically(&self.journal_path()?, journal.to_string().as_bytes())?)
    }

    fn recorded_settings_path(&self) -> Option<PathBuf> {
        let FileState::File(bytes) = FileState::read(&self.journal_path().ok()?) else {
            return None;
        };
        let journal = serde_json::from_slice::<Value>(&bytes).ok()?;
        Some(PathBuf::from(journal.get(SETTINGS_PATH_FIELD)?.as_str()?)).filter(|path| path.is_absolute())
    }

    /// 安裝紀錄裡記的 hook 版本(沒有紀錄或舊紀錄沒有這欄時 None)。
    fn recorded_hook_version(&self) -> Option<i64> {
        let FileState::File(bytes) = FileState::read(&self.journal_path().ok()?) else {
            return None;
        };
        serde_json::from_slice::<Value>(&bytes).ok()?.get("hookVersion")?.as_i64()
    }

    /// 紀錄存在但沒有 `hookVersion` 或設定檔位置時補上;已有的(不論新舊)不動。
    fn backfill_journal(&self, settings_path: &Path) -> Result<(), ClaudeHooksFailure> {
        let path = self.journal_path()?;
        let FileState::File(bytes) = FileState::read(&path) else {
            return Ok(());
        };
        let Ok(mut journal) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(());
        };
        let settings_path = std::path::absolute(settings_path)?;
        let fields = [
            ("hookVersion", Some(json!(HOOK_VERSION))),
            (SETTINGS_PATH_FIELD, settings_path.to_str().map(|path| json!(path))),
        ];
        let Some(object) = journal.as_object_mut() else {
            return Ok(());
        };
        let mut changed = false;
        for (name, value) in fields {
            if let Some(value) = value.filter(|_| !object.contains_key(name)) {
                object.insert(name.to_owned(), value);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        Ok(write_atomically(&path, journal.to_string().as_bytes())?)
    }

    /// 設定被鎖的原因;沒被鎖時 `None`。
    fn locked_reason(&self, settings_path: &Path, settings: &FileState) -> Option<String> {
        if let Some(managed) = self.managed_settings.as_deref().and_then(read_object) {
            for key in ["allowManagedHooksOnly", "disableAllHooks"] {
                if managed.get(key).and_then(Value::as_bool) == Some(true) {
                    return Some(format!("the organization's managed settings set {key}"));
                }
            }
        }
        if settings
            .contents()
            .and_then(json_object)
            .is_some_and(|user| user.get("disableAllHooks").and_then(Value::as_bool) == Some(true))
        {
            return Some("settings.json sets disableAllHooks".to_owned());
        }
        if fs::metadata(settings_path).is_ok_and(|metadata| metadata.permissions().readonly()) {
            return Some("settings.json is read-only".to_owned());
        }
        None
    }

    fn state(&self) -> Result<ClaudeHooksState, ClaudeHooksFailure> {
        self.read_journal()?;
        let settings_path = self.settings_path()?;
        let settings = FileState::read(&settings_path);
        let has_own = settings.contents().and_then(json_object).is_some_and(|object| has_any_own_entry(&object));
        Ok(ClaudeHooksState {
            hook_version: if has_own { self.recorded_hook_version() } else { None },
            hooks_active: settings.contents().and_then(json_object).is_some_and(|object| has_all_own_entries(&object)),
            claude_found: settings_path.parent().is_some_and(Path::is_dir),
            locked_reason: self.locked_reason(&settings_path, &settings),
            missing_events: settings
                .contents()
                .and_then(json_object)
                .map_or_else(all_events, |object| missing_events(&object)),
        })
    }

    pub(crate) fn status(&self) -> Result<ClaudeHooksState, ClaudeHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.state()
    }

    /// 安裝 hook;已裝好時什麼都不做，被鎖時不寫入(原因在回傳的狀態)。
    pub(crate) fn install(&self) -> Result<ClaudeHooksState, ClaudeHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let settings_path = self.settings_path()?;
        let settings = FileState::read(&settings_path);
        let object = match &settings {
            FileState::Missing => Map::new(),
            FileState::MissingDirectory => return Err(ClaudeHooksFailure::NotFound),
            FileState::File(bytes) => json_object(bytes).ok_or(ClaudeHooksFailure::SettingsNotJson)?,
            FileState::Unusable => {
                return Err(ClaudeHooksFailure::WriteFailed(
                    "settings.json is not a regular file or cannot be read".to_owned(),
                ));
            }
        };
        let mut journal = self.read_journal()?;
        if self.locked_reason(&settings_path, &settings).is_some() {
            return self.state();
        }
        if has_all_own_entries(&object) {
            // 事件齊全但紀錄缺欄位(舊紀錄):只補寫缺的欄位,settings.json 與紀錄其餘欄位不動。
            if journal.is_some() {
                self.backfill_journal(&settings_path)?;
            }
            return self.state();
        }
        if journal.is_none() && has_any_own_entry(&object) {
            return Err(ClaudeHooksFailure::WriteFailed(
                "Purrdr hook entries exist without an install journal; remove them first".to_owned(),
            ));
        }
        if !hooks_shape_is_standard(&object) {
            return Err(ClaudeHooksFailure::WriteFailed(
                "settings.json hooks is not in the documented shape; not changed".to_owned(),
            ));
        }
        let moved = self
            .recorded_settings_path()
            .is_some_and(|recorded| std::path::absolute(&settings_path).is_ok_and(|current| recorded != current));
        if moved && !has_any_own_entry(&object) {
            self.restore_recorded()?;
            journal = None;
        }
        // 設定裡已有自己的項目(舊版安裝補事件):`original` 不能拿已被 Purrdr 改過的檔案,也不能照搬舊紀錄
        // (使用者在第一次安裝之後的修改會在還原時被蓋掉)。取「目前的檔案拿掉 Purrdr 自己的項目」;
        // 若它在內容上等於紀錄裡的 `original`,沿用紀錄的原始 bytes(保留使用者原本的排版)。
        let original = match (&journal, has_any_own_entry(&object)) {
            (Some(journal), true) => {
                let entry = journal
                    .entries
                    .iter()
                    .find(|entry| entry.path == SETTINGS_KEY)
                    .filter(|_| journal.entries.len() == 1)
                    .ok_or_else(|| ClaudeHooksFailure::WriteFailed("the install journal does not describe Claude's settings.json".to_owned()))?;
                let current = settings.contents().unwrap_or_default();
                let stripped = remove_own_entries_from(current)?.unwrap_or_else(|| current.to_vec());
                let stripped_object = json_object(&stripped);
                let recorded_object = entry.original.as_deref().map(json_object);
                match (&entry.original, recorded_object) {
                    (Some(recorded), Some(recorded_object)) if recorded_object == stripped_object => Some(recorded.clone()),
                    // 原本沒有設定檔,拿掉自己的項目後仍是空的:還原時一樣刪掉。
                    (None, _) if stripped_object.as_ref().is_some_and(Map::is_empty) => None,
                    _ => Some(stripped),
                }
            }
            _ => settings.contents().map(<[u8]>::to_vec),
        };
        let mut installed_object = object;
        add_own_entries(&mut installed_object);
        let installed = render_settings(&installed_object);

        // 先留下舊紀錄的 bytes:寫入失敗時換回去,不能讓唯一有效的紀錄不見(設定裡還有 Purrdr 的項目)。
        let directory = self.directory()?;
        let journal_path = self.journal_path()?;
        let previous_journal = fs::read(&journal_path).ok();
        fs::create_dir_all(&directory)?;
        let written = self
            .write_journal(&settings_path, original.as_deref(), &installed)
            .and_then(|()| write_unless_changed(&settings_path, &settings, &installed).map_err(ClaudeHooksFailure::from));
        if let Err(failure) = written {
            match previous_journal {
                Some(bytes) => {
                    let _ = write_atomically(&journal_path, &bytes);
                }
                None => {
                    let _ = fs::remove_dir_all(&directory);
                }
            }
            return Err(failure);
        }
        self.state()
    }

    /// 還原:有安裝紀錄就照紀錄，沒有就只撤掉設定裡自己的項目;最後移除 `~/.purrdr/claude-hooks/`。
    pub(crate) fn restore(&self) -> Result<(), ClaudeHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.restore_recorded()
    }

    fn restore_recorded(&self) -> Result<(), ClaudeHooksFailure> {
        let journal = self.read_journal()?;
        let path = match self.recorded_settings_path() {
            Some(path) => path,
            None => self.settings_path()?,
        };
        let state = FileState::read(&path);
        match (&journal, &state) {
            (_, FileState::Unusable) => {
                return Err(ClaudeHooksFailure::WriteFailed(
                    "settings.json is not a regular file or cannot be read".to_owned(),
                ));
            }
            (_, FileState::Missing | FileState::MissingDirectory) => {}
            (Some(journal), FileState::File(current)) => {
                let entry = journal
                    .entries
                    .iter()
                    .find(|entry| entry.path == SETTINGS_KEY)
                    .filter(|_| journal.entries.len() == 1)
                    .ok_or_else(|| ClaudeHooksFailure::WriteFailed("the install journal does not describe Claude's settings.json".to_owned()))?;
                if entry.matches_installed(current) {
                    match &entry.original {
                        Some(original) => write_unless_changed(&path, &state, original)?,
                        None => {
                            if FileState::read(&path) != state {
                                return Err(ClaudeHooksFailure::WriteFailed("settings.json changed since it was read".to_owned()));
                            }
                            fs::remove_file(&path)?;
                        }
                    }
                } else if let Some(merged) = remove_own_entries_from(current)? {
                    write_unless_changed(&path, &state, &merged)?;
                }
            }
            (None, FileState::File(current)) => {
                if let Some(merged) = remove_own_entries_from(current)? {
                    write_unless_changed(&path, &state, &merged)?;
                }
            }
        }
        match fs::remove_dir_all(self.directory()?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// 處理 `claude_hooks.*`。
    pub(crate) async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::ClaudeHooksStatus(request) => state_reply(
                request.request_id,
                self.status(),
                |request_id, hooks_active, claude_found, locked_reason, missing_events, hook_version| {
                    ServerMessage::ClaudeHooksStatusResult(ClaudeHooksStatusResult {
                        request_id,
                        hooks_active,
                        claude_found,
                        locked_reason,
                        missing_events: Some(missing_events),
                        hook_version,
                    })
                },
            ),
            ClientMessage::ClaudeHooksInstall(request) => state_reply(
                request.request_id,
                self.install(),
                |request_id, hooks_active, claude_found, locked_reason, missing_events, hook_version| {
                    ServerMessage::ClaudeHooksInstallResult(ClaudeHooksInstallResult {
                        request_id,
                        hooks_active,
                        claude_found,
                        locked_reason,
                        missing_events: Some(missing_events),
                        hook_version,
                    })
                },
            ),
            ClientMessage::ClaudeHooksRemove(request) => state_reply(
                request.request_id,
                self.restore().and_then(|()| self.status()),
                |request_id, hooks_active, claude_found, locked_reason, missing_events, hook_version| {
                    ServerMessage::ClaudeHooksRemoveResult(ClaudeHooksRemoveResult {
                        request_id,
                        hooks_active,
                        claude_found,
                        locked_reason,
                        missing_events: Some(missing_events),
                        hook_version,
                    })
                },
            ),
            _ => error(None, ErrorCode::InternalError, "not a Claude hooks request"),
        }
    }
}

/// 三種結果訊息共用的狀態欄位:成功時交給 `build` 組訊息，失敗回錯誤。
fn state_reply(
    request_id: String,
    outcome: Result<ClaudeHooksState, ClaudeHooksFailure>,
    build: impl FnOnce(String, bool, bool, Option<String>, Vec<String>, Option<i64>) -> ServerMessage,
) -> ServerMessage {
    match outcome {
        Ok(state) => build(
            request_id,
            state.hooks_active,
            state.claude_found,
            state.locked_reason,
            state.missing_events,
            state.hook_version,
        ),
        Err(failure) => failure_reply(request_id, failure),
    }
}

fn failure_reply(request_id: String, failure: ClaudeHooksFailure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        ClaudeHooksFailure::NotFound => error(request_id, ErrorCode::ClaudeNotFound, "~/.claude does not exist"),
        ClaudeHooksFailure::SettingsNotJson => error(request_id, ErrorCode::ClaudeSettingsNotJson, "Claude settings.json is not a valid JSON object"),
        ClaudeHooksFailure::WriteFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        ClaudeHooksFailure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

fn read_object(path: &Path) -> Option<Map<String, Value>> {
    json_object(&fs::read(path).ok()?)
}

// MARK: - hook 項目

fn is_own_hook(hook: &Value) -> bool {
    hook.get("command").and_then(Value::as_str).is_some_and(|command| command.contains(OWN_MARKER))
}

fn own_group(timeout: u64) -> Value {
    json!({"hooks": [{"type": "command", "command": hook_command(), "timeout": timeout}]})
}

fn event_has_own_entry(object: &Map<String, Value>, event: &str) -> bool {
    object
        .get("hooks")
        .and_then(|hooks| hooks.get(event))
        .and_then(Value::as_array)
        .is_some_and(|groups| groups.iter().any(|group| group_hooks(group).iter().any(is_own_hook)))
}

fn group_hooks(group: &Value) -> &[Value] {
    group.get("hooks").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn has_all_own_entries(object: &Map<String, Value>) -> bool {
    HOOK_EVENTS.iter().all(|(event, _)| event_has_own_entry(object, event))
}

fn all_events() -> Vec<String> {
    HOOK_EVENTS.iter().map(|(event, _)| (*event).to_owned()).collect()
}

/// 還沒有自己項目的事件;舊版主機服務裝的設定缺 `PermissionRequest`。
fn missing_events(object: &Map<String, Value>) -> Vec<String> {
    HOOK_EVENTS
        .iter()
        .filter(|(event, _)| !event_has_own_entry(object, event))
        .map(|(event, _)| (*event).to_owned())
        .collect()
}

fn has_any_own_entry(object: &Map<String, Value>) -> bool {
    HOOK_EVENTS.iter().any(|(event, _)| event_has_own_entry(object, event))
}

/// `hooks` 與要接的事件若已存在，必須是物件與陣列(否則不動，免得蓋掉使用者的資料)。
fn hooks_shape_is_standard(object: &Map<String, Value>) -> bool {
    match object.get("hooks") {
        None => true,
        Some(Value::Object(hooks)) => HOOK_EVENTS.iter().all(|(event, _)| hooks.get(*event).is_none_or(Value::is_array)),
        Some(_) => false,
    }
}

/// 每個事件在原有的群組後面加自己的一組(不碰使用者的群組);`hooks` 不是物件時換成物件。
fn add_own_entries(object: &mut Map<String, Value>) {
    let hooks = object.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let hooks = hooks.as_object_mut().expect("上面確認過是物件");
    for (event, timeout) in HOOK_EVENTS {
        let groups = hooks.entry(event).or_insert_with(|| json!([]));
        if !groups.is_array() {
            *groups = json!([]);
        }
        let groups = groups.as_array_mut().expect("上面確認過是陣列");
        groups.retain(|group| !group_hooks(group).iter().any(is_own_hook));
        groups.push(own_group(timeout));
    }
}

/// 撤掉設定裡自己的項目(只動含自己指令的群組，群組裡別人的 hook 保留);沒有自己的項目時 `None`。
fn remove_own_entries_from(current: &[u8]) -> Result<Option<Vec<u8>>, ClaudeHooksFailure> {
    let mut object = json_object(current).ok_or(ClaudeHooksFailure::SettingsNotJson)?;
    let Some(hooks) = object.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    let mut changed = false;
    for (event, _) in HOOK_EVENTS {
        let Some(groups) = hooks.get_mut(event).and_then(Value::as_array_mut) else {
            continue;
        };
        let before = groups.len();
        groups.retain_mut(|group| {
            let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let kept = entries.len();
            entries.retain(|hook| !is_own_hook(hook));
            let removed_any = entries.len() != kept;
            changed |= removed_any;
            !(removed_any && entries.is_empty())
        });
        changed |= groups.len() != before;
        if groups.is_empty() {
            hooks.remove(event);
        }
    }
    if !changed {
        return Ok(None);
    }
    if hooks.is_empty() {
        object.remove("hooks");
    }
    Ok(Some(render_settings(&object)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_failures_are_classified_in_one_place() {
        use crate::agent_setup::FailureKind::{Failed, Locked};
        use crate::agent_setup::{SetupItem, tests_support::assert_classified};
        assert_classified(
            SetupItem::ClaudeHook,
            vec![
                (ClaudeHooksFailure::NotFound, Failed, "claude_not_found"),
                (ClaudeHooksFailure::SettingsNotJson, Locked, "claude_settings_not_json"),
                (ClaudeHooksFailure::WriteFailed("x".into()), Failed, "claude_write_failed"),
                (ClaudeHooksFailure::Internal("x".into()), Failed, "claude_internal_error"),
            ],
            ClaudeHooksFailure::item_failure,
        );
    }

    fn hooks_in(home: &Path, directory: &str) -> (ClaudeHooks, PathBuf) {
        let directory = home.join(directory);
        fs::create_dir_all(&directory).unwrap();
        let settings = directory.join("settings.json");
        fs::write(&settings, ORIGINAL).unwrap();
        let hooks = ClaudeHooks {
            home: Some(home.to_owned()),
            config_directory: Some(directory),
            managed_settings: None,
        };
        (hooks, settings)
    }

    fn rewrite_journal(hooks: &ClaudeHooks, change: impl FnOnce(&mut Map<String, Value>)) {
        let path = hooks.journal_path().unwrap();
        let mut journal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(journal.as_object_mut().unwrap());
        fs::write(&path, journal.to_string()).unwrap();
    }

    const ORIGINAL: &str = "{\"theme\": \"dark\"}\n";

    #[test]
    fn uninstall_restores_a_custom_claude_directory_without_knowing_it() {
        let home = tempfile::tempdir().unwrap();
        let (hooks, settings) = hooks_in(home.path(), "custom");
        assert!(hooks.install().unwrap().hooks_active);

        ClaudeHooks::for_uninstall(home.path().to_owned(), None).restore().unwrap();

        assert_eq!(fs::read_to_string(&settings).unwrap(), ORIGINAL);
        assert!(!home.path().join(FEATURE_DIRECTORY).exists());
    }

    #[test]
    fn a_journal_without_the_settings_path_falls_back_to_the_environment() {
        let home = tempfile::tempdir().unwrap();
        let (hooks, settings) = hooks_in(home.path(), "custom");
        hooks.install().unwrap();
        rewrite_journal(&hooks, |journal| drop(journal.remove(SETTINGS_PATH_FIELD)));

        ClaudeHooks::for_uninstall(home.path().to_owned(), hooks.config_directory.clone())
            .restore()
            .unwrap();

        assert_eq!(fs::read_to_string(&settings).unwrap(), ORIGINAL);
    }

    #[test]
    fn installing_again_records_the_missing_settings_path() {
        let home = tempfile::tempdir().unwrap();
        let (hooks, settings) = hooks_in(home.path(), "custom");
        hooks.install().unwrap();
        rewrite_journal(&hooks, |journal| drop(journal.remove(SETTINGS_PATH_FIELD)));

        hooks.install().unwrap();

        assert_eq!(hooks.recorded_settings_path(), Some(settings));
    }

    #[test]
    fn installing_into_another_claude_directory_restores_the_previous_one() {
        let home = tempfile::tempdir().unwrap();
        let (first, first_settings) = hooks_in(home.path(), "first");
        let (second, second_settings) = hooks_in(home.path(), "second");
        first.install().unwrap();

        assert!(second.install().unwrap().hooks_active);

        assert_eq!(fs::read_to_string(&first_settings).unwrap(), ORIGINAL);
        second.restore().unwrap();
        assert_eq!(fs::read_to_string(&second_settings).unwrap(), ORIGINAL);
    }
}

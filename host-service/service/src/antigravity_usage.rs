//! Antigravity 的方案用量與 status line 包裝(raychiutw/purrdr.host#142,ADR-0023)。
//!
//! agy 只把 `quota` 交給 status line 指令，所以包裝 `~/.gemini/antigravity-cli/settings.json` 的 `statusLine`:
//! 指令換成主機服務執行檔的 `antigravity-statusline` 子命令(`antigravity_statusline.rs`),它存下用得到的欄位，
//! 再把輸入交給使用者原本的 status line。檔案與安裝紀錄與 app 的 `AntigravityPlanUsageHost`(purrdr.ios)相同，
//! app 經 SSH 裝的 `statusline.sh` 由主機服務接手(換成執行檔、沿用安裝紀錄),不疊兩層。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{
    ClaudeUsageFailure, FileState, Journal, epoch_seconds, format_time, home_relative_path, json_object, read_json_file, render_settings, single_entry_journal,
    write_unless_changed,
};
use crate::connection::error;
use crate::protocol::{
    AntigravityModelGroup, AntigravityUsageInstallResult, AntigravityUsagePeriod, AntigravityUsageRemoveResult, AntigravityUsageStatusResult, ClientMessage,
    ErrorCode, PlanUsagePeriodKind, ServerMessage, UsageAntigravityResult,
};

/// 包裝的資料夾(相對家目錄)。
pub(crate) const FEATURE_DIRECTORY: &str = ".purrdr/antigravity-usage";
/// 每個 session 一份狀態檔的資料夾(相對家目錄)。
pub(crate) const SESSIONS_DIRECTORY: &str = ".purrdr/antigravity-usage/sessions";
/// 安裝紀錄裡設定檔的路徑(相對家目錄，同 app)。
const SETTINGS_KEY: &str = ".gemini/antigravity-cli/settings.json";
/// macOS／Linux 寫進 `statusLine.command` 的指令:安裝好的主機服務執行檔(agy 以 shell 執行,`~` 會展開)。
#[cfg_attr(windows, allow(dead_code))]
const UNIX_WRAPPER_COMMAND: &str = "~/.purrdr/host-service/bin/purrdr-host-service antigravity-statusline";
/// Windows 的指令(raychiutw/purrdr.host#164 實測):agy 用 cmd.exe 執行，不展開 `~`、引號會被跳脫成 `\"`，
/// 所以用 `%USERPROFILE%` 且不含引號;`cd /d` 不加引號能容忍含空白的路徑，資料夾或執行檔不在時安靜結束(exit 0)。
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_WRAPPER_COMMAND: &str =
    r"cd /d %USERPROFILE%\.purrdr\host-service\bin 2>nul && (if exist purrdr-host-service.exe purrdr-host-service.exe antigravity-statusline) || exit /b 0";
/// 寫進 `statusLine.command` 的指令。
pub(crate) const WRAPPER_COMMAND: &str = if cfg!(windows) { WINDOWS_WRAPPER_COMMAND } else { UNIX_WRAPPER_COMMAND };
/// app 經 SSH 裝的舊包裝腳本。
const OLD_WRAPPER_COMMAND: &str = "~/.purrdr/antigravity-usage/statusline.sh";
/// 讀得懂的 bucket:Gemini 與第三方模型各 5 小時與每週。
pub(crate) const BUCKETS: [(&str, AntigravityModelGroup, PlanUsagePeriodKind); 4] = [
    ("gemini-5h", AntigravityModelGroup::Gemini, PlanUsagePeriodKind::FiveHour),
    ("gemini-weekly", AntigravityModelGroup::Gemini, PlanUsagePeriodKind::Week),
    ("3p-5h", AntigravityModelGroup::ThirdParty, PlanUsagePeriodKind::FiveHour),
    ("3p-weekly", AntigravityModelGroup::ThirdParty, PlanUsagePeriodKind::Week),
];

/// 同一個行程裡一次只改一次設定。
static SERIAL: Mutex<()> = Mutex::new(());

/// 包裝目前的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AntigravityUsageState {
    pub wrapper_active: bool,
    pub antigravity_found: bool,
    pub supported: bool,
}

#[derive(Debug)]
pub enum AntigravityUsageFailure {
    NotFound,
    SettingsNotJson,
    WriteFailed(String),
    Internal(String),
}

impl AntigravityUsageFailure {
    /// 啟用 Agent 用的分類:`settings.json` 讀不懂是 `Locked`,其餘 `Failed`。
    pub(crate) fn item_failure(&self) -> crate::agent_setup::ItemFailure {
        use crate::agent_setup::ItemFailure;
        match self {
            AntigravityUsageFailure::NotFound => ItemFailure::failed("antigravity_usage_not_found", "~/.gemini/antigravity-cli does not exist"),
            AntigravityUsageFailure::SettingsNotJson => {
                ItemFailure::locked("antigravity_usage_settings_not_json", "Antigravity settings.json is not a valid JSON object")
            }
            AntigravityUsageFailure::WriteFailed(message) => ItemFailure::failed("antigravity_usage_write_failed", message.clone()),
            AntigravityUsageFailure::Internal(message) => ItemFailure::failed("antigravity_usage_internal_error", message.clone()),
        }
    }
}

impl From<ClaudeUsageFailure> for AntigravityUsageFailure {
    fn from(failure: ClaudeUsageFailure) -> Self {
        match failure {
            ClaudeUsageFailure::SettingsNotJson => AntigravityUsageFailure::SettingsNotJson,
            ClaudeUsageFailure::WriteFailed(message) => AntigravityUsageFailure::WriteFailed(message),
            ClaudeUsageFailure::InvalidRequest(message) => AntigravityUsageFailure::Internal(message.to_owned()),
            ClaudeUsageFailure::Internal(message) => AntigravityUsageFailure::Internal(message),
        }
    }
}

impl From<std::io::Error> for AntigravityUsageFailure {
    fn from(error: std::io::Error) -> Self {
        AntigravityUsageFailure::WriteFailed(error.to_string())
    }
}

/// cmd.exe 會拆開或展開的字元:家目錄含這些時 `%USERPROFILE%` 展開後指令會壞。
#[cfg_attr(not(windows), allow(dead_code))]
const CMD_SPECIAL_CHARACTERS: &[char] = &['&', '^', '|', '<', '>', '(', ')', '%', '!'];

/// Windows 的指令:家目錄沒有 cmd 特殊字元就用 `%USERPROFILE%`，有就改用 8.3 短路徑;取不到短路徑回 `WriteFailed`。
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_wrapper_command(home: &Path, short_path: &dyn Fn(&Path) -> Option<PathBuf>) -> Result<String, AntigravityUsageFailure> {
    windows_command(WINDOWS_WRAPPER_COMMAND, home, short_path).map_err(AntigravityUsageFailure::WriteFailed)
}

/// 以 `%USERPROFILE%` 開頭的 cmd 指令(status line 包裝與手機核准 hook 共用):家目錄含 cmd 特殊字元時換成 8.3 短路徑;
/// 取不到短路徑回原因。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_command(template: &str, home: &Path, short_path: &dyn Fn(&Path) -> Option<PathBuf>) -> Result<String, String> {
    if !home.to_string_lossy().contains(CMD_SPECIAL_CHARACTERS) {
        return Ok(template.to_owned());
    }
    let short_home = short_path(home)
        .map(|path| path.to_string_lossy().into_owned())
        .filter(|path| !path.contains(CMD_SPECIAL_CHARACTERS))
        .ok_or_else(|| "the home folder name has characters cmd.exe cannot run and has no 8.3 short path".to_owned())?;
    Ok(template.replacen("%USERPROFILE%", &short_home, 1))
}

/// 是 `windows_wrapper_command` 寫出的指令(只有家目錄那段不同)。
fn is_windows_wrapper(command: &str) -> bool {
    let Some((head, tail)) = WINDOWS_WRAPPER_COMMAND.split_once("%USERPROFILE%") else {
        return false;
    };
    command.len() > head.len() + tail.len() && command.starts_with(head) && command.ends_with(tail)
}

/// 是 Purrdr 的包裝(主機服務執行檔或 app 的舊腳本)。
fn is_wrapper(command: Option<&str>) -> bool {
    matches!(command, Some(WRAPPER_COMMAND | OLD_WRAPPER_COMMAND)) || command.is_some_and(is_windows_wrapper)
}

fn status_line(settings: Option<&[u8]>) -> Option<Map<String, Value>> {
    json_object(settings?)?.get("statusLine")?.as_object().cloned()
}

fn status_line_command(settings: Option<&[u8]>) -> Option<String> {
    Some(status_line(settings)?.get("command")?.as_str()?.to_owned())
}

/// 包裝存下的用量。
#[derive(Debug, Default)]
struct StoredUsage {
    captured_at: Option<String>,
    periods: Vec<AntigravityUsagePeriod>,
    model: Option<String>,
}

/// Antigravity 包裝的主機端。
#[derive(Debug, Clone)]
pub struct AntigravityUsage {
    home: Option<PathBuf>,
}

impl AntigravityUsage {
    pub fn new(home: Option<PathBuf>) -> Self {
        AntigravityUsage { home }
    }

    fn home(&self) -> Result<&Path, AntigravityUsageFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| AntigravityUsageFailure::Internal("the home directory is unknown".to_owned()))
    }

    /// 寫進 `statusLine.command` 的指令(Windows 依家目錄名稱決定寫法)。
    fn wrapper_command(&self) -> Result<String, AntigravityUsageFailure> {
        if cfg!(windows) {
            windows_wrapper_command(self.home()?, &crate::install::system::windows_short_path)
        } else {
            Ok(WRAPPER_COMMAND.to_owned())
        }
    }

    fn directory(&self) -> Result<PathBuf, AntigravityUsageFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    fn settings_path(&self) -> Result<PathBuf, AntigravityUsageFailure> {
        Ok(self.home()?.join(SETTINGS_KEY))
    }

    fn journal_path(&self) -> Result<PathBuf, AntigravityUsageFailure> {
        Ok(self.directory()?.join("journal.json"))
    }

    fn read_journal(&self) -> Result<Option<Journal>, AntigravityUsageFailure> {
        let unreadable = || AntigravityUsageFailure::WriteFailed("the install journal is unreadable".to_owned());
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

    /// 寫安裝紀錄(app 的 `HostWriteJournal` 格式，只存 `installedDigest`)。
    fn write_journal(&self, original: Option<&[u8]>, installed: &[u8], created_directories: &[String]) -> Result<(), AntigravityUsageFailure> {
        Ok(write_atomically(
            &self.journal_path()?,
            single_entry_journal(SETTINGS_KEY, original, installed, created_directories).as_bytes(),
        )?)
    }

    fn state(&self) -> Result<AntigravityUsageState, AntigravityUsageFailure> {
        self.read_journal()?;
        let settings = FileState::read(&self.settings_path()?);
        Ok(AntigravityUsageState {
            wrapper_active: is_wrapper(status_line_command(settings.contents()).as_deref()),
            antigravity_found: self.settings_path()?.parent().is_some_and(Path::is_dir),
            supported: true,
        })
    }

    /// settings.json 是唯讀(使用者鎖住):Purrdr 不寫。
    pub(crate) fn locked_reason(&self) -> Option<String> {
        let path = self.settings_path().ok()?;
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.permissions().readonly())
            .then(|| "settings.json is read-only".to_owned())
    }

    pub(crate) fn status(&self) -> Result<AntigravityUsageState, AntigravityUsageFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.state()
    }

    /// 安裝包裝;已裝好時沿用安裝紀錄，舊腳本換成執行檔。
    pub(crate) fn install(&self) -> Result<AntigravityUsageState, AntigravityUsageFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let settings_path = self.settings_path()?;
        let settings = FileState::read(&settings_path);
        let object = match &settings {
            FileState::Missing => Map::new(),
            FileState::MissingDirectory => return Err(AntigravityUsageFailure::NotFound),
            FileState::File(bytes) => json_object(bytes).ok_or(AntigravityUsageFailure::SettingsNotJson)?,
            FileState::Unusable => {
                return Err(AntigravityUsageFailure::WriteFailed(
                    "settings.json is not a regular file or cannot be read".to_owned(),
                ));
            }
        };
        let journal = self.read_journal()?;
        let current_line = status_line(settings.contents());
        let current_command = current_line.as_ref().and_then(|line| line.get("command")?.as_str().map(str::to_owned));
        if is_wrapper(current_command.as_deref()) {
            let Some(journal) = journal else {
                return Err(AntigravityUsageFailure::WriteFailed(
                    "the wrapper is active without an install journal".to_owned(),
                ));
            };
            self.adopt(&journal, &settings, object)?;
            return self.state();
        }
        // 沒裝過，或使用者裝好後自己換掉了 status line:以目前的設定為原本的。
        let original_command = current_line
            .as_ref()
            .filter(|line| line.get("enabled").and_then(Value::as_bool) != Some(false))
            .and_then(|_| current_command.clone());
        let mut line = current_line.unwrap_or_default();
        line.insert("type".to_owned(), json!("command"));
        line.insert("command".to_owned(), json!(self.wrapper_command()?));
        line.insert("enabled".to_owned(), json!(true));
        if original_command.is_none() {
            line.insert("stack_with_default".to_owned(), json!(true));
        }
        let mut installed_object = object;
        installed_object.insert("statusLine".to_owned(), Value::Object(line));
        let installed = render_settings(&installed_object);

        let directory = self.directory()?;
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory)?;
        if let Some(command) = &original_command {
            write_atomically(&directory.join("original-command"), command.as_bytes())?;
        }
        self.write_journal(settings.contents(), &installed, &[])?;
        write_unless_changed(&settings_path, &settings, &installed)?;
        self.state()
    }

    /// 接手已裝好的包裝：舊腳本換成執行檔，安裝紀錄沿用原本的內容、更新安裝後的雜湊。
    fn adopt(&self, journal: &Journal, settings: &FileState, mut object: Map<String, Value>) -> Result<(), AntigravityUsageFailure> {
        let settings_path = self.settings_path()?;
        let wrapper_command = self.wrapper_command()?;
        if let Some(Value::Object(line)) = object.get_mut("statusLine") {
            line.insert("command".to_owned(), json!(wrapper_command));
        }
        let adopted = render_settings(&object);
        let entry = journal
            .entries
            .iter()
            .find(|entry| entry.path == SETTINGS_KEY)
            .ok_or_else(|| AntigravityUsageFailure::WriteFailed("the install journal has no settings.json entry".to_owned()))?;
        let current = settings.contents().unwrap_or_default();
        if status_line_command(Some(current)).as_deref() == Some(wrapper_command.as_str()) {
            return Ok(());
        }
        // 使用者裝好後改過其他設定時，安裝紀錄只剩雜湊比對不出來，還原會改走 merge;沒改過就維持可逐 byte 還原。
        let created = journal.created_directories.clone().unwrap_or_default();
        if entry.matches_installed(current) {
            self.write_journal(entry.original.as_deref(), &adopted, &created)?;
        }
        write_unless_changed(&settings_path, settings, &adopted)?;
        let _ = fs::remove_file(self.directory()?.join("statusline.sh"));
        Ok(())
    }

    /// 主機服務啟動時接手 app 裝的舊腳本;沒有舊腳本時什麼都不做。
    pub(crate) fn take_over_old_wrapper(&self) -> Result<(), AntigravityUsageFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let settings = FileState::read(&self.settings_path()?);
        if status_line_command(settings.contents()).as_deref() != Some(OLD_WRAPPER_COMMAND) {
            return Ok(());
        }
        let Some(journal) = self.read_journal()? else {
            return Ok(());
        };
        let object = settings.contents().and_then(json_object).ok_or(AntigravityUsageFailure::SettingsNotJson)?;
        self.adopt(&journal, &settings, object)
    }

    /// 還原原本的設定，移除 `~/.purrdr/antigravity-usage/`。沒有安裝紀錄時什麼都不做。
    pub fn restore(&self) -> Result<(), AntigravityUsageFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(journal) = self.read_journal()? else {
            return Ok(());
        };
        let mut changes: Vec<(PathBuf, FileState, Option<Vec<u8>>)> = Vec::new();
        for entry in &journal.entries {
            if entry.path != SETTINGS_KEY {
                return Err(AntigravityUsageFailure::WriteFailed(
                    "the install journal names a file that is not Antigravity's settings.json".to_owned(),
                ));
            }
            let path = self.settings_path()?;
            let state = FileState::read(&path);
            let current = match &state {
                FileState::File(current) => current,
                FileState::Missing | FileState::MissingDirectory => continue,
                FileState::Unusable => {
                    return Err(AntigravityUsageFailure::WriteFailed(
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
                        return Err(AntigravityUsageFailure::WriteFailed("settings.json changed since it was read".to_owned()));
                    }
                    fs::remove_file(&path)?;
                }
            }
        }
        for directory in journal.created_directories.iter().flatten().rev() {
            if let Some(path) = self.relative_path(directory) {
                let _ = fs::remove_dir(path);
            }
        }
        match fs::remove_dir_all(self.directory()?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn relative_path(&self, text: &str) -> Option<PathBuf> {
        home_relative_path(self.home.as_deref(), text)
    }

    /// 包裝存下的用量;重置時間已過的週期不回。
    fn usage(&self) -> Result<StoredUsage, AntigravityUsageFailure> {
        let Some(file) = read_json_file(&self.directory()?.join("usage.json")) else {
            return Ok(StoredUsage::default());
        };
        let Some(captured) = epoch_seconds(&file["captured_at"]) else {
            return Ok(StoredUsage::default());
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_secs_f64());
        let input = &file["status_line_input"];
        let mut periods = Vec::new();
        for (key, group, kind) in BUCKETS {
            let bucket = &input["quota"][key];
            if bucket["disabled"].as_bool() == Some(true) {
                continue;
            }
            let Some(remaining) = bucket["remaining_fraction"].as_f64().filter(|remaining| remaining.is_finite()) else {
                continue;
            };
            let resets = bucket["reset_time"]
                .as_str()
                .and_then(|text| humantime::parse_rfc3339_weak(text.trim_end_matches('Z')).ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs_f64())
                .or_else(|| epoch_seconds(&bucket["reset_in_seconds"]).map(|seconds| captured + seconds));
            if resets.is_some_and(|resets| resets <= now) {
                continue;
            }
            periods.push(AntigravityUsagePeriod {
                group,
                kind,
                used_percentage: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                resets_at: resets.and_then(format_time),
            });
        }
        let model = input["model"]["id"]
            .as_str()
            .or_else(|| input["model"]["display_name"].as_str())
            .map(str::to_owned);
        Ok(StoredUsage {
            captured_at: format_time(captured),
            periods,
            model,
        })
    }

    /// 用量檔目前的讀數(給用量通知);讀不到就是空的。
    pub(crate) fn notification_readings(&self) -> Vec<crate::usage_push::Reading> {
        self.usage()
            .map(|usage| crate::usage_push::antigravity_readings_from(&usage.periods))
            .unwrap_or_default()
    }

    // MARK: - 協定

    /// 處理 `usage.antigravity` 與 `antigravity_usage.*`。
    pub(crate) async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::UsageAntigravity(request) => match self.status().and_then(|state| Ok((state, self.usage()?))) {
                Ok((state, usage)) => ServerMessage::UsageAntigravityResult(UsageAntigravityResult {
                    request_id: request.request_id,
                    wrapper_active: state.wrapper_active,
                    antigravity_found: state.antigravity_found,
                    captured_at: usage.captured_at,
                    periods: usage.periods,
                    model: usage.model,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AntigravityUsageStatus(request) => match self.status() {
                Ok(state) => ServerMessage::AntigravityUsageStatusResult(AntigravityUsageStatusResult {
                    request_id: request.request_id,
                    wrapper_active: state.wrapper_active,
                    antigravity_found: state.antigravity_found,
                    supported: state.supported,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AntigravityUsageInstall(request) => match self.install() {
                Ok(state) => ServerMessage::AntigravityUsageInstallResult(AntigravityUsageInstallResult {
                    request_id: request.request_id,
                    wrapper_active: state.wrapper_active,
                    antigravity_found: state.antigravity_found,
                    supported: state.supported,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AntigravityUsageRemove(request) => match self.restore().and_then(|()| self.status()) {
                Ok(state) => ServerMessage::AntigravityUsageRemoveResult(AntigravityUsageRemoveResult {
                    request_id: request.request_id,
                    wrapper_active: state.wrapper_active,
                    antigravity_found: state.antigravity_found,
                    supported: state.supported,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not an Antigravity usage request"),
        }
    }
}

fn failure_reply(request_id: String, failure: AntigravityUsageFailure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        AntigravityUsageFailure::NotFound => error(request_id, ErrorCode::AntigravityNotFound, "~/.gemini/antigravity-cli does not exist"),
        AntigravityUsageFailure::SettingsNotJson => error(
            request_id,
            ErrorCode::AntigravitySettingsNotJson,
            "Antigravity settings.json is not a valid JSON object",
        ),
        AntigravityUsageFailure::WriteFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        AntigravityUsageFailure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

/// 使用者在安裝後又改過設定：只撤掉 `statusLine` 的修改(已換掉就不動),其他內容保留。
fn merge(current: &[u8], original: Option<&[u8]>) -> Result<Vec<u8>, AntigravityUsageFailure> {
    let mut object = json_object(current).ok_or(AntigravityUsageFailure::SettingsNotJson)?;
    if !is_wrapper(status_line_command(Some(current)).as_deref()) {
        return Ok(current.to_vec());
    }
    match status_line(original) {
        Some(line) => object.insert("statusLine".to_owned(), Value::Object(line)),
        None => object.remove("statusLine"),
    };
    Ok(render_settings(&object))
}

/// 一則 status line 輸入只留下用得到的欄位(方案用量);沒有 `quota` 時是 `None`。
pub(crate) fn usage_record(input: &Value, captured_at: u64) -> Option<Value> {
    let quota = input.get("quota")?.as_object()?;
    let mut kept = Map::new();
    for (key, _, _) in BUCKETS {
        let Some(bucket) = quota.get(key).and_then(Value::as_object) else { continue };
        let fields: Map<String, Value> = ["remaining_fraction", "reset_time", "reset_in_seconds", "disabled"]
            .into_iter()
            .filter_map(|field| bucket.get(field).map(|value| (field.to_owned(), value.clone())))
            .collect();
        kept.insert(key.to_owned(), Value::Object(fields));
    }
    let mut status_line_input = json!({"quota": kept});
    if let Some(model) = model_fields(input, false) {
        status_line_input["model"] = model;
    }
    Some(json!({"captured_at": captured_at, "status_line_input": status_line_input}))
}

/// 每個 session 的狀態檔內容(context 用量與模型);session id 不合規則時是 `None`。
pub(crate) fn session_record(input: &Value, captured_at: u64) -> Option<(String, Value)> {
    let session_id = input.get("session_id")?.as_str()?;
    if !crate::claude_usage::is_valid_session_id(session_id) {
        return None;
    }
    let context = &input["context_window"];
    let mut kept_context = Map::new();
    for field in ["used_percentage", "context_window_size"] {
        if let Some(value) = context.get(field) {
            kept_context.insert(field.to_owned(), value.clone());
        }
    }
    let mut status_line_input = json!({"context_window": kept_context});
    if let Some(model) = model_fields(input, true) {
        status_line_input["model"] = model;
    }
    // 權限模式與 effort(`agent.controls` 讀;#344):cycle_mode 只在非 default 模式才有,effort 在根層(物件或字串)。
    if let Some(mode) = input.get("cycle_mode").filter(|value| value.is_string()) {
        status_line_input["cycle_mode"] = mode.clone();
    }
    if let Some(version) = input.get("version").filter(|value| value.is_string()) {
        status_line_input["version"] = version.clone();
    }
    if let Some(effort) = input
        .get("effort")
        .filter(|value| value.is_string() || value.get("level").is_some_and(Value::is_string))
    {
        status_line_input["effort"] = effort.clone();
    }
    Some((
        session_id.to_owned(),
        json!({"captured_at": captured_at, "session_id": session_id, "status_line_input": status_line_input}),
    ))
}

/// `with_effort`:session 檔多留 effort(`agent.controls` 讀);用量檔不留。
fn model_fields(input: &Value, with_effort: bool) -> Option<Value> {
    let model = input.get("model")?.as_object()?;
    let fields: &[&str] = if with_effort {
        &["id", "display_name", "effort"]
    } else {
        &["id", "display_name"]
    };
    let kept: Map<String, Value> = fields
        .iter()
        .copied()
        .filter_map(|field| {
            model
                .get(field)
                .filter(|value| value.is_string())
                .map(|value| (field.to_owned(), value.clone()))
        })
        .collect();
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// session 檔超過這麼久沒更新就清掉。
pub(crate) const SESSION_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_command_survives_cmd_exe_as_agy_runs_it() {
        assert!(!WINDOWS_WRAPPER_COMMAND.contains('"'), "agy 會把引號跳脫成 \\\"，cmd.exe 看不懂");
        assert!(!WINDOWS_WRAPPER_COMMAND.contains('~'), "cmd.exe 不展開 ~");
        assert!(WINDOWS_WRAPPER_COMMAND.contains("%USERPROFILE%"));
        assert!(WINDOWS_WRAPPER_COMMAND.contains("purrdr-host-service.exe antigravity-statusline"));
        assert!(WINDOWS_WRAPPER_COMMAND.ends_with("|| exit /b 0"), "執行檔不在時要安靜結束");
    }

    fn no_short_path(_path: &Path) -> Option<PathBuf> {
        None
    }

    #[test]
    fn a_plain_home_keeps_the_userprofile_command() {
        let command = windows_wrapper_command(Path::new(r"C:\Users\Ray Chiu"), &no_short_path).unwrap();

        assert_eq!(command, WINDOWS_WRAPPER_COMMAND);
    }

    #[test]
    fn a_home_with_cmd_special_characters_uses_its_short_path() {
        for name in ["A&B", "A^B", "A|B", "A<B", "A>B", "A(B)", "A%B"] {
            let home = PathBuf::from(format!(r"C:\Users\{name}"));
            let command = windows_wrapper_command(&home, &|_| Some(PathBuf::from(r"C:\Users\AB1234~1"))).unwrap();

            assert!(command.starts_with(r"cd /d C:\Users\AB1234~1\.purrdr\host-service\bin "), "{name}: {command}");
            assert!(!command.contains("%USERPROFILE%") && !command.contains(name), "{name}: {command}");
            assert!(command.ends_with("|| exit /b 0"));
            assert!(is_wrapper(Some(&command)), "要認得自己寫的指令: {command}");
        }
    }

    #[test]
    fn a_special_home_without_a_usable_short_path_is_refused() {
        let missing = windows_wrapper_command(Path::new(r"C:\Users\A&B"), &no_short_path);
        let still_special = windows_wrapper_command(Path::new(r"C:\Users\A&B"), &|_| Some(PathBuf::from(r"C:\Users\A&B")));

        assert!(matches!(missing, Err(AntigravityUsageFailure::WriteFailed(_))));
        assert!(matches!(still_special, Err(AntigravityUsageFailure::WriteFailed(_))));
    }

    #[test]
    fn other_commands_are_not_mistaken_for_the_wrapper() {
        assert!(!is_wrapper(Some(r"cd /d C:\x 2>nul && other")));
        assert!(!is_wrapper(Some(
            r"cd /d C:\Users\x\.purrdr\host-service\bin 2>nul && (if exist evil.exe evil.exe) || exit /b 0"
        )));
    }

    #[test]
    fn item_failures_are_classified_in_one_place() {
        use crate::agent_setup::ItemFailure::{Failed, Locked};
        let table = [
            (AntigravityUsageFailure::NotFound, ("failed", "antigravity_usage_not_found")),
            (AntigravityUsageFailure::SettingsNotJson, ("locked", "antigravity_usage_settings_not_json")),
            (AntigravityUsageFailure::WriteFailed("x".into()), ("failed", "antigravity_usage_write_failed")),
            (AntigravityUsageFailure::Internal("x".into()), ("failed", "antigravity_usage_internal_error")),
        ];
        for (failure, expected) in table {
            let actual = failure.item_failure();
            let (kind, reason) = match &actual {
                Locked { reason, .. } => ("locked", *reason),
                Failed { reason, .. } => ("failed", *reason),
            };
            assert_eq!((kind, reason), expected, "{failure:?}");
        }
    }
}

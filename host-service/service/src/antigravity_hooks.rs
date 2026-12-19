//! Antigravity 手機核准 hook 的安裝與還原(raychiutw/purrdr.host#207)。
//!
//! 只在 `~/.gemini/config/hooks.json` 加一個具名 hook [`OWN_NAME`](`PreToolUse`、matcher `run_command`,
//! 指令是主機服務執行檔的 `antigravity-hook` 子命令，見 `antigravity_hook.rs`);herdr 與使用者的具名 hook 一概不動。
//! agy 的 `hooks.json` 每個頂層鍵是一個具名 hook(實測格式見 `fixtures/antigravity-1.5.25/hooks/README.md`),所以撤掉
//! 自己的只要拿掉那個鍵。安裝前的內容記在 `~/.purrdr/antigravity-hooks/journal.json`(app 的 `HostWriteJournal` 格式，
//! 只存 `installedDigest`);還原時檔案仍是安裝寫入的樣子就換回原本的 bytes，否則只撤掉自己的具名 hook。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{ClaudeUsageFailure, FileState, Journal, json_object, render_settings, single_entry_journal, write_unless_changed};
use crate::connection::error;
use crate::protocol::{AntigravityHooksInstallResult, AntigravityHooksRemoveResult, AntigravityHooksStatusResult, ClientMessage, ErrorCode, ServerMessage};

/// 自己的具名 hook(`hooks.json` 的頂層鍵)。
pub(crate) const OWN_NAME: &str = "purrdr-phone-approval";
/// 指令裡認出自己的片段。
/// 指令裡要有的兩段(Windows 是 `purrdr-host-service.exe antigravity-hook`,中間多一個 `.exe`)。
const OWN_MARKER_PROGRAM: &str = "purrdr-host-service";
const OWN_MARKER_SUBCOMMAND: &str = " antigravity-hook";
/// 只問指令:agy 讀檔、列資料夾等工具不送到手機(hook 在等時 agy 不顯示 TUI 提示，全部都問會卡住每一步)。
const MATCHER: &str = "run_command";
/// 與 Claude 的 `PermissionRequest` hook 一致(`claude_hooks::HOOK_EVENTS`):24 小時;等回答的上限由主機服務先收尾。
const TIMEOUT_SECONDS: u64 = 86_400;
/// 包裝資料夾(相對家目錄):放安裝紀錄。
const FEATURE_DIRECTORY: &str = ".purrdr/antigravity-hooks";
/// 安裝紀錄裡 `hooks.json` 的路徑(相對家目錄)。
const HOOKS_KEY: &str = ".gemini/config/hooks.json";
/// macOS／Linux:agy 以 `sh -c` 執行。執行檔不在(升級中、已移除)就安靜結束、不輸出，agy 照自己的規則決定。
#[cfg_attr(windows, allow(dead_code))]
const UNIX_COMMAND: &str = "[ -x ~/.purrdr/host-service/bin/purrdr-host-service ] && ~/.purrdr/host-service/bin/purrdr-host-service antigravity-hook; exit 0";
/// Windows:agy 以 `cmd /c` 執行，寫法同 status line 包裝(`antigravity_usage.rs`,raychiutw/purrdr.host#164)。
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_COMMAND: &str =
    r"cd /d %USERPROFILE%\.purrdr\host-service\bin 2>nul && (if exist purrdr-host-service.exe purrdr-host-service.exe antigravity-hook) || exit /b 0";

/// 同一個行程裡一次只改一次設定。
static SERIAL: Mutex<()> = Mutex::new(());

/// hook 的目前狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityHooksState {
    pub hooks_active: bool,
    pub antigravity_found: bool,
    pub locked_reason: Option<String>,
}

#[derive(Debug)]
pub(crate) enum AntigravityHooksFailure {
    NotFound,
    HooksNotJson,
    WriteFailed(String),
    Internal(String),
}

impl From<ClaudeUsageFailure> for AntigravityHooksFailure {
    fn from(failure: ClaudeUsageFailure) -> Self {
        match failure {
            ClaudeUsageFailure::SettingsNotJson => AntigravityHooksFailure::HooksNotJson,
            ClaudeUsageFailure::WriteFailed(message) => AntigravityHooksFailure::WriteFailed(message),
            ClaudeUsageFailure::InvalidRequest(message) => AntigravityHooksFailure::Internal(message.to_owned()),
            ClaudeUsageFailure::Internal(message) => AntigravityHooksFailure::Internal(message),
        }
    }
}

impl From<std::io::Error> for AntigravityHooksFailure {
    fn from(error: std::io::Error) -> Self {
        AntigravityHooksFailure::WriteFailed(error.to_string())
    }
}

impl AntigravityHooksFailure {
    /// 啟用 Agent 用的分類:`hooks.json` 讀不懂是 `Locked`,其餘 `Failed`。
    pub(crate) fn item_failure(&self) -> crate::agent_setup::ItemFailure {
        use crate::agent_setup::ItemFailure;
        match self {
            AntigravityHooksFailure::NotFound => ItemFailure::failed("antigravity_approval_not_found", "~/.gemini/config does not exist"),
            AntigravityHooksFailure::HooksNotJson => {
                ItemFailure::locked("antigravity_approval_settings_not_json", "Antigravity hooks.json is not a valid JSON object")
            }
            AntigravityHooksFailure::WriteFailed(message) => ItemFailure::failed("antigravity_approval_write_failed", message.clone()),
            AntigravityHooksFailure::Internal(message) => ItemFailure::failed("antigravity_approval_internal_error", message.clone()),
        }
    }
}

/// Antigravity hook 安裝的主機端。
#[derive(Debug, Clone)]
pub(crate) struct AntigravityHooks {
    home: Option<PathBuf>,
}

impl AntigravityHooks {
    pub fn new(home: Option<PathBuf>) -> Self {
        AntigravityHooks { home }
    }

    fn home(&self) -> Result<&Path, AntigravityHooksFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| AntigravityHooksFailure::Internal("the home directory is unknown".to_owned()))
    }

    fn directory(&self) -> Result<PathBuf, AntigravityHooksFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    fn hooks_path(&self) -> Result<PathBuf, AntigravityHooksFailure> {
        Ok(self.home()?.join(HOOKS_KEY))
    }

    fn journal_path(&self) -> Result<PathBuf, AntigravityHooksFailure> {
        Ok(self.directory()?.join("journal.json"))
    }

    /// 寫進 `hooks.json` 的指令(Windows 依家目錄名稱決定寫法)。
    fn command(&self) -> Result<String, AntigravityHooksFailure> {
        if cfg!(windows) {
            crate::antigravity_usage::windows_command(WINDOWS_COMMAND, self.home()?, &crate::install::system::windows_short_path)
                .map_err(AntigravityHooksFailure::WriteFailed)
        } else {
            Ok(UNIX_COMMAND.to_owned())
        }
    }

    fn read_journal(&self) -> Result<Option<Journal>, AntigravityHooksFailure> {
        let unreadable = || AntigravityHooksFailure::WriteFailed("the install journal is unreadable".to_owned());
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

    fn locked_reason(hooks_path: &Path) -> Option<String> {
        fs::metadata(hooks_path)
            .is_ok_and(|metadata| metadata.permissions().readonly())
            .then(|| "hooks.json is read-only".to_owned())
    }

    fn state(&self) -> Result<AntigravityHooksState, AntigravityHooksFailure> {
        self.read_journal()?;
        let hooks_path = self.hooks_path()?;
        let hooks = FileState::read(&hooks_path);
        Ok(AntigravityHooksState {
            hooks_active: hooks.contents().and_then(json_object).is_some_and(|object| own_hook_is_active(&object)),
            antigravity_found: hooks_path.parent().is_some_and(Path::is_dir),
            locked_reason: Self::locked_reason(&hooks_path),
        })
    }

    pub(crate) fn status(&self) -> Result<AntigravityHooksState, AntigravityHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.state()
    }

    /// 安裝;已裝好時什麼都不做，唯讀時不寫入(原因在回傳的狀態)。
    pub(crate) fn install(&self) -> Result<AntigravityHooksState, AntigravityHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let hooks_path = self.hooks_path()?;
        let hooks = FileState::read(&hooks_path);
        let object = match &hooks {
            FileState::Missing => Map::new(),
            FileState::MissingDirectory => return Err(AntigravityHooksFailure::NotFound),
            FileState::File(bytes) => json_object(bytes).ok_or(AntigravityHooksFailure::HooksNotJson)?,
            FileState::Unusable => {
                return Err(AntigravityHooksFailure::WriteFailed(
                    "hooks.json is not a regular file or cannot be read".to_owned(),
                ));
            }
        };
        let journal = self.read_journal()?;
        if Self::locked_reason(&hooks_path).is_some() {
            return self.state();
        }
        match object.get(OWN_NAME) {
            Some(existing) if is_own_hook(existing) => {
                if journal.is_none() {
                    return Err(AntigravityHooksFailure::WriteFailed(
                        "the Purrdr hook exists without an install journal; remove it first".to_owned(),
                    ));
                }
                if own_hook_is_active(&object) {
                    return self.state();
                }
            }
            Some(_) => {
                return Err(AntigravityHooksFailure::WriteFailed(format!(
                    "hooks.json already has a hook named {OWN_NAME} that is not Purrdr's; not changed"
                )));
            }
            None => {}
        }
        let mut base_object = object.clone();
        base_object.remove(OWN_NAME);
        let mut installed_object = object;
        installed_object.insert(OWN_NAME.to_owned(), own_hook(&self.command()?));
        let installed = render_settings(&installed_object);

        let directory = self.directory()?;
        // 已有安裝紀錄(使用者停用後重裝):以當下的檔案去掉自己的 hook 當「最初的樣子」。
        // 內容沒變(語意相同)就沿用記下的原始 bytes,還原得回一模一樣;使用者在這之間新增或改過別的 hook,
        // 就改記現在的樣子,否則移除時整檔寫回舊內容,會把使用者新加的 hook 蓋掉(#207)。
        let original = match &journal {
            Some(journal) => {
                let recorded = journal
                    .entries
                    .iter()
                    .find(|entry| entry.path == HOOKS_KEY)
                    .and_then(|entry| entry.original.clone());
                match recorded {
                    Some(bytes) if json_object(&bytes).as_ref() == Some(&base_object) => Some(bytes),
                    None if base_object.is_empty() => None,
                    _ => Some(render_settings(&base_object)),
                }
            }
            None => hooks.contents().map(<[u8]>::to_vec),
        };
        if journal.is_none() {
            let _ = fs::remove_dir_all(&directory);
        }
        fs::create_dir_all(&directory)?;
        let written = write_atomically(
            &self.journal_path()?,
            single_entry_journal(HOOKS_KEY, original.as_deref(), &installed, &[]).as_bytes(),
        )
        .map_err(AntigravityHooksFailure::from)
        .and_then(|()| write_unless_changed(&hooks_path, &hooks, &installed).map_err(AntigravityHooksFailure::from));
        if let Err(failure) = written {
            if journal.is_none() {
                let _ = fs::remove_dir_all(&directory);
            }
            return Err(failure);
        }
        self.state()
    }

    /// 還原:有安裝紀錄就照紀錄，沒有就什麼都不做;最後移除 `~/.purrdr/antigravity-hooks/`。
    pub(crate) fn restore(&self) -> Result<(), AntigravityHooksFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(journal) = self.read_journal()? else {
            return Ok(());
        };
        let path = self.hooks_path()?;
        let state = FileState::read(&path);
        match &state {
            FileState::Unusable => {
                return Err(AntigravityHooksFailure::WriteFailed(
                    "hooks.json is not a regular file or cannot be read".to_owned(),
                ));
            }
            FileState::Missing | FileState::MissingDirectory => {}
            FileState::File(current) => {
                let entry = journal
                    .entries
                    .iter()
                    .find(|entry| entry.path == HOOKS_KEY)
                    .filter(|_| journal.entries.len() == 1)
                    .ok_or_else(|| AntigravityHooksFailure::WriteFailed("the install journal does not describe Antigravity's hooks.json".to_owned()))?;
                if entry.matches_installed(current) {
                    match &entry.original {
                        Some(original) => write_unless_changed(&path, &state, original)?,
                        None => {
                            if FileState::read(&path) != state {
                                return Err(AntigravityHooksFailure::WriteFailed("hooks.json changed since it was read".to_owned()));
                            }
                            fs::remove_file(&path)?;
                        }
                    }
                } else if let Some(merged) = remove_own_hook_from(current)? {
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

    /// 處理 `antigravity_hooks.*`。
    pub(crate) async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::AntigravityHooksStatus(request) => match self.status() {
                Ok(state) => ServerMessage::AntigravityHooksStatusResult(AntigravityHooksStatusResult {
                    request_id: request.request_id,
                    hooks_active: state.hooks_active,
                    antigravity_found: state.antigravity_found,
                    locked_reason: state.locked_reason,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AntigravityHooksInstall(request) => match self.install() {
                Ok(state) => ServerMessage::AntigravityHooksInstallResult(AntigravityHooksInstallResult {
                    request_id: request.request_id,
                    hooks_active: state.hooks_active,
                    antigravity_found: state.antigravity_found,
                    locked_reason: state.locked_reason,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AntigravityHooksRemove(request) => match self.restore().and_then(|()| self.status()) {
                Ok(state) => ServerMessage::AntigravityHooksRemoveResult(AntigravityHooksRemoveResult {
                    request_id: request.request_id,
                    hooks_active: state.hooks_active,
                    antigravity_found: state.antigravity_found,
                    locked_reason: state.locked_reason,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not an Antigravity hooks request"),
        }
    }
}

fn failure_reply(request_id: String, failure: AntigravityHooksFailure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        AntigravityHooksFailure::NotFound => error(request_id, ErrorCode::AntigravityNotFound, "~/.gemini/config does not exist"),
        AntigravityHooksFailure::HooksNotJson => error(
            request_id,
            ErrorCode::AntigravitySettingsNotJson,
            "Antigravity hooks.json is not a valid JSON object",
        ),
        AntigravityHooksFailure::WriteFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        AntigravityHooksFailure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

// MARK: - 具名 hook

fn own_hook(command: &str) -> Value {
    json!({"PreToolUse": [{"matcher": MATCHER, "hooks": [{"type": "command", "command": command, "timeout": TIMEOUT_SECONDS}]}]})
}

/// 這個具名 hook 的指令是 Purrdr 的(任何事件、任何群組有一個就算)。
fn is_own_hook(hook: &Value) -> bool {
    hook.as_object().into_iter().flatten().any(|(_, groups)| {
        groups.as_array().into_iter().flatten().any(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|handler| handler.get("command").and_then(Value::as_str).is_some_and(is_own_command))
        })
    })
}

fn is_own_command(command: &str) -> bool {
    command.contains(OWN_MARKER_PROGRAM) && command.contains(OWN_MARKER_SUBCOMMAND)
}

/// 自己的具名 hook 在，而且沒被 `enabled: false` 停用。
fn own_hook_is_active(object: &Map<String, Value>) -> bool {
    object
        .get(OWN_NAME)
        .is_some_and(|hook| is_own_hook(hook) && hook.get("enabled").and_then(Value::as_bool) != Some(false))
}

/// 撤掉自己的具名 hook(同名但不是自己的不動);沒有自己的時 `None`。
fn remove_own_hook_from(current: &[u8]) -> Result<Option<Vec<u8>>, AntigravityHooksFailure> {
    let mut object = json_object(current).ok_or(AntigravityHooksFailure::HooksNotJson)?;
    if !object.get(OWN_NAME).is_some_and(is_own_hook) {
        return Ok(None);
    }
    object.remove(OWN_NAME);
    Ok(Some(render_settings(&object)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows 的指令是 `purrdr-host-service.exe antigravity-hook`:Purrdr 要認得自己寫的那一行(否則重裝被當成別人的 hook、狀態永遠是未啟用)。
    #[test]
    fn both_platform_commands_are_recognised_as_purrdrs_own() {
        for command in [UNIX_COMMAND, WINDOWS_COMMAND] {
            assert!(is_own_hook(&own_hook(command)), "{command}");
        }
    }

    #[test]
    fn a_users_own_hook_is_not_taken_for_purrdrs() {
        for command in [
            "./mine.sh",
            "echo antigravity-hook",
            "other-tool antigravity-hook",
            "purrdr-host-service status",
        ] {
            assert!(!is_own_hook(&own_hook(command)), "{command}");
        }
    }

    #[test]
    fn item_failures_are_classified_in_one_place() {
        use crate::agent_setup::ItemFailure::{Failed, Locked};
        let table = [
            (AntigravityHooksFailure::NotFound, ("failed", "antigravity_approval_not_found")),
            (AntigravityHooksFailure::HooksNotJson, ("locked", "antigravity_approval_settings_not_json")),
            (
                AntigravityHooksFailure::WriteFailed("x".into()),
                ("failed", "antigravity_approval_write_failed"),
            ),
            (AntigravityHooksFailure::Internal("x".into()), ("failed", "antigravity_approval_internal_error")),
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

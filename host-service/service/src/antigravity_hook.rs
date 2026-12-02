//! Antigravity 的 hook(raychiutw/purrdr.host#130,ADR-0020)。
//!
//! 只通知、不攔截:agy 的 hook 出錯、逾時、執行檔不見、回 `{}` 都會擋掉工具(fail-closed,#126),
//! 所以 hook 不輸出任何東西、結束碼一律 0,外層指令先檢查執行檔。
//! 「在等核准」不開放(`PreToolUse` 在權限判斷之前觸發，分不出等核准與長指令),等核准以 herdr 狀態為準;
//! 只有工具名明確的 `ask_question` 留下等待標記，作答後清掉。

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{FileState, is_valid_session_id, json_object, render_settings, write_unless_changed};

/// hook 項目在 `hooks.json` 裡的名稱。
const HOOK_NAME: &str = "purrdr";
/// 全域 hook 設定(相對家目錄);`~/.gemini/antigravity-cli/settings.json` 不會載入 hook。
const HOOKS_KEY: &str = ".gemini/config/hooks.json";
/// 安裝紀錄與等待標記的資料夾(相對家目錄)。
const FEATURE_DIRECTORY: &str = ".purrdr/antigravity-hook";
/// agy 等 hook 的秒數上限;處理只有一次小檔寫入。
const TIMEOUT_SECONDS: u64 = 5;
/// 會停下來等人作答、工具名明確的工具。
const QUESTION_TOOL: &str = "ask_question";

/// 寫進 `hooks.json` 的指令:執行檔存在才執行，任何輸出與失敗都吞掉，結束碼固定 0(`~` 由 shell 展開)。
pub const HOOK_COMMAND: &str =
    "[ -x ~/.purrdr/host-service/bin/purrdr-host-service ] && ~/.purrdr/host-service/bin/purrdr-host-service antigravity-hook >/dev/null 2>&1; exit 0";

/// 同一個行程裡一次只改一次設定。
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub enum AntigravityHookFailure {
    NotFound,
    Unsupported,
    HooksNotJson,
    WriteFailed(String),
}

impl From<std::io::Error> for AntigravityHookFailure {
    fn from(error: std::io::Error) -> Self {
        AntigravityHookFailure::WriteFailed(error.to_string())
    }
}

impl From<crate::claude_usage::ClaudeUsageFailure> for AntigravityHookFailure {
    fn from(failure: crate::claude_usage::ClaudeUsageFailure) -> Self {
        AntigravityHookFailure::WriteFailed(format!("{failure:?}"))
    }
}

/// 安裝時建了哪些東西，還原時才知道能刪什麼。
#[derive(Debug, Default, Clone, Copy)]
struct Created {
    file: bool,
    directory: bool,
}

/// Antigravity hook 的安裝與還原。
#[derive(Debug, Clone)]
pub struct AntigravityHook {
    home: Option<PathBuf>,
}

impl AntigravityHook {
    pub fn new(home: Option<PathBuf>) -> Self {
        AntigravityHook { home }
    }

    fn home(&self) -> Result<&Path, AntigravityHookFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| AntigravityHookFailure::WriteFailed("the home directory is unknown".to_owned()))
    }

    fn hooks_path(&self) -> Result<PathBuf, AntigravityHookFailure> {
        Ok(self.home()?.join(HOOKS_KEY))
    }

    fn state_path(&self) -> Result<PathBuf, AntigravityHookFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY).join("created.json"))
    }

    fn read_created(&self) -> Result<Option<Created>, AntigravityHookFailure> {
        let Ok(bytes) = fs::read(self.state_path()?) else { return Ok(None) };
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| AntigravityHookFailure::WriteFailed("the install record is unreadable".to_owned()))?;
        Ok(Some(Created {
            file: value["createdFile"].as_bool().unwrap_or(false),
            directory: value["createdDirectory"].as_bool().unwrap_or(false),
        }))
    }

    /// 設定檔裡有我們的項目。
    pub fn is_installed(&self) -> bool {
        let Ok(path) = self.hooks_path() else { return false };
        FileState::read(&path)
            .contents()
            .and_then(json_object)
            .is_some_and(|hooks| hooks.contains_key(HOOK_NAME))
    }

    /// 加入 hook 項目;已裝好時只更新自己的項目，不動其他 hook。Windows 尚未實測 agy 如何執行指令，不開放。
    pub fn install(&self) -> Result<(), AntigravityHookFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if cfg!(windows) {
            return Err(AntigravityHookFailure::Unsupported);
        }
        let home = self.home()?;
        if !home.join(".gemini").is_dir() {
            return Err(AntigravityHookFailure::NotFound);
        }
        let path = self.hooks_path()?;
        let current = FileState::read(&path);
        let (mut hooks, created_now) = match &current {
            FileState::File(bytes) => (json_object(bytes).ok_or(AntigravityHookFailure::HooksNotJson)?, Created::default()),
            FileState::Missing => (Map::new(), Created { file: true, directory: false }),
            FileState::MissingDirectory => (Map::new(), Created { file: true, directory: true }),
            FileState::Unusable => {
                return Err(AntigravityHookFailure::WriteFailed(
                    "hooks.json is not a regular file or cannot be read".to_owned(),
                ));
            }
        };
        hooks.insert(HOOK_NAME.to_owned(), hook_entry());
        // 重裝時沿用第一次安裝記下的「誰建的」。
        let previous = self.read_created()?;
        let created = previous.unwrap_or(created_now);
        let state_path = self.state_path()?;
        if previous.is_none() {
            write_atomically(
                &state_path,
                json!({"createdFile": created.file, "createdDirectory": created.directory})
                    .to_string()
                    .as_bytes(),
            )?;
        }
        let written = match &current {
            FileState::File(_) => write_unless_changed(&path, &current, &render_settings(&hooks)).map_err(AntigravityHookFailure::from),
            _ => write_atomically(&path, &render_settings(&hooks)).map_err(AntigravityHookFailure::from),
        };
        if written.is_err() && previous.is_none() {
            let _ = fs::remove_dir_all(home.join(FEATURE_DIRECTORY));
        }
        written
    }

    /// 只移除自己的項目;安裝時建的檔案與資料夾在空了之後一併刪掉。沒裝過時什麼都不做。
    pub fn restore(&self) -> Result<(), AntigravityHookFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let created = self.read_created()?.unwrap_or_default();
        let path = self.hooks_path()?;
        let current = FileState::read(&path);
        if let FileState::File(bytes) = &current {
            let mut hooks = json_object(bytes).ok_or(AntigravityHookFailure::HooksNotJson)?;
            if hooks.remove(HOOK_NAME).is_some() {
                if hooks.is_empty() && created.file {
                    fs::remove_file(&path)?;
                    if created.directory
                        && let Some(directory) = path.parent()
                    {
                        let _ = fs::remove_dir(directory);
                    }
                } else {
                    write_unless_changed(&path, &current, &render_settings(&hooks))?;
                }
            }
        }
        match fs::remove_dir_all(self.home()?.join(FEATURE_DIRECTORY)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn hook_entry() -> Value {
    let tool_hook = json!([{"matcher": "", "hooks": [{"type": "command", "command": HOOK_COMMAND, "timeout": TIMEOUT_SECONDS}]}]);
    json!({"PreToolUse": tool_hook, "PostToolUse": tool_hook})
}

// MARK: - hook 指令

/// 以這個程序的家目錄執行:讀 stdin 的事件、記下等待標記,不輸出任何東西、結束碼一律 0。
pub fn run_from_process() -> ExitCode {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let mut input = Vec::new();
    // 只收合理大小的事件(標記只看前幾個欄位)。
    let _ = std::io::stdin().take(1024 * 1024).read_to_end(&mut input);
    if let Some(home) = std::env::var_os(variable).filter(|home| !home.is_empty()).map(PathBuf::from) {
        record_event(&home, &input);
    }
    ExitCode::SUCCESS
}

/// `ask_question` 開始時留下標記，結束(`PostToolUse`)時清掉;其他事件與任何錯誤都略過。
fn record_event(home: &Path, input: &[u8]) {
    let Ok(event) = serde_json::from_slice::<Value>(input) else { return };
    let Some(conversation_id) = event["conversationId"].as_str().filter(|id| is_valid_session_id(id)) else {
        return;
    };
    if event["toolCall"]["name"].as_str() != Some(QUESTION_TOOL) {
        return;
    }
    let marker = home.join(FEATURE_DIRECTORY).join("waiting").join(format!("{conversation_id}.json"));
    match event["hookEventName"].as_str() {
        Some("PreToolUse") => {
            let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
            let record = json!({"conversationId": conversation_id, "toolName": QUESTION_TOOL, "at": at});
            let _ = write_atomically(&marker, record.to_string().as_bytes());
        }
        Some("PostToolUse") => {
            let _ = fs::remove_file(&marker);
        }
        _ => {}
    }
}

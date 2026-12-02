//! herdr 主題與主題參考檔(raychiutw/purrdr.host#155、ADR-0019)。
//!
//! - `herdr_theme.read`:只讀 herdr 的 config.toml 的 `[theme]`(絕不改設定)，回內容與版本指紋。
//! - `theme_reference.*`:`~/.purrdr/theme/README.md`(說明 Purrdr 用了主題的哪些 token);安裝紀錄在同資料夾的
//!   `journal.json`(app 的 `HostWriteJournal` 格式，沒有改使用者檔案所以 `entries` 是空的)，移除就是刪整個資料夾。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::json;

use crate::atomic_file::write_atomically;
use crate::connection::error;
use crate::host_files::version_of;
use crate::protocol::{
    ClientMessage, ErrorCode, HerdrThemeRead, HerdrThemeReadResult, HerdrThemeState, ServerMessage, ThemeReferenceInstallResult, ThemeReferenceRemoveResult,
    ThemeReferenceStatusResult,
};
use crate::transcript::TranscriptEnvironment;

/// 包裝資料夾(相對家目錄):放參考檔與安裝紀錄。
const FEATURE_DIRECTORY: &str = ".purrdr/theme";
const REFERENCE_FILE: &str = "README.md";
const JOURNAL_FILE: &str = "journal.json";
/// 主題設定不會大;超過就不讀(當作壞掉)。
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// 同一個行程裡一次只改一次參考檔。
static SERIAL: Mutex<()> = Mutex::new(());

/// 主題參考檔(英文，給主機上的人與 agent 看;內容與 app 以 SSH 寫入的相同)。
const REFERENCE: &str = r##"# Purrdr host theme

Purrdr (the iPhone and iPad app for herdr) colors its chat and terminal with this
host's herdr theme. This file was added by Purrdr when you turned on "Use Host Theme";
turning it off in Purrdr removes this folder. Purrdr never changes config.toml.

## Where the colors come from

Purrdr reads `[theme]` in ~/.config/herdr/config.toml (on Windows,
%APPDATA%\herdr\config.toml), the same file herdr uses:

```toml
[theme]
name = "catppuccin"          # built-in theme
auto_switch = true           # optional: light_name / dark_name follow iOS appearance
light_name = "catppuccin-latte"

[theme.custom]
accent = "#cba6f7"           # app tint, links, your message bubbles, terminal cursor
panel_bg = "#1e1e2e"         # terminal background
text = "#cdd6f4"             # terminal text
red = "#f38ba8"              # terminal ANSI colors: red, green, yellow, blue,
                             # mauve (magenta), teal (cyan), subtext0 (white)

[theme.custom.light]         # used only with auto_switch = true
[theme.custom.dark]
```

Colors may be #rgb, #rrggbb, rgb(r, g, b), or a basic color name.

## Contrast

Every text color must reach a 4.5:1 contrast ratio against what it sits on;
otherwise Purrdr drops it and uses the system color instead:

- accent as text: against #F2F2F7 (light) and #1C1C1E (dark)
- accent as a fill: white text on it
- terminal text and ANSI colors: against panel_bg
"##;

#[derive(Debug)]
pub(crate) enum ThemeReferenceFailure {
    WriteFailed(String),
    Internal(String),
}

impl From<std::io::Error> for ThemeReferenceFailure {
    fn from(error: std::io::Error) -> Self {
        ThemeReferenceFailure::WriteFailed(error.to_string())
    }
}

/// 讀 herdr 設定檔的結果(還沒組成訊息)。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ThemeReading {
    pub state: HerdrThemeState,
    pub version: Option<String>,
    pub toml: Option<String>,
}

/// 讀 `config_file` 的 `[theme]`:壞掉或不存在都是結果，不是錯誤。
pub(crate) fn read_theme(config_file: Option<&Path>) -> ThemeReading {
    let reading = |state, version: Option<String>, toml| ThemeReading { state, version, toml };
    let Some(config_file) = config_file else {
        return reading(HerdrThemeState::Missing, None, None);
    };
    match fs::metadata(config_file) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_CONFIG_BYTES => {}
        Ok(_) => return reading(HerdrThemeState::Invalid, None, None),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return reading(HerdrThemeState::Missing, None, None);
        }
        Err(_) => return reading(HerdrThemeState::Invalid, None, None),
    }
    let Ok(bytes) = fs::read(config_file) else {
        return reading(HerdrThemeState::Invalid, None, None);
    };
    let version = Some(version_of(&bytes));
    let Some(table) = std::str::from_utf8(&bytes).ok().and_then(|text| text.parse::<toml::Table>().ok()) else {
        return reading(HerdrThemeState::Invalid, version, None);
    };
    match table.get("theme") {
        Some(theme @ toml::Value::Table(_)) => {
            let mut only_theme = toml::Table::new();
            only_theme.insert("theme".to_owned(), theme.clone());
            match toml::to_string(&only_theme) {
                Ok(text) => reading(HerdrThemeState::Theme, version, Some(text)),
                Err(_) => reading(HerdrThemeState::Invalid, version, None),
            }
        }
        _ => reading(HerdrThemeState::NoTheme, version, None),
    }
}

/// 處理 `herdr_theme.read`。
pub(crate) fn handle_read(environment: &TranscriptEnvironment, request: HerdrThemeRead) -> ServerMessage {
    let reading = read_theme(environment.herdr_config_file.as_deref());
    let unchanged = reading.version.is_some() && reading.version == request.known_version;
    let toml = if unchanged { None } else { reading.toml };
    ServerMessage::HerdrThemeReadResult(HerdrThemeReadResult {
        request_id: request.request_id,
        state: reading.state,
        unchanged,
        version: reading.version,
        toml,
    })
}

/// 主題參考檔的主機端。
#[derive(Debug, Clone)]
pub(crate) struct ThemeReference {
    home: Option<PathBuf>,
}

impl ThemeReference {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        ThemeReference {
            home: environment.home.clone(),
        }
    }

    /// 只知道家目錄時(解除安裝主機服務)。
    pub fn for_home(home: PathBuf) -> Self {
        ThemeReference { home: Some(home) }
    }

    fn directory(&self) -> Result<PathBuf, ThemeReferenceFailure> {
        self.home
            .as_ref()
            .map(|home| home.join(FEATURE_DIRECTORY))
            .ok_or_else(|| ThemeReferenceFailure::Internal("the home directory is unknown".to_owned()))
    }

    /// 安裝紀錄存在卻讀不懂時回失敗;不存在不算。
    fn check_journal(&self) -> Result<(), ThemeReferenceFailure> {
        match fs::read(self.directory()?.join(JOURNAL_FILE)) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .filter(|journal| journal.get("version").is_some() && journal.get("entries").is_some_and(serde_json::Value::is_array))
                .map(|_| ())
                .ok_or_else(|| ThemeReferenceFailure::WriteFailed("the install journal is unreadable".to_owned())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err(ThemeReferenceFailure::WriteFailed("the install journal is unreadable".to_owned())),
        }
    }

    /// 參考檔在(使用者可能改過內容，仍算已安裝)。
    pub fn status(&self) -> Result<bool, ThemeReferenceFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.check_journal()?;
        Ok(fs::read(self.directory()?.join(REFERENCE_FILE)).is_ok())
    }

    /// 寫參考檔與安裝紀錄;已裝好時結果相同。
    pub fn install(&self) -> Result<bool, ThemeReferenceFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.check_journal()?;
        let directory = self.directory()?;
        let existed = directory.exists();
        let journal = json!({"version": 1, "entries": [], "createdDirectories": []});
        let written = write_atomically(&directory.join(REFERENCE_FILE), REFERENCE.as_bytes())
            .and_then(|()| write_atomically(&directory.join(JOURNAL_FILE), journal.to_string().as_bytes()));
        if let Err(failure) = written {
            if !existed {
                let _ = fs::remove_dir_all(&directory);
            }
            return Err(failure.into());
        }
        Ok(true)
    }

    /// 移除整個 `~/.purrdr/theme/`;不存在就什麼都不做。
    pub fn restore(&self) -> Result<(), ThemeReferenceFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match fs::remove_dir_all(self.directory()?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// 處理 `theme_reference.*`。
    pub(crate) fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::ThemeReferenceStatus(request) => reply(request.request_id, self.status(), |request_id, installed| {
                ServerMessage::ThemeReferenceStatusResult(ThemeReferenceStatusResult { request_id, installed })
            }),
            ClientMessage::ThemeReferenceInstall(request) => reply(request.request_id, self.install().and_then(|_| self.status()), |request_id, installed| {
                ServerMessage::ThemeReferenceInstallResult(ThemeReferenceInstallResult { request_id, installed })
            }),
            ClientMessage::ThemeReferenceRemove(request) => reply(request.request_id, self.restore().and_then(|()| self.status()), |request_id, installed| {
                ServerMessage::ThemeReferenceRemoveResult(ThemeReferenceRemoveResult { request_id, installed })
            }),
            _ => error(None, ErrorCode::InternalError, "not a theme reference request"),
        }
    }
}

fn reply(request_id: String, outcome: Result<bool, ThemeReferenceFailure>, build: impl FnOnce(String, bool) -> ServerMessage) -> ServerMessage {
    match outcome {
        Ok(installed) => build(request_id, installed),
        Err(ThemeReferenceFailure::WriteFailed(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
        Err(ThemeReferenceFailure::Internal(message)) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

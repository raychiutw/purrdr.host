//! Codex 啟動器(raychiutw/purrdr.host#147、ADR-0023):`codex_launcher.status`／`install`／`remove`。
//!
//! Codex 的共用 app server 不在 herdr 的 pane 裡啟動，會失去 pane 身分。啟動器放在 `~/.local/bin/codex`,
//! 在 herdr pane 裡執行時把 pane 身分交給 PATH 上真正的 codex。檔案與安裝紀錄(`~/.purrdr/codex-launcher/journal.json`)
//! 與 app 的 `CodexLauncherHost`(purrdr.ios)相同，app 經 SSH 先前裝的由主機服務接手;不覆蓋使用者自己的 codex。

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{FileState, Journal};
use crate::connection::error;
use crate::protocol::{ClientMessage, CodexLauncherInstallResult, CodexLauncherRemoveResult, CodexLauncherStatusResult, ErrorCode, ServerMessage};
use crate::transcript::TranscriptEnvironment;

/// 啟動器的位置(相對家目錄)，也是安裝紀錄裡的路徑。
const LAUNCHER_KEY: &str = ".local/bin/codex";
/// 安裝時視需要建立的上層資料夾(由淺到深)。
const PARENT_DIRECTORIES: [&str; 2] = [".local", ".local/bin"];
/// 功能資料夾(相對家目錄):放安裝紀錄。
const FEATURE_DIRECTORY: &str = ".purrdr/codex-launcher";
const JOURNAL_FILE: &str = "journal.json";

/// 同一個行程裡一次只改一次啟動器。
static SERIAL: Mutex<()> = Mutex::new(());

/// 啟動器。找 PATH 上「不是自己」的 codex(跳過 `~/.local/bin` 與指向同一檔案的路徑),找不到就 exit 127;
/// 重複的 `--no-daemon`(app 與 herdr 建議的 alias 同時帶)只留一個。
const LAUNCHER_SCRIPT: &str = r##"#!/bin/sh
# Purrdr 的 Codex 啟動器：由 Purrdr 安裝，在 Purrdr 移除「Codex 啟動器」就會還原。
# 在 herdr 的 pane 裡執行時，把 pane 身分交給 Codex(共用 app server 才能回報 session),其餘參數原樣傳下去。
self_dir="$HOME/.local/bin"
real=
old_ifs=$IFS
IFS=:
set -f
for d in $PATH; do
  case $d in
    ''|"$self_dir"|"$self_dir/") continue ;;
  esac
  if [ -f "$d/codex" ] && [ -x "$d/codex" ] && ! [ "$d/codex" -ef "$self_dir/codex" ]; then
    real="$d/codex"
    break
  fi
done
set +f
IFS=$old_ifs
if [ -z "$real" ]; then
  echo "codex: Purrdr's Codex launcher couldn't find Codex on PATH." >&2
  exit 127
fi
toml() {
  printf '%s' "$1" | sed -e 's/[\\"]/\\&/g'
}
remaining=$#
seen_no_daemon=
while [ "$remaining" -gt 0 ]; do
  argument=$1
  shift
  remaining=$((remaining - 1))
  if [ "$argument" = "--" ]; then
    set -- "$@" "--"
    while [ "$remaining" -gt 0 ]; do
      set -- "$@" "$1"
      shift
      remaining=$((remaining - 1))
    done
    break
  fi
  if [ "$argument" = "--no-daemon" ]; then
    [ -n "$seen_no_daemon" ] && continue
    seen_no_daemon=1
  fi
  set -- "$@" "$argument"
done
if [ -n "${HERDR_PANE_ID:-}" ]; then
  if [ -n "${HERDR_SOCKET_PATH:-}" ]; then
    set -- -c "shell_environment_policy.set.HERDR_SOCKET_PATH=\"$(toml "$HERDR_SOCKET_PATH")\"" "$@"
  fi
  set -- -c "shell_environment_policy.set.HERDR_PANE_ID=\"$(toml "$HERDR_PANE_ID")\"" "$@"
  if [ -n "${HERDR_ENV:-}" ]; then
    set -- -c "shell_environment_policy.set.HERDR_ENV=\"$(toml "$HERDR_ENV")\"" "$@"
  fi
fi
exec "$real" "$@"
"##;

/// Windows 的 pane 預設是 PowerShell，PATH 上的 codex 是 `.cmd`／`.exe`，POSIX sh 啟動器不會被找到，先不開放。
fn platform_supported() -> bool {
    !cfg!(windows)
}

#[derive(Debug)]
pub(crate) enum CodexLauncherFailure {
    /// `~/.local/bin/codex` 是使用者自己的檔案(或不是一般檔案)，不覆蓋。
    Exists,
    Unsupported,
    WriteFailed(String),
    Internal(String),
}

impl From<std::io::Error> for CodexLauncherFailure {
    fn from(error: std::io::Error) -> Self {
        CodexLauncherFailure::WriteFailed(error.to_string())
    }
}

/// 啟動器目前的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CodexLauncherState {
    pub installed: bool,
    pub supported: bool,
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 主機端的狀態(安裝紀錄與啟動器檔案)。
struct Inspection {
    journal: Option<Journal>,
    launcher: FileState,
}

impl Inspection {
    /// 啟動器是 Purrdr 裝的:有安裝紀錄，檔案內容也還是安裝寫入的。
    fn owned(&self) -> bool {
        match (&self.journal, &self.launcher) {
            (Some(journal), FileState::File(current)) => journal
                .entries
                .iter()
                .find(|entry| entry.path == LAUNCHER_KEY)
                .is_some_and(|entry| entry.matches_installed(current)),
            _ => false,
        }
    }
}

/// Codex 啟動器的主機端。
#[derive(Debug, Clone)]
pub(crate) struct CodexLauncher {
    home: Option<PathBuf>,
}

impl CodexLauncher {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        CodexLauncher {
            home: environment.home.clone(),
        }
    }

    /// 只知道家目錄時(解除安裝主機服務)。
    pub fn for_home(home: PathBuf) -> Self {
        CodexLauncher { home: Some(home) }
    }

    fn home(&self) -> Result<&Path, CodexLauncherFailure> {
        self.home
            .as_deref()
            .ok_or_else(|| CodexLauncherFailure::Internal("the home directory is unknown".to_owned()))
    }

    fn directory(&self) -> Result<PathBuf, CodexLauncherFailure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    fn launcher_path(&self) -> Result<PathBuf, CodexLauncherFailure> {
        Ok(self.home()?.join(LAUNCHER_KEY))
    }

    fn journal_path(&self) -> Result<PathBuf, CodexLauncherFailure> {
        Ok(self.directory()?.join(JOURNAL_FILE))
    }

    fn read_journal(&self) -> Result<Option<Journal>, CodexLauncherFailure> {
        let unreadable = || CodexLauncherFailure::WriteFailed("the install journal is unreadable".to_owned());
        match FileState::read(&self.journal_path()?) {
            FileState::File(bytes) => serde_json::from_slice::<Journal>(&bytes)
                .ok()
                .filter(|journal| {
                    journal
                        .entries
                        .iter()
                        .all(|entry| entry.path == LAUNCHER_KEY && (entry.installed.is_some() || entry.installed_digest.is_some()))
                })
                .map(Some)
                .ok_or_else(unreadable),
            FileState::Unusable => Err(unreadable()),
            FileState::Missing | FileState::MissingDirectory => Ok(None),
        }
    }

    fn inspect(&self) -> Result<Inspection, CodexLauncherFailure> {
        Ok(Inspection {
            journal: self.read_journal()?,
            launcher: FileState::read(&self.launcher_path()?),
        })
    }

    fn state(&self) -> Result<CodexLauncherState, CodexLauncherFailure> {
        Ok(CodexLauncherState {
            installed: self.inspect()?.owned(),
            supported: platform_supported(),
        })
    }

    pub(crate) fn status(&self) -> Result<CodexLauncherState, CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.state()
    }

    /// 安裝啟動器;自己裝過(含 app 先前裝的)就更新內容並沿用安裝紀錄，別人的檔案不動。
    pub(crate) fn install(&self) -> Result<CodexLauncherState, CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !platform_supported() {
            return Err(CodexLauncherFailure::Unsupported);
        }
        let inspection = self.inspect()?;
        let owned = inspection.owned();
        match &inspection.launcher {
            FileState::Missing | FileState::MissingDirectory => {}
            FileState::File(_) if owned => {}
            FileState::File(_) | FileState::Unusable => return Err(CodexLauncherFailure::Exists),
        }
        let contents = LAUNCHER_SCRIPT.as_bytes();
        if owned && inspection.launcher.contents() == Some(contents) && self.journal_matches(&inspection, contents) {
            return self.state();
        }
        let mut created: Vec<String> = inspection
            .journal
            .as_ref()
            .and_then(|journal| journal.created_directories.clone())
            .unwrap_or_default();
        for directory in PARENT_DIRECTORIES {
            let path = self.home()?.join(directory);
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(CodexLauncherFailure::WriteFailed(format!("{directory} is not a directory"))),
                Err(failure) if failure.kind() == ErrorKind::NotFound => {
                    if !created.iter().any(|name| name == directory) {
                        created.push(directory.to_owned());
                    }
                }
                Err(failure) => return Err(failure.into()),
            }
        }
        let original = inspection
            .journal
            .as_ref()
            .and_then(|journal| journal.entries.iter().find(|entry| entry.path == LAUNCHER_KEY))
            .and_then(|entry| entry.original.as_deref());
        let existed = self.directory()?.exists();
        let written = self.write_journal(original, contents, &created).and_then(|()| self.write_launcher(contents));
        if let Err(failure) = written {
            if !existed {
                let _ = fs::remove_dir_all(self.directory()?);
            }
            return Err(failure);
        }
        self.state()
    }

    fn journal_matches(&self, inspection: &Inspection, contents: &[u8]) -> bool {
        inspection
            .journal
            .as_ref()
            .and_then(|journal| journal.entries.iter().find(|entry| entry.path == LAUNCHER_KEY))
            .and_then(|entry| entry.installed_digest.as_deref())
            .is_some_and(|digest| digest.eq_ignore_ascii_case(&hex_digest(contents)))
    }

    /// 寫安裝紀錄(app 的 `HostWriteJournal` 格式，只存 `installedDigest`)。
    fn write_journal(&self, original: Option<&[u8]>, installed: &[u8], created: &[String]) -> Result<(), CodexLauncherFailure> {
        let mut entry = json!({"path": LAUNCHER_KEY, "installedDigest": hex_digest(installed)});
        if let Some(original) = original {
            entry["original"] = Value::String(STANDARD.encode(original));
        }
        let journal = json!({"version": 1, "entries": [entry], "createdDirectories": created});
        Ok(write_atomically(&self.journal_path()?, journal.to_string().as_bytes())?)
    }

    fn write_launcher(&self, contents: &[u8]) -> Result<(), CodexLauncherFailure> {
        let path = self.launcher_path()?;
        write_atomically(&path, contents)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// 還原:啟動器還是安裝寫入的樣子就換回安裝前(原本不存在就刪除);使用者後來換成自己的就保留。
    /// 再移除安裝時建的空資料夾與 `~/.purrdr/codex-launcher/`。沒有安裝紀錄時什麼都不做。
    pub fn restore(&self) -> Result<(), CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let inspection = self.inspect()?;
        let Some(journal) = &inspection.journal else {
            return Ok(());
        };
        let path = self.launcher_path()?;
        match &inspection.launcher {
            FileState::File(current) => {
                if let Some(entry) = journal
                    .entries
                    .iter()
                    .find(|entry| entry.path == LAUNCHER_KEY)
                    .filter(|entry| entry.matches_installed(current))
                {
                    match &entry.original {
                        Some(original) => write_atomically(&path, original)?,
                        None => fs::remove_file(&path)?,
                    }
                }
            }
            FileState::Missing | FileState::MissingDirectory => {}
            FileState::Unusable => {
                return Err(CodexLauncherFailure::WriteFailed(
                    "the launcher is not a regular file or cannot be read".to_owned(),
                ));
            }
        }
        for directory in journal.created_directories.iter().flatten().rev() {
            if let Some(path) = self.relative_path(directory) {
                let _ = fs::remove_dir(path);
            }
        }
        match fs::remove_dir_all(self.directory()?) {
            Ok(()) => Ok(()),
            Err(failure) if failure.kind() == ErrorKind::NotFound => Ok(()),
            Err(failure) => Err(failure.into()),
        }
    }

    /// 安裝紀錄裡的資料夾只接受家目錄底下的相對路徑。
    fn relative_path(&self, text: &str) -> Option<PathBuf> {
        let path = Path::new(text);
        let safe = !text.is_empty() && path.components().all(|component| matches!(component, Component::Normal(_)));
        safe.then(|| self.home.as_ref().map(|home| home.join(path))).flatten()
    }

    /// 處理 `codex_launcher.*`。
    pub(crate) fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::CodexLauncherStatus(request) => reply(request.request_id, self.status(), |request_id, state| {
                ServerMessage::CodexLauncherStatusResult(CodexLauncherStatusResult {
                    request_id,
                    installed: state.installed,
                    supported: state.supported,
                })
            }),
            ClientMessage::CodexLauncherInstall(request) => reply(request.request_id, self.install(), |request_id, state| {
                ServerMessage::CodexLauncherInstallResult(CodexLauncherInstallResult {
                    request_id,
                    installed: state.installed,
                    supported: state.supported,
                })
            }),
            ClientMessage::CodexLauncherRemove(request) => reply(request.request_id, self.restore().and_then(|()| self.status()), |request_id, state| {
                ServerMessage::CodexLauncherRemoveResult(CodexLauncherRemoveResult {
                    request_id,
                    installed: state.installed,
                    supported: state.supported,
                })
            }),
            _ => error(None, ErrorCode::InternalError, "not a Codex launcher request"),
        }
    }
}

fn reply(
    request_id: String,
    outcome: Result<CodexLauncherState, CodexLauncherFailure>,
    build: impl FnOnce(String, CodexLauncherState) -> ServerMessage,
) -> ServerMessage {
    match outcome {
        Ok(state) => build(request_id, state),
        Err(CodexLauncherFailure::Exists) => error(
            Some(request_id),
            ErrorCode::CodexLauncherExists,
            "~/.local/bin/codex is not a Purrdr launcher, so it was left unchanged",
        ),
        Err(CodexLauncherFailure::Unsupported) => error(
            Some(request_id),
            ErrorCode::CodexLauncherUnsupported,
            "the Codex launcher is not available on this platform yet",
        ),
        Err(CodexLauncherFailure::WriteFailed(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
        Err(CodexLauncherFailure::Internal(message)) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

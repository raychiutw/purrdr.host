//! Codex 啟動器(raychiutw/purrdr.host#147、ADR-0023):`codex_launcher.status`／`install`／`remove`。
//!
//! herdr 靠 SessionStart hook 認 pane,hook 讀的是「跑這個 session 的程序」的環境變數。Codex 連共用 daemon 時,
//! 跑 session 的是 daemon,它繼承的是「最先把它啟動的那個 pane」的環境，其他 pane 的 session 會被報成那個 pane(認錯);
//! 不連 daemon(`--no-daemon`)時跑 session 的就是 TUI 本身,`HERDR_ENV`／`HERDR_PANE_ID`／`HERDR_SOCKET_PATH` 本來就在。
//! 所以啟動器放在 `~/.local/bin/codex`,在 herdr pane 裡預設加 `--no-daemon`(macOS 且標題已設定 `thread-id` 才省略,raychiutw/purrdr.host#230、ADR-0028),不再用 `-c` 注入環境變數
//! (帶 `-c` 的 codex 本來就不連 daemon,注入是多餘的)。已安裝的舊版啟動器(有安裝紀錄、內容沒被改過)由 install 換成新版。檔案與安裝紀錄(`~/.purrdr/codex-launcher/journal.json`)
//! 與 app 的 `CodexLauncherHost`(purrdr.ios)相同，app 經 SSH 先前裝的由主機服務接手;不覆蓋使用者自己的 codex。
//! Windows 改在 PowerShell profile 加一段 `codex` 函式(`codex_profile.rs`,raychiutw/purrdr.host#165)。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::atomic_file::{write_atomically, write_atomically_with_mode};
use crate::claude_usage::{FileState, Journal, hex_digest, home_relative_path, single_entry_journal};
use crate::codex_profile::{NON_INTERACTIVE_SUBCOMMANDS, ProfileLauncher, known_documents_directory};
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
/// 在 herdr pane 裡(`HERDR_ENV=1` 或有 `HERDR_PANE_ID`)確保命令列有且只有一個 `--no-daemon`(`--` 之後不動),
/// pane 外原樣交給真的 codex。
const LAUNCHER_SCRIPT_TEMPLATE: &str = r##"#!/bin/sh
# Purrdr 的 Codex 啟動器：由 Purrdr 安裝，在 Purrdr 移除「Codex 啟動器」就會還原。
# 在 herdr 的 pane 裡執行時，預設加上 --no-daemon(不連共用 daemon,session 才會算在這個 pane);
# 只有 macOS 且 Codex 的標題已設定含 thread-id 才省略(ADR-0028);其餘參數原樣傳下去。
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
remaining=$#
seen_no_daemon=
# 第一個不是旗標的參數:落在已知的非互動子命令清單(exec、review、mcp、login 等,取自 `codex --help`)就不看標題;
# 其餘(沒給、resume、fork、旗標與旗標的值如 `--model x`、提示文字)都當互動式 TUI。
first_command=
command_seen=
while [ "$remaining" -gt 0 ]; do
  argument=$1
  shift
  remaining=$((remaining - 1))
  if [ -z "$command_seen" ] && [ "$argument" != "--" ]; then
    case $argument in
      -*) ;;
      *) command_seen=1; first_command=$argument ;;
    esac
  fi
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
in_pane=
if [ "${HERDR_ENV:-}" = "1" ] || [ -n "${HERDR_PANE_ID:-}" ]; then
  in_pane=1
fi
# macOS 且 Codex 的標題已設定含 thread-id(ADR-0028)才連共用 daemon;其餘一律 --no-daemon。
# 上次啟動後標題沒出現 thread ID 會留下標記檔,設定或 Codex 比標記新(使用者改了設定、升了版)才再試一次。
# 看標題的期限(秒):PURRDR_CODEX_TITLE_WAIT 不是純數字就用預設 30。獨立成函式,測試可單獨驗證算出的值。
title_wait_seconds() {
  wait_value=${PURRDR_CODEX_TITLE_WAIT:-30}
  case $wait_value in
    ''|*[!0-9]*) wait_value=30 ;;
  esac
  printf '%s' "$wait_value"
}
state_directory="$HOME/.purrdr/codex-launcher"
marker="$state_directory/title-unverified"
share_daemon=
if [ -n "$in_pane" ] && [ "$(uname -s 2>/dev/null)" = "Darwin" ]; then
  config="${CODEX_HOME:-$HOME/.codex}/config.toml"
  if [ -f "$config" ] && awk '
    { line = $0; sub(/[ \t]*#.*$/, "", line) }
    !collecting && line ~ /^[ \t]*\[/ { in_tui = (line ~ /^[ \t]*\[[ \t]*tui[ \t]*\][ \t]*$/); in_table = 1; next }
    !collecting && ((in_tui && line ~ /^[ \t]*terminal_title[ \t]*=/) || (!in_table && line ~ /^[ \t]*tui[ \t]*\.[ \t]*terminal_title[ \t]*=/)) {
      # 只有值以 [ 開頭(陣列)才開始收集;字串等其他型別不算
      value = line; sub(/^[^=]*=[ \t]*/, "", value)
      if (value ~ /^\[/) { collecting = 1; text = "" }
    }
    collecting {
      text = text line
      if (line ~ /\]/) {
        gsub("\047", "\"", text)
        if (text ~ /"thread-id"/) found = 1
        collecting = 0
      }
    }
    END { exit !found }
  ' "$config" 2>/dev/null; then
    share_daemon=1
    if [ -e "$marker" ] && ! [ "$config" -nt "$marker" ] && ! [ "$real" -nt "$marker" ]; then
      share_daemon=
    fi
  fi
fi
if [ -z "$seen_no_daemon" ] && [ -n "$in_pane" ]; then
  if [ -z "$share_daemon" ]; then
    set -- --no-daemon "$@"
  elif case $first_command in
    @NON_INTERACTIVE_SUBCOMMANDS@) true ;;
    *) false ;;
  esac; then
    # 非互動的子命令:不會改 pane 標題,沒有東西可驗證。
    :
  else
    # 連共用 daemon 的前提是標題帶 thread ID:啟動後在背景最多看 PURRDR_CODEX_TITLE_WAIT 秒(預設 30),
    # 標題仍沒有可解析的 thread ID 就寫標記檔,下次啟動回到 --no-daemon。Codex 先結束、pane 不見或找不到 herdr 都不下結論。
    launcher_pid=$$
    wait_seconds=$(title_wait_seconds)
    (
      elapsed=0
      while :; do
        kill -0 "$launcher_pid" 2>/dev/null || exit 0
        output=$(herdr pane get "$HERDR_PANE_ID" 2>/dev/null) || exit 0
        # 輸出看不懂(沒有 terminal_title 欄位)就不下結論;冒號前後可能有空白(pretty-printed JSON)。
        printf '%s' "$output" | grep -Eq '"terminal_title" *: *("|null)' || exit 0
        title=$(printf '%s' "$output" | sed -n 's/.*"terminal_title" *: *"\([^"]*\)".*/\1/p')
        if printf '%s' "$title" | grep -Eq '[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{5}'; then
          rm -f "$marker"
          exit 0
        fi
        [ "$elapsed" -ge "$wait_seconds" ] && break
        sleep 1
        elapsed=$((elapsed + 1))
      done
      mkdir -p "$state_directory" && : > "$marker"
    ) >/dev/null 2>&1 </dev/null &
  fi
fi
exec "$real" "$@"
"##;

/// 啟動器腳本:把非互動子命令清單(與 PowerShell 啟動器共用的單一來源)填進樣板。
fn launcher_script() -> String {
    LAUNCHER_SCRIPT_TEMPLATE.replace("@NON_INTERACTIVE_SUBCOMMANDS@", &NON_INTERACTIVE_SUBCOMMANDS.join("|"))
}

/// 啟動器檔案的寫法(測試用來模擬寫入失敗)。
type LauncherWriter = dyn Fn(&Path, &[u8]) -> Result<(), CodexLauncherFailure>;

/// 啟動器的形式:Unix 是 `~/.local/bin/codex` 的 POSIX sh,Windows 是 PowerShell profile 裡的函式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Posix,
    PowerShell,
}

impl Flavor {
    fn for_platform() -> Flavor {
        if cfg!(windows) { Flavor::PowerShell } else { Flavor::Posix }
    }
}

#[derive(Debug)]
pub(crate) enum CodexLauncherFailure {
    /// 啟動器的位置(`~/.local/bin/codex`、profile 裡的標記區塊)已被不是 Purrdr 裝的東西占用，不覆蓋。
    Exists,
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
    flavor: Flavor,
    /// Windows 的「文件」資料夾(Known Folder);在家目錄底下才採用。
    documents: Option<PathBuf>,
}

impl CodexLauncher {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        CodexLauncher::with_flavor(environment.home.clone(), Flavor::for_platform())
    }

    /// 只知道家目錄時(解除安裝主機服務)。
    pub fn for_home(home: PathBuf) -> Self {
        CodexLauncher::with_flavor(Some(home), Flavor::for_platform())
    }

    fn with_flavor(home: Option<PathBuf>, flavor: Flavor) -> Self {
        let documents = if flavor == Flavor::PowerShell {
            known_documents_directory(home.as_deref())
        } else {
            None
        };
        CodexLauncher { home, flavor, documents }
    }

    /// 測試用:指定形式與「文件」資料夾(不去問系統)。
    #[cfg(test)]
    fn for_test(home: PathBuf, flavor: Flavor, documents: Option<PathBuf>) -> Self {
        CodexLauncher {
            home: Some(home),
            flavor,
            documents,
        }
    }

    fn profile_launcher(&self) -> Result<ProfileLauncher, CodexLauncherFailure> {
        Ok(ProfileLauncher::new(self.home()?.to_owned(), self.documents.clone()))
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
        let installed = match self.flavor {
            Flavor::Posix => self.inspect()?.owned(),
            Flavor::PowerShell => self.profile_launcher()?.installed()?,
        };
        Ok(CodexLauncherState { installed, supported: true })
    }

    pub(crate) fn status(&self) -> Result<CodexLauncherState, CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.state()
    }

    /// 安裝啟動器;自己裝過(含 app 先前裝的)就更新內容並沿用安裝紀錄，別人的檔案不動。
    pub(crate) fn install(&self) -> Result<CodexLauncherState, CodexLauncherFailure> {
        self.install_with(&write_launcher_file)
    }

    /// `install`,啟動器檔案的寫法由呼叫端給(測試用來模擬寫入失敗)。
    fn install_with(&self, write_launcher: &LauncherWriter) -> Result<CodexLauncherState, CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.flavor == Flavor::PowerShell {
            self.profile_launcher()?.install(&write_profile_file)?;
            return self.state();
        }
        let inspection = self.inspect()?;
        let owned = inspection.owned();
        match &inspection.launcher {
            FileState::Missing | FileState::MissingDirectory => {}
            FileState::File(_) if owned => {}
            FileState::File(_) | FileState::Unusable => return Err(CodexLauncherFailure::Exists),
        }
        let script = launcher_script();
        let contents = script.as_bytes();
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
        let previous_journal = fs::read(self.journal_path()?).ok();
        let previous_launcher = if owned { inspection.launcher.contents().map(<[u8]>::to_vec) } else { None };
        let prior_directories = inspection
            .journal
            .as_ref()
            .and_then(|journal| journal.created_directories.clone())
            .unwrap_or_default();
        let newly_created: Vec<String> = created.iter().filter(|name| !prior_directories.contains(name)).cloned().collect();
        let written = self
            .write_journal(original, contents, &created)
            .and_then(|()| write_launcher(&self.launcher_path()?, contents));
        if let Err(failure) = written {
            self.roll_back(previous_launcher.as_deref(), previous_journal.as_deref(), &newly_created, contents);
            return Err(failure);
        }
        self.state()
    }

    /// 安裝失敗:換回安裝前的啟動器與安裝紀錄;這次才建立的啟動器、資料夾與紀錄資料夾一併移除，不留下沒有紀錄的啟動器。
    fn roll_back(&self, previous_launcher: Option<&[u8]>, previous_journal: Option<&[u8]>, newly_created: &[String], installed: &[u8]) {
        let (Ok(launcher_path), Ok(journal_path), Ok(directory)) = (self.launcher_path(), self.journal_path(), self.directory()) else {
            return;
        };
        match previous_launcher {
            Some(previous) => {
                let _ = write_launcher_file(&launcher_path, previous);
            }
            None => {
                if fs::read(&launcher_path).is_ok_and(|current| current == installed) {
                    let _ = fs::remove_file(&launcher_path);
                }
            }
        }
        for name in newly_created.iter().rev() {
            if let Some(path) = self.relative_path(name) {
                let _ = fs::remove_dir(path);
            }
        }
        match previous_journal {
            Some(previous) => {
                let _ = write_atomically(&journal_path, previous);
            }
            None => {
                let _ = fs::remove_dir_all(directory);
            }
        }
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
        Ok(write_atomically(
            &self.journal_path()?,
            single_entry_journal(LAUNCHER_KEY, original, installed, created).as_bytes(),
        )?)
    }

    /// 還原:啟動器還是安裝寫入的樣子就換回安裝前(原本不存在就刪除);使用者後來換成自己的就保留。
    /// 再移除安裝時建的空資料夾與 `~/.purrdr/codex-launcher/`。沒有安裝紀錄時什麼都不做。
    pub fn restore(&self) -> Result<(), CodexLauncherFailure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.flavor == Flavor::PowerShell {
            return self.profile_launcher()?.restore();
        }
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
        home_relative_path(self.home.as_deref(), text)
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

fn write_profile_file(path: &Path, contents: &[u8]) -> Result<(), CodexLauncherFailure> {
    Ok(write_atomically(path, contents)?)
}

fn write_launcher_file(path: &Path, contents: &[u8]) -> Result<(), CodexLauncherFailure> {
    Ok(write_atomically_with_mode(path, contents, Some(0o755))?)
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
            "the Codex launcher location is not a Purrdr launcher, so it was left unchanged",
        ),
        Err(CodexLauncherFailure::WriteFailed(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
        Err(CodexLauncherFailure::Internal(message)) => error(Some(request_id), ErrorCode::InternalError, &message),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_launcher_scripts_share_the_same_non_interactive_subcommand_list() {
        let expected = [
            "exec",
            "e",
            "review",
            "login",
            "logout",
            "mcp",
            "mcp-server",
            "plugin",
            "app-server",
            "remote-control",
            "app",
            "completion",
            "update",
            "doctor",
            "sandbox",
            "debug",
            "apply",
            "a",
            "queue",
            "archive",
            "delete",
            "migrate-rollouts",
            "migrate-nfs-db",
            "unarchive",
            "cloud",
            "exec-server",
            "features",
            "proxy",
            "help",
        ];
        assert_eq!(crate::codex_profile::NON_INTERACTIVE_SUBCOMMANDS, expected);

        let sh_pattern = format!("    {}) true ;;", expected.join("|"));
        assert!(super::launcher_script().contains(&sh_pattern), "sh 腳本的清單與常數不一致");

        let ps_list = format!("@({})", expected.iter().map(|name| format!("'{name}'")).collect::<Vec<_>>().join(","));
        let block = String::from_utf8(crate::codex_profile::block_bytes()).unwrap();
        assert!(block.contains(&ps_list), "PowerShell 腳本的清單與常數不一致");
    }

    #[cfg(unix)]
    mod posix {
        use serde_json::json;

        use super::super::*;

        fn failing_after_writing(path: &Path, contents: &[u8]) -> Result<(), CodexLauncherFailure> {
            write_launcher_file(path, contents)?;
            Err(CodexLauncherFailure::WriteFailed("simulated failure after the launcher was written".to_owned()))
        }

        #[test]
        fn a_failed_install_leaves_no_launcher_directories_or_journal_behind() {
            let home = tempfile::tempdir().unwrap();
            let launcher = CodexLauncher::for_home(home.path().to_owned());

            let failure = launcher.install_with(&failing_after_writing);

            assert!(matches!(failure, Err(CodexLauncherFailure::WriteFailed(_))));
            assert!(!home.path().join(LAUNCHER_KEY).exists(), "沒有紀錄的啟動器會被當成使用者的檔案");
            assert!(!home.path().join(".local").exists());
            assert!(!home.path().join(FEATURE_DIRECTORY).exists());
            assert!(launcher.install().is_ok(), "失敗後重試要能成功，不是 Exists");
        }

        #[test]
        fn a_failed_install_keeps_directories_that_were_already_there() {
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
            let launcher = CodexLauncher::for_home(home.path().to_owned());

            let _ = launcher.install_with(&failing_after_writing);

            assert!(home.path().join(".local/bin").is_dir());
            assert!(!home.path().join(LAUNCHER_KEY).exists());
        }

        #[test]
        fn a_failed_takeover_update_keeps_the_previous_launcher_and_journal() {
            let home = tempfile::tempdir().unwrap();
            let launcher = CodexLauncher::for_home(home.path().to_owned());
            launcher.install().unwrap();
            let previous_launcher = std::fs::read(home.path().join(LAUNCHER_KEY)).unwrap();
            let old_script = b"#!/bin/sh
    # old
    ";
            std::fs::write(home.path().join(LAUNCHER_KEY), old_script).unwrap();
            let journal_path = home.path().join(FEATURE_DIRECTORY).join(JOURNAL_FILE);
            let journal = json!({"version": 1, "entries": [{"path": LAUNCHER_KEY, "installedDigest": hex_digest(old_script)}], "createdDirectories": [".local", ".local/bin"]});
            std::fs::write(&journal_path, journal.to_string()).unwrap();

            let failure = launcher.install_with(&|_, _| Err(CodexLauncherFailure::WriteFailed("simulated".to_owned())));

            assert!(failure.is_err());
            assert_ne!(previous_launcher, old_script);
            assert_eq!(std::fs::read(home.path().join(LAUNCHER_KEY)).unwrap(), old_script);
            assert_eq!(std::fs::read_to_string(&journal_path).unwrap(), journal.to_string());
            assert!(launcher.status().unwrap().installed, "仍是 Purrdr 裝的");
        }
    }

    mod powershell {
        use super::super::*;

        const PROFILE: &str = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";

        fn launcher(home: &Path) -> CodexLauncher {
            CodexLauncher::for_test(home.to_owned(), Flavor::PowerShell, None)
        }

        #[test]
        fn status_is_supported_and_not_installed_before_any_install() {
            let home = tempfile::tempdir().unwrap();

            let state = launcher(home.path()).status().unwrap();

            assert_eq!(
                state,
                CodexLauncherState {
                    installed: false,
                    supported: true
                }
            );
            assert!(!home.path().join(".purrdr/codex-launcher").exists());
        }

        #[test]
        fn install_then_remove_round_trips_through_the_handler_state() {
            let home = tempfile::tempdir().unwrap();
            let launcher = launcher(home.path());

            let installed = launcher.install().unwrap();
            let profile = std::fs::read_to_string(home.path().join(PROFILE)).unwrap();
            launcher.restore().unwrap();

            assert_eq!(
                installed,
                CodexLauncherState {
                    installed: true,
                    supported: true
                }
            );
            assert!(profile.contains("function codex"));
            assert_eq!(
                launcher.status().unwrap(),
                CodexLauncherState {
                    installed: false,
                    supported: true
                }
            );
            assert!(!home.path().join("Documents").exists() && !home.path().join(".purrdr/codex-launcher").exists());
        }

        #[test]
        fn no_posix_launcher_is_written_for_the_powershell_flavor() {
            let home = tempfile::tempdir().unwrap();

            launcher(home.path()).install().unwrap();

            assert!(!home.path().join(LAUNCHER_KEY).exists() && !home.path().join(".local").exists());
        }
    }
}

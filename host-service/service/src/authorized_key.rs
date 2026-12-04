//! 還原舊版 app 以密碼加進 `authorized_keys` 的公鑰(raychiutw/purrdr.host#177):`authorized_key.restore`。
//!
//! 依 app 的 `AuthorizedKeyInstaller`／`ReversibleHostWrite`(purrdr.ios,ADR-0002)同一套安裝紀錄與規則:
//! - 使用者檔案 `~/.ssh/authorized_keys`:`~/.purrdr/authorized-key/journal.json`(app 的 `HostWriteJournal`)。仍是安裝寫入的樣子就
//!   換回安裝前的內容(原本不存在就刪除);安裝後被改過就只拿掉安裝加的那一行公鑰(出現次數比安裝前多才拿,最多一行);寫入前比對檔案沒被別人改過。安裝時建的空資料夾與紀錄資料夾一併移除。
//! - Windows 管理員帳號:OpenSSH 只讀 `%ProgramData%\ssh\administrators_authorized_keys`,安裝前後的內容記在
//!   `~/.purrdr/authorized-key/administrators_authorized_keys.json`(`original` 缺少表示原本不存在,`installed` 必有,都是 base64)。
//!   規則同上;寫入後權限收成 Administrators 與 SYSTEM(同 app 的 `icacls` 設定)。主機服務沒提權(或使用者已不是管理員)時
//!   讀寫不了,這一段保留紀錄等之後重試,不擋使用者檔案的還原,結果以 `administrators_pending` 回報。
//! - 紀錄在使用者可寫的 `~/.purrdr/`,不整份信任:只有檔案「正好是 app 的附加寫法」(`original` + 必要的換行 + 公鑰 + 換行)時才換回
//!   `original`(沒有 `original` 就只在整個檔案正好是公鑰那一行時刪檔);其他情形一律只拿掉公鑰那一行。
//!
//! 只依安裝紀錄動手:沒有紀錄不動任何檔案;紀錄壞了在動任何檔案之前就回錯。

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;

use crate::atomic_file::write_atomically_prepared;
use crate::claude_usage::{FileState, Journal, optional_base64_bytes};
use crate::connection::error;
use crate::protocol::{
    AuthorizedKeyRestore as RestoreRequest, AuthorizedKeyRestoreResult, AuthorizedKeyRestoreSkipped, ClientMessage, ErrorCode, ServerMessage,
};
use crate::transcript::TranscriptEnvironment;

/// 使用者檔案的位置(相對家目錄),也是安裝紀錄裡的路徑。
const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";
const FEATURE_DIRECTORY: &str = ".purrdr/authorized-key";
const JOURNAL_FILE: &str = "journal.json";
const ADMINISTRATORS_RECORD_FILE: &str = "administrators_authorized_keys.json";
/// 安裝會建立的上層資料夾只有這個(`ReversibleHostWrite` 的 `parentDirectories`)。
const CREATED_DIRECTORY: &str = ".ssh";

/// 同一個行程裡一次只還原一次。
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug)]
enum Failure {
    InvalidRequest(&'static str),
    /// 安裝紀錄壞了、檔案不能安全地修改或寫不進去。
    WriteFailed(String),
    Internal(String),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure::WriteFailed(error.to_string())
    }
}

/// `administrators_authorized_keys.json`:Windows 管理員檔案安裝前與安裝後的內容。
#[derive(Debug, Deserialize)]
struct AdministratorsRecord {
    #[serde(default, deserialize_with = "optional_base64_bytes")]
    original: Option<Vec<u8>>,
    #[serde(default, deserialize_with = "optional_base64_bytes")]
    installed: Option<Vec<u8>>,
}

/// 一次還原的結果。
#[derive(Debug, PartialEq)]
struct RestoreOutcome {
    /// 有沒有改動任何檔案。
    restored: bool,
    /// 沒改動時的原因;管理員檔案等著提權而沒改動時沒有原因。
    reason: Option<AuthorizedKeyRestoreSkipped>,
    /// Windows 管理員檔案還沒處理(沒提權或寫不進去),紀錄保留。
    administrators_pending: bool,
}

/// 管理員檔案這一步的結果。
enum AdministratorsStep {
    Done { changed: bool },
    Pending,
}

/// `authorized_key.restore` 的主機端。
pub(crate) struct AuthorizedKeyRestore {
    home: Option<PathBuf>,
    /// Windows 的 `%ProgramData%\ssh\administrators_authorized_keys`;其他平台沒有。
    administrators_file: Option<PathBuf>,
    /// 管理員檔案換上之前,對暫存檔套用的權限設定(測試可替換)。
    restrict_acl: fn(&Path) -> std::io::Result<()>,
}

impl AuthorizedKeyRestore {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        let administrators_file = if cfg!(windows) {
            std::env::var_os("ProgramData")
                .filter(|value| !value.is_empty())
                .map(|program_data| PathBuf::from(program_data).join("ssh").join("administrators_authorized_keys"))
        } else {
            None
        };
        AuthorizedKeyRestore {
            home: environment.home.clone(),
            administrators_file,
            restrict_acl: restrict_to_administrators,
        }
    }

    fn home(&self) -> Result<&Path, Failure> {
        self.home
            .as_deref()
            .ok_or_else(|| Failure::Internal("the home directory is unknown".to_owned()))
    }

    fn feature_directory(&self) -> Result<PathBuf, Failure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    /// 讀安裝紀錄並驗證:只能記著 `authorized_keys`,建立的資料夾只能是 `.ssh`;沒有紀錄是 `None`。
    fn read_journal(&self) -> Result<Option<Journal>, Failure> {
        let unreadable = || Failure::WriteFailed("the install journal is unreadable".to_owned());
        let path = self.feature_directory()?.join(JOURNAL_FILE);
        let bytes = match FileState::read(&path) {
            FileState::File(bytes) => bytes,
            FileState::Missing | FileState::MissingDirectory => return Ok(None),
            FileState::Unusable => return Err(unreadable()),
        };
        let journal = serde_json::from_slice::<Journal>(&bytes).map_err(|_| unreadable())?;
        let entries_are_ours = journal
            .entries
            .iter()
            .all(|entry| entry.path == AUTHORIZED_KEYS && (entry.installed.is_some() || entry.installed_digest.is_some()));
        let directories_are_ours = journal.created_directories.iter().flatten().all(|directory| directory == CREATED_DIRECTORY);
        if entries_are_ours && directories_are_ours {
            Ok(Some(journal))
        } else {
            Err(unreadable())
        }
    }

    /// 讀 Windows 管理員檔案的備份;只在有管理員檔案路徑(Windows)時看。
    fn read_administrators_record(&self) -> Result<Option<AdministratorsRecord>, Failure> {
        if self.administrators_file.is_none() {
            return Ok(None);
        }
        let unreadable = || Failure::WriteFailed("the administrators_authorized_keys record is unreadable".to_owned());
        match FileState::read(&self.feature_directory()?.join(ADMINISTRATORS_RECORD_FILE)) {
            FileState::File(bytes) => serde_json::from_slice::<AdministratorsRecord>(&bytes)
                .ok()
                .filter(|record| record.installed.is_some())
                .map(Some)
                .ok_or_else(unreadable),
            FileState::Missing | FileState::MissingDirectory => Ok(None),
            FileState::Unusable => Err(unreadable()),
        }
    }

    /// 還原。管理員檔案處理不了(沒提權)不擋使用者檔案,只保留它的紀錄。
    fn restore(&self, public_key: &str) -> Result<RestoreOutcome, Failure> {
        let key = validated_key(public_key)?;
        self.home()?;
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let journal = self.read_journal()?;
        let administrators_record = self.read_administrators_record()?;
        if journal.is_none() && administrators_record.is_none() {
            return Ok(RestoreOutcome {
                restored: false,
                reason: Some(AuthorizedKeyRestoreSkipped::NotInstalledByPurrdr),
                administrators_pending: false,
            });
        }
        let mut changed = false;
        let mut administrators_pending = false;
        if let (Some(record), Some(path)) = (&administrators_record, &self.administrators_file) {
            match self.restore_administrators_file(path, record, key) {
                AdministratorsStep::Done {
                    changed: administrators_changed,
                } => changed |= administrators_changed,
                AdministratorsStep::Pending => administrators_pending = true,
            }
        }
        let feature_directory = self.feature_directory()?;
        if let Some(journal) = &journal {
            changed |= self.restore_user_file(journal, key)?;
            if journal.created_directories.iter().flatten().any(|directory| directory == CREATED_DIRECTORY) {
                let _ = fs::remove_dir(self.home()?.join(CREATED_DIRECTORY));
            }
            remove_if_present(fs::remove_file(feature_directory.join(JOURNAL_FILE)))?;
        }
        if !administrators_pending {
            remove_if_present(fs::remove_dir_all(&feature_directory))?;
        }
        let reason = (!changed && !administrators_pending).then_some(AuthorizedKeyRestoreSkipped::AlreadyRemoved);
        Ok(RestoreOutcome {
            restored: changed,
            reason,
            administrators_pending,
        })
    }

    /// 使用者檔案:回傳有沒有改動。沒有紀錄的條目就不讀檔;檔案不存在(使用者自己刪了)不重建。
    fn restore_user_file(&self, journal: &Journal, key: &str) -> Result<bool, Failure> {
        let Some(entry) = journal.entries.iter().find(|entry| entry.path == AUTHORIZED_KEYS) else {
            return Ok(false);
        };
        let path = self.home()?.join(AUTHORIZED_KEYS);
        let current = match FileState::read(&path) {
            FileState::File(current) => current,
            FileState::Missing | FileState::MissingDirectory => return Ok(false),
            FileState::Unusable => return Err(Failure::WriteFailed("authorized_keys is not a regular file or cannot be read".to_owned())),
        };
        let target = if entry.matches_installed(&current) {
            restore_target(entry.original.as_deref(), &current, key, &[b"\n", b"\r\n"])
        } else {
            Some(removing_key(&current, entry.original.as_deref(), key))
        };
        apply_target(&path, &current, target, &|_| Ok(()))
    }

    /// 管理員檔案:沒提權、讀寫不了就是 `Pending`(沒有改任何檔案)。
    fn restore_administrators_file(&self, path: &Path, record: &AdministratorsRecord, key: &str) -> AdministratorsStep {
        let current = match FileState::read(path) {
            FileState::File(current) => current,
            FileState::Missing | FileState::MissingDirectory => return AdministratorsStep::Done { changed: false },
            FileState::Unusable => return AdministratorsStep::Pending,
        };
        let target = if record.installed.as_deref() == Some(current.as_slice()) {
            restore_target(record.original.as_deref(), &current, key, &[b"\r\n"])
        } else {
            Some(removing_key(&current, record.original.as_deref(), key))
        };
        match apply_target(path, &current, target, &self.restrict_acl) {
            Ok(changed) => AdministratorsStep::Done { changed },
            Err(_) => AdministratorsStep::Pending,
        }
    }

    pub(crate) fn handle(&self, message: ClientMessage) -> ServerMessage {
        let ClientMessage::AuthorizedKeyRestore(request) = message else {
            return error(None, ErrorCode::InternalError, "not an authorized key request");
        };
        self.reply(request)
    }

    fn reply(&self, request: RestoreRequest) -> ServerMessage {
        let request_id = request.request_id;
        match self.restore(&request.public_key) {
            Ok(outcome) => ServerMessage::AuthorizedKeyRestoreResult(AuthorizedKeyRestoreResult {
                request_id,
                restored: outcome.restored,
                reason: outcome.reason,
                administrators_pending: outcome.administrators_pending.then_some(true),
            }),
            Err(Failure::InvalidRequest(message)) => error(Some(request_id), ErrorCode::InvalidMessage, message),
            Err(Failure::WriteFailed(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
            Err(Failure::Internal(message)) => error(Some(request_id), ErrorCode::InternalError, &message),
        }
    }
}

/// 把檔案換成 `target`(`None` 是刪除);沒有變化時不寫。回傳有沒有改動。
///
/// compare-and-swap:換上(或刪除)之前再讀一次,和 `current` 不同就是讀取之後別人改過,不寫、回錯,別人的修改不會被蓋掉。
/// `prepare` 在換上之前對暫存檔做最後處理(管理員檔案的存取控制),比對排在它之後,窗口只剩比對到改名之間。
fn apply_target(path: &Path, current: &[u8], target: Option<Vec<u8>>, prepare: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<bool, Failure> {
    let unchanged = || match FileState::read(path) {
        FileState::File(now) if now == current => Ok(()),
        _ => Err(std::io::Error::other(format!(
            "{} changed since it was read",
            path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
        ))),
    };
    match target {
        Some(target) if target == current => Ok(false),
        Some(target) => write_atomically_prepared(path, &target, None, &|temporary| {
            prepare(temporary)?;
            unchanged()
        })
        .map(|()| true)
        .map_err(Failure::from),
        None => {
            unchanged()?;
            fs::remove_file(path).map(|()| true).map_err(Failure::from)
        }
    }
}

/// 公鑰那一行:去掉前後空白,至少要有演算法與 base64 兩欄,不含換行或控制字元(空字串會誤刪空行)。
fn validated_key(public_key: &str) -> Result<&str, Failure> {
    let key = public_key.trim();
    if key.split_whitespace().count() < 2 || key.chars().any(char::is_control) {
        return Err(Failure::InvalidRequest(
            "public_key must be one OpenSSH line with an algorithm and base64 data, without control characters",
        ));
    }
    Ok(key)
}

/// 拿掉安裝加的那一行公鑰(整行前後空白不計等於 `key`),其餘位元組原樣。以位元組切行:CRLF 的檔案才切得開,其他行的 `\r` 保留。
///
/// 安裝只加了一行,所以最多拿掉一行(最後一個,app 附加在結尾);而且只在出現次數比安裝前(`original`)多時才拿,
/// 安裝前就有的、使用者自己另外加的同一把不動。
fn removing_key(current: &[u8], original: Option<&[u8]>, key: &str) -> Vec<u8> {
    let is_key = |line: &[u8]| String::from_utf8_lossy(line).trim() == key;
    let mut lines: Vec<&[u8]> = current.split(|byte| *byte == b'\n').collect();
    let before = original.map_or(0, |original| original.split(|byte| *byte == b'\n').filter(|line| is_key(line)).count());
    if lines.iter().filter(|line| is_key(line)).count() > before
        && let Some(last) = lines.iter().rposition(|line| is_key(line))
    {
        lines.remove(last);
    }
    lines.join(&b'\n')
}

/// 沒有的檔案不算失敗。
fn remove_if_present(result: std::io::Result<()>) -> Result<(), Failure> {
    match result {
        Err(failure) if failure.kind() != ErrorKind::NotFound => Err(failure.into()),
        _ => Ok(()),
    }
}

/// app 附加公鑰後的內容:`original`(沒有就是空)結尾沒換行先補一個,再接公鑰與換行。
fn app_appended(original: Option<&[u8]>, key: &str, line_ending: &[u8]) -> Vec<u8> {
    let mut contents = original.unwrap_or_default().to_vec();
    if contents.last().is_some_and(|last| *last != b'\n') {
        contents.extend_from_slice(line_ending);
    }
    contents.extend_from_slice(key.as_bytes());
    contents.extend_from_slice(line_ending);
    contents
}

/// 還原後的內容(`None` 是刪檔)。紀錄可能被改過,所以只有 `current` 正好是 app 的附加寫法才換回 `original`,否則只拿掉公鑰那一行。
fn restore_target(original: Option<&[u8]>, current: &[u8], key: &str, line_endings: &[&[u8]]) -> Option<Vec<u8>> {
    if line_endings.iter().any(|ending| app_appended(original, key, ending) == current) {
        original.map(<[u8]>::to_vec)
    } else {
        Some(removing_key(current, original, key))
    }
}

/// 與 app 相同的權限:移除繼承,只給 Administrators(`S-1-5-32-544`)與 SYSTEM(`S-1-5-18`)完整控制。其他平台沒有這種檔案。
fn restrict_to_administrators(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new(icacls_program(std::env::var_os("SystemRoot")))
            .args(icacls_arguments(path))
            .creation_flags(0x0800_0000)
            .output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(format!("icacls exit {}", output.status.code().unwrap_or(-1))));
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

/// 系統資料夾裡的 `icacls.exe`,不從 PATH 或目前資料夾找(那裡使用者可寫)。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn icacls_program(system_root: Option<OsString>) -> PathBuf {
    let root = system_root.filter(|value| !value.is_empty()).unwrap_or_else(|| OsString::from("C:\\Windows"));
    PathBuf::from(root).join("System32").join("icacls.exe")
}

/// `icacls <path> /inheritance:r /grant *S-1-5-32-544:F /grant *S-1-5-18:F`。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn icacls_arguments(path: &Path) -> Vec<OsString> {
    [
        path.as_os_str(),
        "/inheritance:r".as_ref(),
        "/grant".as_ref(),
        "*S-1-5-32-544:F".as_ref(),
        "/grant".as_ref(),
        "*S-1-5-18:F".as_ref(),
    ]
    .map(OsString::from)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ecdsa-sha2-nistp256 AAAAExample purrdr-iPhone";

    fn restore_with(home: &Path, administrators_file: &Path) -> AuthorizedKeyRestore {
        AuthorizedKeyRestore {
            home: Some(home.to_owned()),
            administrators_file: Some(administrators_file.to_owned()),
            restrict_acl: |_| Ok(()),
        }
    }

    fn write_record(home: &Path, original: Option<&str>, installed: &str) {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        let mut record = serde_json::json!({"installed": STANDARD.encode(installed)});
        if let Some(original) = original {
            record["original"] = serde_json::json!(STANDARD.encode(original));
        }
        let directory = home.join(FEATURE_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(ADMINISTRATORS_RECORD_FILE), record.to_string()).unwrap();
    }

    #[test]
    fn removing_key_drops_only_the_exact_line_and_keeps_every_other_byte() {
        let current = format!("a\r\n  {KEY}  \r\n{KEY} extra\r\nb");

        assert_eq!(removing_key(current.as_bytes(), None, KEY), format!("a\r\n{KEY} extra\r\nb").into_bytes());
        assert_eq!(removing_key(format!("{KEY}\n").as_bytes(), None, KEY), b"");
        assert_eq!(removing_key(b"", None, KEY), b"");
    }

    #[test]
    fn removing_key_only_drops_the_one_line_the_install_added() {
        // 使用者後來又自己加了同一把:只拿掉一行(最後那行,app 附加在結尾)。
        let twice = format!("{KEY}\nmine\n{KEY}\n");
        assert_eq!(removing_key(twice.as_bytes(), None, KEY), format!("{KEY}\nmine\n").into_bytes());

        // 安裝前就有這一把:出現次數沒有比安裝前多,一行都不拿。
        let original = format!("a\n{KEY}\n");
        let current = format!("a\n{KEY}\nb\n");
        assert_eq!(removing_key(current.as_bytes(), Some(original.as_bytes()), KEY), current.into_bytes());

        // 安裝前有一把、現在兩把:拿掉一行,留下安裝前那一把。
        let current = format!("a\n{KEY}\nb\n{KEY}\n");
        assert_eq!(
            removing_key(current.as_bytes(), Some(original.as_bytes()), KEY),
            format!("a\n{KEY}\nb\n").into_bytes()
        );
    }

    #[test]
    fn a_file_changed_after_it_was_read_is_not_overwritten() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("programdata-ssh");
        fs::create_dir_all(&directory).unwrap();
        let administrators = directory.join("administrators_authorized_keys");
        let installed = format!("old\r\n{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), Some("old\r\n"), &installed);
        let mut restore = restore_with(home.path(), &administrators);
        // 在讀檔之後、換上之前,別的程式改了檔案。
        restore.restrict_acl = |temporary| fs::write(temporary.with_file_name("administrators_authorized_keys"), "changed\r\n");

        let outcome = restore.restore(KEY).unwrap();

        assert!(outcome.administrators_pending);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "changed\r\n", "別人的修改不能被蓋掉");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1, "暫存檔要清掉");
        assert!(home.path().join(FEATURE_DIRECTORY).join(ADMINISTRATORS_RECORD_FILE).is_file());
    }

    #[test]
    fn icacls_arguments_match_the_apps_acl_settings() {
        let arguments: Vec<String> = icacls_arguments(Path::new("C:\\ProgramData\\ssh\\x"))
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();

        assert_eq!(
            arguments,
            [
                "C:\\ProgramData\\ssh\\x",
                "/inheritance:r",
                "/grant",
                "*S-1-5-32-544:F",
                "/grant",
                "*S-1-5-18:F"
            ]
        );
    }

    #[test]
    fn untouched_administrators_file_goes_back_to_the_original() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("programdata-ssh").join("administrators_authorized_keys");
        fs::create_dir_all(administrators.parent().unwrap()).unwrap();
        let installed = format!("old\r\n{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), Some("old\r\n"), &installed);

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, None);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "old\r\n");
        assert!(!home.path().join(FEATURE_DIRECTORY).exists());
    }

    #[test]
    fn administrators_file_the_install_created_is_deleted() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        let installed = format!("{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), None, &installed);

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, None);
        assert!(!administrators.exists());
    }

    #[test]
    fn changed_administrators_file_only_loses_our_line() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        let installed = format!("old\r\n{KEY}\r\n");
        fs::write(&administrators, format!("{installed}added later\r\n")).unwrap();
        write_record(home.path(), Some("old\r\n"), &installed);

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, None);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "old\r\nadded later\r\n");
    }

    #[test]
    fn administrators_file_without_our_line_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::write(&administrators, "mine\r\n").unwrap();
        write_record(home.path(), Some("old\r\n"), &format!("old\r\n{KEY}\r\n"));

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, Some(AuthorizedKeyRestoreSkipped::AlreadyRemoved));
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "mine\r\n");
        assert!(!home.path().join(FEATURE_DIRECTORY).exists());
    }

    #[test]
    fn a_missing_administrators_file_is_not_recreated() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        write_record(home.path(), Some("old\r\n"), &format!("old\r\n{KEY}\r\n"));

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, Some(AuthorizedKeyRestoreSkipped::AlreadyRemoved));
        assert!(!administrators.exists());
    }

    #[test]
    fn an_unreadable_administrators_record_fails_before_touching_anything() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::write(&administrators, format!("{KEY}\r\n")).unwrap();
        let directory = home.path().join(FEATURE_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(ADMINISTRATORS_RECORD_FILE), "{\"original\":\"%%%\",\"installed\":\"AA==\"}").unwrap();

        let outcome = restore_with(home.path(), &administrators).restore(KEY);

        assert!(matches!(outcome, Err(Failure::WriteFailed(_))));
        assert_eq!(fs::read_to_string(&administrators).unwrap(), format!("{KEY}\r\n"));
    }

    #[test]
    fn a_record_without_the_installed_content_is_rejected() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        let directory = home.path().join(FEATURE_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(ADMINISTRATORS_RECORD_FILE), "{}").unwrap();

        assert!(matches!(restore_with(home.path(), &administrators).restore(KEY), Err(Failure::WriteFailed(_))));
    }

    #[test]
    fn the_administrators_record_is_ignored_where_there_is_no_administrators_file() {
        let home = tempfile::tempdir().unwrap();
        write_record(home.path(), None, &format!("{KEY}\r\n"));
        let restore = AuthorizedKeyRestore {
            home: Some(home.path().to_owned()),
            administrators_file: None,
            restrict_acl: |_| Ok(()),
        };

        assert_eq!(restore.restore(KEY).unwrap().reason, Some(AuthorizedKeyRestoreSkipped::NotInstalledByPurrdr));
        assert!(home.path().join(FEATURE_DIRECTORY).exists());
    }

    #[test]
    fn a_tampered_administrators_original_never_replaces_a_file_that_is_not_the_apps_append() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        let installed = format!("old\r\n{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), Some("evil\r\n"), &installed);

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, None);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "old\r\n");
    }

    #[test]
    fn a_record_without_an_original_only_deletes_an_administrators_file_that_is_exactly_our_line() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        let installed = format!("other\r\n{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), None, &installed);

        restore_with(home.path(), &administrators).restore(KEY).unwrap();

        assert_eq!(fs::read_to_string(&administrators).unwrap(), "other\r\n");
    }

    #[test]
    fn an_unreadable_administrators_file_does_not_block_the_user_file() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::create_dir_all(&administrators).unwrap();
        write_record(home.path(), None, &format!("{KEY}\r\n"));
        let installed = format!("{KEY}\n");
        fs::create_dir_all(home.path().join(".ssh")).unwrap();
        fs::write(home.path().join(AUTHORIZED_KEYS), &installed).unwrap();
        fs::write(
            home.path().join(FEATURE_DIRECTORY).join(JOURNAL_FILE),
            crate::claude_usage::single_entry_journal(AUTHORIZED_KEYS, None, installed.as_bytes(), &[]),
        )
        .unwrap();

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap().reason;

        assert_eq!(outcome, None);
        assert!(!home.path().join(AUTHORIZED_KEYS).exists());
    }

    fn install_user_file(home: &Path) {
        let installed = format!("{KEY}\n");
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::write(home.join(AUTHORIZED_KEYS), &installed).unwrap();
        fs::create_dir_all(home.join(FEATURE_DIRECTORY)).unwrap();
        fs::write(
            home.join(FEATURE_DIRECTORY).join(JOURNAL_FILE),
            crate::claude_usage::single_entry_journal(AUTHORIZED_KEYS, None, installed.as_bytes(), &[]),
        )
        .unwrap();
    }

    #[test]
    fn a_pending_administrators_part_keeps_its_record_reports_it_and_can_be_retried() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::create_dir_all(&administrators).unwrap();
        write_record(home.path(), None, &format!("{KEY}\r\n"));
        install_user_file(home.path());
        let restore = restore_with(home.path(), &administrators);

        let first = restore.restore(KEY).unwrap();

        assert_eq!(
            first,
            RestoreOutcome {
                restored: true,
                reason: None,
                administrators_pending: true
            }
        );
        let feature = home.path().join(FEATURE_DIRECTORY);
        assert!(feature.join(ADMINISTRATORS_RECORD_FILE).is_file(), "管理員的紀錄留著給重試");
        assert!(!feature.join(JOURNAL_FILE).exists(), "使用者那一半已還原，紀錄清掉");

        fs::remove_dir(&administrators).unwrap();
        fs::write(&administrators, format!("{KEY}\r\n")).unwrap();
        let retry = restore.restore(KEY).unwrap();

        assert_eq!(
            retry,
            RestoreOutcome {
                restored: true,
                reason: None,
                administrators_pending: false
            }
        );
        assert!(!administrators.exists());
        assert!(!feature.exists(), "兩份紀錄都清完才刪資料夾");
    }

    #[test]
    fn nothing_changed_while_the_administrators_part_waits_has_no_reason() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::create_dir_all(&administrators).unwrap();
        write_record(home.path(), None, &format!("{KEY}\r\n"));

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

        assert_eq!(
            outcome,
            RestoreOutcome {
                restored: false,
                reason: None,
                administrators_pending: true
            }
        );
    }

    #[test]
    fn a_failed_acl_step_keeps_the_original_file_and_leaves_no_temporary_file() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("programdata-ssh");
        fs::create_dir_all(&directory).unwrap();
        let administrators = directory.join("administrators_authorized_keys");
        let installed = format!("old\r\n{KEY}\r\n");
        fs::write(&administrators, &installed).unwrap();
        write_record(home.path(), Some("old\r\n"), &installed);
        let mut restore = restore_with(home.path(), &administrators);
        restore.restrict_acl = |_| Err(std::io::Error::other("icacls failed"));

        let outcome = restore.restore(KEY).unwrap();

        assert!(outcome.administrators_pending);
        assert!(!outcome.restored);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), installed);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1, "暫存檔要清掉");
        assert!(home.path().join(FEATURE_DIRECTORY).join(ADMINISTRATORS_RECORD_FILE).is_file());
    }

    #[test]
    fn icacls_runs_from_the_system_folder() {
        assert_eq!(
            icacls_program(Some(OsString::from("D:\\Win"))),
            PathBuf::from("D:\\Win").join("System32").join("icacls.exe")
        );
        assert_eq!(icacls_program(None), PathBuf::from("C:\\Windows").join("System32").join("icacls.exe"));
        assert_eq!(icacls_program(Some(OsString::new())), icacls_program(None));
    }
}

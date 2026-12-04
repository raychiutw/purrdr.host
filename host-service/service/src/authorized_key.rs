//! 還原舊版 app 以密碼加進 `authorized_keys` 的公鑰(raychiutw/purrdr.host#177):`authorized_key.restore`。
//!
//! 依 app 的 `AuthorizedKeyInstaller`／`ReversibleHostWrite`(purrdr.ios,ADR-0002)同一套安裝紀錄與規則:
//! - 使用者檔案 `~/.ssh/authorized_keys`:`~/.purrdr/authorized-key/journal.json`(app 的 `HostWriteJournal`)。仍是安裝寫入的樣子就
//!   換回安裝前的內容(原本不存在就刪除);安裝後被改過就只拿掉公鑰那一整行。安裝時建的空資料夾與紀錄資料夾一併移除。
//! - Windows 管理員帳號:OpenSSH 只讀 `%ProgramData%\ssh\administrators_authorized_keys`,安裝前後的內容記在
//!   `~/.purrdr/authorized-key/administrators_authorized_keys.json`(`original` 缺少表示原本不存在,`installed` 必有,都是 base64)。
//!   規則同上;寫入後權限收成 Administrators 與 SYSTEM(同 app 的 `icacls` 設定)。
//!
//! 只依安裝紀錄動手:沒有紀錄不動任何檔案;紀錄壞了在動任何檔案之前就回錯。

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;

use crate::atomic_file::{write_atomically, write_atomically_prepared};
use crate::claude_usage::{FileState, Journal, home_relative_path, optional_base64_bytes};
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

/// `authorized_key.restore` 的主機端。
pub(crate) struct AuthorizedKeyRestore {
    home: Option<PathBuf>,
    /// Windows 的 `%ProgramData%\ssh\administrators_authorized_keys`;其他平台沒有。
    administrators_file: Option<PathBuf>,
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

    /// 讀安裝紀錄並驗證:只能記著 `authorized_keys`,資料夾只能是家目錄底下的相對路徑;沒有紀錄是 `None`。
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
        let directories_are_inside_home = journal
            .created_directories
            .iter()
            .flatten()
            .all(|directory| home_relative_path(self.home.as_deref(), directory).is_some());
        if entries_are_ours && directories_are_inside_home {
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

    /// 還原;沒改動任何檔案時回原因。
    fn restore(&self, public_key: &str) -> Result<Option<AuthorizedKeyRestoreSkipped>, Failure> {
        let key = validated_key(public_key)?;
        self.home()?;
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let journal = self.read_journal()?;
        let administrators_record = self.read_administrators_record()?;
        if journal.is_none() && administrators_record.is_none() {
            return Ok(Some(AuthorizedKeyRestoreSkipped::NotInstalledByPurrdr));
        }
        let mut changed = false;
        if let (Some(record), Some(path)) = (&administrators_record, &self.administrators_file) {
            changed |= restore_administrators_file(path, record, key)?;
        }
        if let Some(journal) = &journal {
            changed |= self.restore_user_file(journal, key)?;
            for directory in journal.created_directories.iter().flatten().rev() {
                if let Some(path) = home_relative_path(self.home.as_deref(), directory) {
                    let _ = fs::remove_dir(path);
                }
            }
        }
        match fs::remove_dir_all(self.feature_directory()?) {
            Ok(()) => {}
            Err(failure) if failure.kind() == ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
        Ok((!changed).then_some(AuthorizedKeyRestoreSkipped::AlreadyRemoved))
    }

    /// 使用者檔案:回傳有沒有改動。檔案不存在(使用者自己刪了)不重建。
    fn restore_user_file(&self, journal: &Journal, key: &str) -> Result<bool, Failure> {
        let path = self.home()?.join(AUTHORIZED_KEYS);
        let current = match FileState::read(&path) {
            FileState::File(current) => current,
            FileState::Missing | FileState::MissingDirectory => return Ok(false),
            FileState::Unusable => return Err(Failure::WriteFailed("authorized_keys is not a regular file or cannot be read".to_owned())),
        };
        let Some(entry) = journal.entries.iter().find(|entry| entry.path == AUTHORIZED_KEYS) else {
            return Ok(false);
        };
        let target = if entry.matches_installed(&current) {
            entry.original.clone()
        } else {
            Some(removing_key(&current, key))
        };
        apply_target(&path, &current, target, &|path, contents| write_atomically(path, contents))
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
            Ok(reason) => ServerMessage::AuthorizedKeyRestoreResult(AuthorizedKeyRestoreResult {
                request_id,
                restored: reason.is_none(),
                reason,
            }),
            Err(Failure::InvalidRequest(message)) => error(Some(request_id), ErrorCode::InvalidMessage, message),
            Err(Failure::WriteFailed(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
            Err(Failure::Internal(message)) => error(Some(request_id), ErrorCode::InternalError, &message),
        }
    }
}

/// 把檔案換成 `target`(`None` 是刪除);沒有變化時不寫。回傳有沒有改動。
fn apply_target(path: &Path, current: &[u8], target: Option<Vec<u8>>, write: &dyn Fn(&Path, &[u8]) -> std::io::Result<()>) -> Result<bool, Failure> {
    match target {
        Some(target) if target == current => Ok(false),
        Some(target) => write(path, &target).map(|()| true).map_err(Failure::from),
        None => fs::remove_file(path).map(|()| true).map_err(Failure::from),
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

/// 拿掉整行(前後空白不計)等於 `key` 的行,其餘位元組原樣。以位元組切行:CRLF 的檔案才切得開,其他行的 `\r` 保留。
fn removing_key(current: &[u8], key: &str) -> Vec<u8> {
    let kept: Vec<&[u8]> = current
        .split(|byte| *byte == b'\n')
        .filter(|line| String::from_utf8_lossy(line).trim() != key)
        .collect();
    kept.join(&b'\n')
}

/// 管理員檔案:沒再改過就換回安裝前的內容,改過就只拿掉那一行;不存在不重建。回傳有沒有改動。
fn restore_administrators_file(path: &Path, record: &AdministratorsRecord, key: &str) -> Result<bool, Failure> {
    let current = match FileState::read(path) {
        FileState::File(current) => current,
        FileState::Missing | FileState::MissingDirectory => return Ok(false),
        FileState::Unusable => {
            return Err(Failure::WriteFailed(
                "administrators_authorized_keys cannot be read; the host service must run as an administrator".to_owned(),
            ));
        }
    };
    let target = if record.installed.as_deref() == Some(current.as_slice()) {
        record.original.clone()
    } else {
        Some(removing_key(&current, key))
    };
    apply_target(path, &current, target, &write_administrators_file).map_err(|failure| match failure {
        Failure::WriteFailed(message) => Failure::WriteFailed(format!(
            "administrators_authorized_keys cannot be changed ({message}); the host service must run as an administrator"
        )),
        other => other,
    })
}

/// 寫管理員檔案:暫存檔先收權限再換上,檔案一出現就只有 Administrators 與 SYSTEM 能存取。
fn write_administrators_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_atomically_prepared(path, contents, None, &restrict_to_administrators)
}

/// 與 app 相同的權限:移除繼承,只給 Administrators(`S-1-5-32-544`)與 SYSTEM(`S-1-5-18`)完整控制。其他平台沒有這種檔案。
fn restrict_to_administrators(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("icacls.exe")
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

        assert_eq!(removing_key(current.as_bytes(), KEY), format!("a\r\n{KEY} extra\r\nb").into_bytes());
        assert_eq!(removing_key(format!("{KEY}\n").as_bytes(), KEY), b"");
        assert_eq!(removing_key(b"", KEY), b"");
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

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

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

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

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

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

        assert_eq!(outcome, None);
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "old\r\nadded later\r\n");
    }

    #[test]
    fn administrators_file_without_our_line_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        fs::write(&administrators, "mine\r\n").unwrap();
        write_record(home.path(), Some("old\r\n"), &format!("old\r\n{KEY}\r\n"));

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

        assert_eq!(outcome, Some(AuthorizedKeyRestoreSkipped::AlreadyRemoved));
        assert_eq!(fs::read_to_string(&administrators).unwrap(), "mine\r\n");
        assert!(!home.path().join(FEATURE_DIRECTORY).exists());
    }

    #[test]
    fn a_missing_administrators_file_is_not_recreated() {
        let home = tempfile::tempdir().unwrap();
        let administrators = home.path().join("administrators_authorized_keys");
        write_record(home.path(), Some("old\r\n"), &format!("old\r\n{KEY}\r\n"));

        let outcome = restore_with(home.path(), &administrators).restore(KEY).unwrap();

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
        };

        assert_eq!(restore.restore(KEY).unwrap(), Some(AuthorizedKeyRestoreSkipped::NotInstalledByPurrdr));
        assert!(home.path().join(FEATURE_DIRECTORY).exists());
    }
}

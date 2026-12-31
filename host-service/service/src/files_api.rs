//! 主機檔案管理 `files.*` 的共用部分(raychiutw/purrdr.host#295、ADR-0031):`files.roots` 與上限。各訊息的處理在 `files_*.rs`。
//! 所有路徑一律經 `file_scope::FileScope`,不自己碰檔案系統。`welcome.features` 的 `file_management` 旗標無條件宣告(#303)。
//! 錯誤碼 `files_unsupported` 保留在協定裡(只增不改),目前沒有任何情境會回它。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::audit_log::{AuditEvent, AuditLog};
use crate::file_roots;
use crate::file_scope::{self, FileScope, ScopeError};
use crate::folder_upload_policy::{is_impossible_name, is_usable_name};
use crate::host_files;
use crate::protocol::{ErrorCode, ErrorMessage, ErrorReason, FilesLimits, FilesRoot, FilesRootsResult, ServerMessage};

/// `files.list` 單頁筆數上限。
pub const LIST_PAGE_SIZE: u64 = 500;
/// `files.download` 單塊上限(原始內容;base64 後遠小於中繼的 64 MiB 單一訊息上限)。
pub const DOWNLOAD_CHUNK_BYTES: u64 = 1024 * 1024;
/// 文字檔讀寫上限。
pub const TEXT_MAXIMUM_BYTES: u64 = 1024 * 1024;
/// 主機端單檔硬上限(避免被當成無限讀取工具;app 的 200 MiB／中繼 10、50 MiB 額度規則由 app 判斷)。
pub const FILE_MAXIMUM_BYTES: u64 = 1024 * 1024 * 1024;

pub fn limits() -> FilesLimits {
    FilesLimits {
        list_page_size: LIST_PAGE_SIZE as i64,
        download_chunk_bytes: DOWNLOAD_CHUNK_BYTES as i64,
        text_maximum_bytes: TEXT_MAXIMUM_BYTES as i64,
        file_maximum_bytes: FILE_MAXIMUM_BYTES as i64,
    }
}

/// `files.roots`:目前允許的根目錄(每次重讀設定檔,主機上改了馬上生效)。
pub fn roots(request_id: String, state_directory: &Path, home: Option<&Path>) -> ServerMessage {
    ServerMessage::FilesRootsResult(FilesRootsResult {
        request_id,
        roots: file_roots::load(state_directory, home)
            .into_iter()
            .map(|root| FilesRoot {
                path: root.path.to_string_lossy().into_owned(),
                is_default: root.is_default,
            })
            .collect(),
        add_command_example: file_roots::add_command_example().to_owned(),
        limits: limits(),
    })
}

/// 錯誤回應的建構(原在 `connection`,各模組都要用,放在這裡避免反向依賴連線層)。
pub(crate) fn error_message(request_id: Option<String>, code: ErrorCode, message: &str) -> ErrorMessage {
    ErrorMessage {
        herdr_state: None,
        may_have_reached_herdr: None,
        open_worktrees: None,
        code_attempts_exceeded: None,
        reason: None,
        file_size: None,
        request_id,
        code,
        message: message.to_owned(),
        herdr_code: None,
        minimum_herdr_version: None,
        supported_protocol_versions: None,
    }
}

pub(crate) fn error(request_id: Option<String>, code: ErrorCode, message: &str) -> ServerMessage {
    ServerMessage::ErrorMessage(error_message(request_id, code, message))
}

pub(crate) const UNUSABLE_NAME: &str = "this name cannot be used on this host";

/// 絕對路徑最後一段的名稱;不是絕對路徑,或最後一段是 `.`、`..` 時沒有。Windows 的 `C:\x\a:b` 也算,名稱是 `a:b`。
fn last_name(requested: &str, windows: bool) -> Option<&str> {
    let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
    let requested = requested.trim_end_matches(separators);
    let (folder, name) = requested.split_at(requested.rfind(separators)? + 1);
    let is_name = !matches!(name, "." | "..");
    (is_name && host_files::is_absolute_form_on(folder, windows)).then_some(name)
}

/// 主機的系統一定不收 `requested` 的名稱。結尾的點與空白不算:那可以是已經存在的項目的另一種寫法,包括受保護的。
pub(crate) fn has_impossible_name(requested: &str) -> bool {
    has_impossible_name_on(requested, cfg!(windows))
}

fn has_impossible_name_on(requested: &str, windows: bool) -> bool {
    last_name(requested, windows).is_some_and(|name| is_impossible_name(name, windows))
}

/// 要新增的 `requested`,它的名稱主機的系統收不收。
pub(crate) fn check_new_name(requested: &str) -> Result<(), ErrorCode> {
    let is_usable = last_name(requested, cfg!(windows)).is_none_or(|name| is_usable_name(name, cfg!(windows)));
    if is_usable { Ok(()) } else { Err(ErrorCode::InvalidMessage) }
}

/// 找不到 `requested`,其實是系統不收這個名稱。
pub(crate) fn blame_name(code: ErrorCode, requested: &str) -> ErrorCode {
    match code {
        ErrorCode::FilesNotFound if has_impossible_name(requested) => ErrorCode::InvalidMessage,
        code => code,
    }
}

/// 路徑本身都合格而仍是 `InvalidMessage`,就是名稱不能用。
pub(crate) fn reason(code: ErrorCode, requested: &[&str]) -> Option<ErrorReason> {
    let is_path = |path: &&str| file_scope::normalize(path).is_some() || last_name(path, cfg!(windows)).is_some();
    (code == ErrorCode::InvalidMessage && requested.iter().all(is_path)).then_some(ErrorReason::NameNotAllowed)
}

/// 同 [`reason`],但 `requested` 是已經有的項目:控制字元的名稱是主機不處理,不是系統不收。
pub(crate) fn reason_about_existing(code: ErrorCode, requested: &[&str]) -> Option<ErrorReason> {
    let has_control = requested.iter().any(|path| path.chars().any(char::is_control));
    reason(code, requested).filter(|_| !has_control)
}

/// 對 `requested` 做的事失敗了;名稱不能用時說明原因。
pub(crate) fn error_about(request_id: String, code: ErrorCode, message: &str, requested: &str) -> ServerMessage {
    ServerMessage::ErrorMessage(ErrorMessage {
        reason: reason(code, &[requested]),
        ..error_message(Some(request_id), code, message)
    })
}

/// `size` 是太大的檔案實際幾 bytes。
pub(crate) fn sized_error(request_id: String, code: ErrorCode, message: &str, size: Option<u64>) -> ErrorMessage {
    ErrorMessage {
        file_size: size.and_then(|size| i64::try_from(size).ok()),
        ..error_message(Some(request_id), code, message)
    }
}

/// 範圍檢查失敗對應的錯誤碼(`files.*` 共用)。
pub fn scope_code(error: ScopeError) -> ErrorCode {
    match error {
        ScopeError::InvalidPath => ErrorCode::InvalidMessage,
        ScopeError::OutOfScope => ErrorCode::FilesOutOfScope,
        ScopeError::NotFound => ErrorCode::FilesNotFound,
        ScopeError::PermissionDenied => ErrorCode::FilesPermissionDenied,
    }
}

/// 範圍檢查失敗對外的說明文字(與 `scope_code` 一組)。
pub fn scope_message(error: ScopeError) -> &'static str {
    match error {
        ScopeError::InvalidPath => "path must be an absolute path",
        ScopeError::OutOfScope => "path is outside the allowed roots",
        ScopeError::NotFound => "path does not exist",
        ScopeError::PermissionDenied => "permission denied",
    }
}

/// 檔案系統錯誤對應的錯誤碼(`files.*` 共用:唯讀檔案系統與權限不足同碼;名稱不能用是 `InvalidMessage`)。
pub fn io_code(error: &io::Error) -> ErrorCode {
    match error.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => ErrorCode::FilesPermissionDenied,
        io::ErrorKind::NotFound => ErrorCode::FilesNotFound,
        io::ErrorKind::AlreadyExists => ErrorCode::FilesAlreadyExists,
        io::ErrorKind::InvalidFilename => ErrorCode::InvalidMessage,
        io::ErrorKind::NotADirectory => ErrorCode::FilesNotDirectory,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ErrorCode::FilesDiskFull,
        io::ErrorKind::ResourceBusy | io::ErrorKind::ExecutableFileBusy => ErrorCode::FilesInUse,
        _ if is_held_open(error) => ErrorCode::FilesInUse,
        _ => ErrorCode::InternalError,
    }
}

/// Windows:別的程式開著檔案(`ERROR_SHARING_VIOLATION`、`ERROR_LOCK_VIOLATION`)。
fn is_held_open(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// 稽核用的穩定錯誤碼字串。
pub fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "internal_error".to_owned())
}

/// 記一筆 `files_action` 稽核(裝置、動作、路徑、結果;不含內容)。`files.*` 各處共用。
pub fn record_action(
    audit: &AuditLog,
    device_id: &str,
    action: &'static str,
    path: String,
    destination_path: Option<String>,
    result: String,
    size: Option<u64>,
) {
    audit.record(
        AuditEvent::FilesAction {
            device_id: device_id.to_owned(),
            action,
            path,
            destination_path,
            result,
            size,
        },
        SystemTime::now(),
    );
}

/// 資料夾內容的數量(不含資料夾本身)。
#[derive(Clone, Copy)]
pub struct TreeCounts {
    pub files: i64,
    pub directories: i64,
}

/// 遞迴掃資料夾(不跟隨 symlink),刪除、改名、搬移動手前共用。
/// 子樹裡有任何會被排除清單命中的項目就整個拒絕(`files_permission_denied`),什麼都不動。
/// `relocated` 是這個資料夾動作後的新位置:新路徑也要過檢查,否則搬到別處可能讓子項目落在排除位置。
pub fn scan_tree(scope: &FileScope, directory: &Path, relocated: Option<&Path>) -> Result<TreeCounts, ErrorCode> {
    scan_tree_or(scope, directory, relocated, ErrorCode::FilesPermissionDenied)
}

/// 同 [`scan_tree`],有受保護的項目時回 `protected`。
pub(crate) fn scan_tree_or(scope: &FileScope, directory: &Path, relocated: Option<&Path>, protected: ErrorCode) -> Result<TreeCounts, ErrorCode> {
    let mut counts = TreeCounts { files: 0, directories: 0 };
    walk_tree(scope, directory, relocated, protected, &mut |_, is_directory| {
        *(if is_directory { &mut counts.directories } else { &mut counts.files }) += 1;
    })?;
    Ok(counts)
}

/// 同 [`scan_tree_or`],每個項目交給 `found`(位置,是不是資料夾)。
pub(crate) fn walk_tree(
    scope: &FileScope,
    directory: &Path,
    relocated: Option<&Path>,
    protected: ErrorCode,
    found: &mut dyn FnMut(PathBuf, bool),
) -> Result<(), ErrorCode> {
    for child in fs::read_dir(directory).map_err(|error| io_code(&error))? {
        let child = child.map_err(|error| io_code(&error))?;
        let new_child = relocated.map(|base| base.join(child.file_name()));
        if scope.check_resolved(&child.path()).is_err() || new_child.as_ref().is_some_and(|path| scope.check_resolved(path).is_err()) {
            return Err(protected);
        }
        if child.file_type().map_err(|error| io_code(&error))?.is_dir() {
            walk_tree(scope, &child.path(), new_child.as_deref(), protected, found)?;
            found(child.path(), true);
        } else {
            found(child.path(), false);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use super::*;

    #[test]
    fn io_errors_map_to_the_same_codes_for_every_files_message() {
        assert_eq!(io_code(&Error::from(ErrorKind::ReadOnlyFilesystem)), ErrorCode::FilesPermissionDenied);
        assert_eq!(io_code(&Error::from(ErrorKind::PermissionDenied)), ErrorCode::FilesPermissionDenied);
        assert_eq!(io_code(&Error::from(ErrorKind::AlreadyExists)), ErrorCode::FilesAlreadyExists);
        assert_eq!(io_code(&Error::from(ErrorKind::NotADirectory)), ErrorCode::FilesNotDirectory);
        assert_eq!(io_code(&Error::from(ErrorKind::NotFound)), ErrorCode::FilesNotFound);
        assert_eq!(io_code(&Error::from(ErrorKind::InvalidFilename)), ErrorCode::InvalidMessage);
        for full in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            assert_eq!(io_code(&Error::from(full)), ErrorCode::FilesDiskFull);
        }
        for in_use in [ErrorKind::ResourceBusy, ErrorKind::ExecutableFileBusy] {
            assert_eq!(io_code(&Error::from(in_use)), ErrorCode::FilesInUse);
        }
        for held in [32, 33] {
            assert_eq!(io_code(&Error::from_raw_os_error(held)) == ErrorCode::FilesInUse, cfg!(windows));
        }
        assert_eq!(io_code(&Error::from(ErrorKind::Other)), ErrorCode::InternalError);
    }

    #[test]
    fn a_name_windows_cannot_have_is_seen_before_the_path_is_looked_at() {
        for name in ["CON", "nul.txt", "a?b", "a:b", "a*b", "a|b", "COM1. "] {
            assert!(has_impossible_name_on(&format!(r"C:\home\{name}"), true), "{name}");
            assert!(!has_impossible_name_on(&format!("/home/{name}"), false), "{name}");
        }
        for path in [
            r"C:\home\x.",
            r"C:\home\.ssh.",
            r"C:\home\a..b",
            r"C:\home\..",
            r"C:\",
            "a?b",
            r"C:\a?b\ok",
            r"home\CON",
        ] {
            assert!(!has_impossible_name_on(path, true), "{path}");
        }
        assert_eq!(last_name(r"C:\home/a:b\", true), Some("a:b"));
        assert_eq!(last_name("/home/a\nb", false), Some("a\nb"));
    }

    #[test]
    fn code_names_are_the_wire_strings() {
        assert_eq!(code_name(ErrorCode::FilesPermissionDenied), "files_permission_denied");
    }
}

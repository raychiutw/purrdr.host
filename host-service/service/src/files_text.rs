//! `files.text.read`／`files.text.write`(raychiutw/purrdr.host#300、ADR-0031):UTF-8、1 MiB 以內的文字檔讀取與帶版本的原子寫入。
//! 路徑一律經 `FileScope`(範圍、排除、symlink);版本是內容的 SHA-256(與 `host_files` 的版本字串同一套),
//! 所以任何方式改了內容(Agent、別的裝置)版本都會變,不會只因修改時間相同而漏掉。

use std::io::Read;
use std::path::Path;

use crate::atomic_file;
use crate::file_scope::{FileScope, ScopeError, ScopedPath};
use crate::files_api::{self, TEXT_MAXIMUM_BYTES, code_name, scope_code, scope_message};
use crate::host_files;
use crate::protocol::{ErrorCode, ErrorMessage, FilesTextRead, FilesTextReadResult, FilesTextWrite, FilesTextWriteResult, FilesTextWriteStatus, ServerMessage};

/// 失敗:對外的錯誤碼與訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    code: ErrorCode,
    message: &'static str,
    /// 太大的檔案或文字實際幾 bytes。
    size: Option<u64>,
}

fn failure(code: ErrorCode, message: &'static str) -> Failure {
    Failure { code, message, size: None }
}

fn too_large(size: u64, message: &'static str) -> Failure {
    Failure {
        size: Some(size),
        ..failure(ErrorCode::FilesTooLarge, message)
    }
}

/// 寫入的結果,連同稽核要記的 `result` 字串與大小(不含內容)。
pub struct WriteOutcome {
    pub result: Result<FilesTextWriteResult, Failure>,
    pub audit_result: String,
    pub audit_size: u64,
}

fn scope_failure(error: ScopeError) -> Failure {
    failure(scope_code(error), scope_message(error))
}

fn io_failure(error: &std::io::Error) -> Failure {
    match error.kind() {
        std::io::ErrorKind::NotFound => failure(ErrorCode::FilesNotFound, "no such file"),
        _ => failure(ErrorCode::FilesPermissionDenied, "the file could not be accessed"),
    }
}

/// 開啟已存在的一般檔案並讀完(上限 `TEXT_MAXIMUM_BYTES`,超過回 `FilesTooLarge`)。
fn read_regular_file(scope: &FileScope, scoped: &ScopedPath) -> Result<Vec<u8>, Failure> {
    // 先看類型再開檔:Windows 對資料夾 File::open 回 Access denied,不能靠開檔的錯誤分辨。
    let before = std::fs::metadata(&scoped.resolved).map_err(|error| io_failure(&error))?;
    if !before.is_file() {
        return Err(failure(ErrorCode::FilesNotFile, "path is not a regular file"));
    }
    let file = scope.open_file(scoped).map_err(scope_failure)?;
    let metadata = file.metadata().map_err(|error| io_failure(&error))?;
    if !metadata.is_file() {
        return Err(failure(ErrorCode::FilesNotFile, "path is not a regular file"));
    }
    if metadata.len() > TEXT_MAXIMUM_BYTES {
        return Err(too_large(metadata.len(), "file is larger than the text limit"));
    }
    let mut contents = Vec::new();
    (&file)
        .take(TEXT_MAXIMUM_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|error| io_failure(&error))?;
    if contents.len() as u64 > TEXT_MAXIMUM_BYTES {
        let size = file.metadata().map_or(metadata.len(), |metadata| metadata.len()).max(contents.len() as u64);
        return Err(too_large(size, "file is larger than the text limit"));
    }
    Ok(contents)
}

pub fn read(request: FilesTextRead, state_directory: &Path, home: Option<&Path>) -> Result<FilesTextReadResult, Failure> {
    let scope = FileScope::load(state_directory, home);
    let scoped = scope.resolve_existing(&request.path).map_err(scope_failure)?;
    let contents = read_regular_file(&scope, &scoped)?;
    let version = host_files::version_of(&contents);
    let size = contents.len() as i64;
    let text = String::from_utf8(contents).map_err(|_| failure(ErrorCode::FilesNotUtf8, "file is not valid UTF-8"))?;
    Ok(FilesTextReadResult {
        request_id: request.request_id,
        path: request.path,
        text,
        version,
        size,
    })
}

pub fn write(request: &FilesTextWrite, state_directory: &Path, home: Option<&Path>) -> WriteOutcome {
    let audit_size = request.text.len() as u64;
    match write_inner(request, state_directory, home) {
        Ok(result) => WriteOutcome {
            audit_result: match result.status {
                FilesTextWriteStatus::Written => "ok".to_owned(),
                _ => "version_mismatch".to_owned(),
            },
            audit_size,
            result: Ok(result),
        },
        Err(failure) => WriteOutcome {
            audit_result: code_name(failure.code),
            audit_size,
            result: Err(failure),
        },
    }
}

fn write_inner(request: &FilesTextWrite, state_directory: &Path, home: Option<&Path>) -> Result<FilesTextWriteResult, Failure> {
    if request.text.len() as u64 > TEXT_MAXIMUM_BYTES {
        return Err(too_large(request.text.len() as u64, "text is larger than the text limit"));
    }
    if request.expected_version.is_none() && files_api::has_impossible_name(&request.path) {
        return Err(failure(ErrorCode::InvalidMessage, files_api::UNUSABLE_NAME));
    }
    let scope = FileScope::load(state_directory, home);
    let scoped = scope.resolve(&request.path).map_err(scope_failure)?;
    match (&request.expected_version, scoped.exists) {
        (None, true) => return Err(failure(ErrorCode::FilesAlreadyExists, "a file or folder already exists at this path")),
        (Some(_), false) => return Err(failure(ErrorCode::FilesNotFound, "no such file")),
        (None, false) => {
            // 新增檔案:上層資料夾必須已存在,絕不替使用者建立。
            let parent_exists = scoped.resolved.parent().is_some_and(Path::is_dir);
            if !parent_exists {
                return Err(failure(ErrorCode::FilesNotFound, "the parent folder does not exist"));
            }
            let is_refused = std::fs::symlink_metadata(&scoped.resolved).is_err_and(|error| error.kind() == std::io::ErrorKind::InvalidFilename);
            if is_refused || files_api::check_new_name(&request.path).is_err() {
                return Err(failure(ErrorCode::InvalidMessage, files_api::UNUSABLE_NAME));
            }
        }
        (Some(expected), true) => {
            let current = read_regular_file(&scope, &scoped)?;
            let current_version = host_files::version_of(&current);
            if &current_version != expected {
                return Ok(FilesTextWriteResult {
                    request_id: request.request_id.clone(),
                    path: request.path.clone(),
                    status: FilesTextWriteStatus::VersionMismatch,
                    version: current_version,
                    size: current.len() as i64,
                });
            }
        }
    }
    atomic_file::write_atomically(&scoped.resolved, request.text.as_bytes()).map_err(|error| io_failure(&error))?;
    Ok(FilesTextWriteResult {
        request_id: request.request_id.clone(),
        path: request.path.clone(),
        status: FilesTextWriteStatus::Written,
        version: host_files::version_of(request.text.as_bytes()),
        size: request.text.len() as i64,
    })
}

/// 連線層入口:`files.text.read`。
pub(crate) async fn handle_read(request: FilesTextRead, state_directory: &Path, home: Option<&Path>) -> ServerMessage {
    let request_id = request.request_id.clone();
    let (state_directory, home) = (state_directory.to_owned(), home.map(Path::to_owned));
    match crate::http::blocking(move || read(request, &state_directory, home.as_deref())).await {
        Ok(result) => ServerMessage::FilesTextReadResult(result),
        Err(failure) => ServerMessage::ErrorMessage(files_api::sized_error(request_id, failure.code, failure.message, failure.size)),
    }
}

/// 連線層入口:`files.text.write`。每次寫入(含被拒與版本不符)記一筆稽核,不含內容。
/// 寫入在 blocking 執行緒跑完才回應,連線中途斷掉也不會留下半個檔(暫存檔加 rename)。
pub(crate) async fn handle_write(
    request: FilesTextWrite,
    state_directory: &Path,
    home: Option<&Path>,
    audit: &crate::audit_log::AuditLog,
    device_id: &str,
) -> ServerMessage {
    let (state_directory, home) = (state_directory.to_owned(), home.map(Path::to_owned));
    let path = request.path.clone();
    let request_id = request.request_id.clone();
    let outcome = crate::http::blocking(move || write(&request, &state_directory, home.as_deref())).await;
    let reason = outcome.result.as_ref().err().and_then(|failure| files_api::reason(failure.code, &[&path]));
    files_api::record_action(audit, device_id, "text_write", path, None, outcome.audit_result, Some(outcome.audit_size));
    match outcome.result {
        Ok(result) => ServerMessage::FilesTextWriteResult(result),
        Err(failure) => ServerMessage::ErrorMessage(ErrorMessage {
            reason,
            ..files_api::sized_error(request_id, failure.code, failure.message, failure.size)
        }),
    }
}

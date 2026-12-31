//! `files.download`(raychiutw/purrdr.host#299、ADR-0031):允許根目錄內任意一般檔案的分塊下載。
//!
//! 主機端不保留下載狀態:每塊獨立經 `FileScope` 解析、開檔、核對版本再讀,所以取消只要 app 不再送下一塊,主機沒有殘留工作或檔案。
//! 版本由檔案大小與修改時間(奈秒)組成,每塊前後各量一次,讀取途中被改也會被偵測。

use std::io::{Read, Seek, SeekFrom};
use std::time::UNIX_EPOCH;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::file_scope::{FileScope, ScopeError};
use crate::files_api::{DOWNLOAD_CHUNK_BYTES, FILE_MAXIMUM_BYTES, scope_code, scope_message};
use crate::protocol::{ErrorCode, FilesDownload, FilesDownloadResult};

/// 失敗:對外的錯誤碼與訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFailure {
    pub code: ErrorCode,
    pub message: &'static str,
    /// 太大的檔案實際幾 bytes。
    pub size: Option<u64>,
}

fn failure(code: ErrorCode, message: &'static str) -> DownloadFailure {
    DownloadFailure { code, message, size: None }
}

/// 範圍檢查失敗對應的錯誤碼與訊息(`files.*` 共用的對照在 `files_api`)。
pub fn scope_failure(error: ScopeError) -> DownloadFailure {
    failure(scope_code(error), scope_message(error))
}

/// 檔案版本:不透明字串,由大小與修改時間(奈秒)組成。
pub fn version_of(metadata: &std::fs::Metadata) -> String {
    let nanoseconds = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{}-{nanoseconds}", metadata.len())
}

fn unreadable() -> DownloadFailure {
    failure(ErrorCode::FilesPermissionDenied, "cannot read the file")
}

/// 這個檔案現在下載得了;範圍、類型與大小的規則同 `read_chunk`。
pub fn can_download(scope: &FileScope, path: &str) -> bool {
    let request = FilesDownload {
        request_id: String::new(),
        path: path.to_owned(),
        offset: 0,
        length: 0,
        version: None,
    };
    read_chunk(scope, &request).is_ok()
}

/// 讀一塊。`size` 與 `version` 是這一塊讀取當下的檔案大小與版本。
pub fn read_chunk(scope: &FileScope, request: &FilesDownload) -> Result<FilesDownloadResult, DownloadFailure> {
    let offset = u64::try_from(request.offset).map_err(|_| failure(ErrorCode::InvalidMessage, "offset must not be negative"))?;
    let length = u64::try_from(request.length).map_err(|_| failure(ErrorCode::InvalidMessage, "length must be positive"))?;
    if offset > 0 && request.version.is_none() {
        return Err(failure(ErrorCode::InvalidMessage, "version is required after the first chunk"));
    }
    let scoped = scope.resolve_existing(&request.path).map_err(scope_failure)?;
    // 先看類型再開檔:資料夾回 files_not_file,FIFO 等特殊檔案也不開(開了可能卡住)。
    let metadata = std::fs::metadata(&scoped.resolved).map_err(|_| failure(ErrorCode::FilesNotFound, "path does not exist"))?;
    if !metadata.is_file() {
        return Err(failure(ErrorCode::FilesNotFile, "path is not a regular file"));
    }
    let mut file = scope.open_file(&scoped).map_err(scope_failure)?;
    let before = file.metadata().map_err(|_| unreadable())?;
    if !before.is_file() {
        return Err(failure(ErrorCode::FilesNotFile, "path is not a regular file"));
    }
    let size = before.len();
    if size > FILE_MAXIMUM_BYTES {
        return Err(DownloadFailure {
            size: Some(size),
            ..failure(ErrorCode::FilesTooLarge, "file is larger than the host limit")
        });
    }
    let version = version_of(&before);
    if request.version.as_deref().is_some_and(|expected| expected != version) {
        return Err(failure(ErrorCode::FilesVersionMismatch, "file changed since the first chunk"));
    }
    let wanted = length.min(DOWNLOAD_CHUNK_BYTES).min(size.saturating_sub(offset));
    let mut bytes = Vec::with_capacity(wanted as usize);
    if wanted > 0 {
        file.seek(SeekFrom::Start(offset)).map_err(|_| unreadable())?;
        file.by_ref().take(wanted).read_to_end(&mut bytes).map_err(|_| unreadable())?;
    }
    // 讀的途中被改:前後版本不同就不交出可能混著新舊內容的一塊。
    let after = file.metadata().map_err(|_| unreadable())?;
    if version_of(&after) != version {
        return Err(failure(ErrorCode::FilesVersionMismatch, "file changed while reading"));
    }
    Ok(FilesDownloadResult {
        request_id: request.request_id.clone(),
        path: scoped.resolved.to_string_lossy().into_owned(),
        offset: request.offset,
        end_of_file: offset + bytes.len() as u64 >= size,
        bytes: BASE64.encode(&bytes),
        size: size as i64,
        version,
    })
}

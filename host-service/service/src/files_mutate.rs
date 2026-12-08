//! 主機檔案管理的刪除、重新命名、新增資料夾(`files.delete`、`files.rename`、`files.mkdir`;raychiutw/purrdr.host#301、ADR-0031)。
//!
//! 所有路徑一律經 `file_scope::FileScope`。這三個動作的最後一段路徑**不跟隨 symlink**:先解析上層資料夾(要在允許根目錄內、
//! 不在排除清單),再接上最後一段名稱,所以刪除或改名的是連結本身,不是它指到的東西。同名一律拒絕、不覆蓋。
//! 每個項目(批次逐項)都記一筆稽核,只記裝置、動作、路徑與結果,不記內容。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::audit_log::{AuditEvent, AuditLog};
use crate::connection::error;
use crate::file_scope::{self, FileScope, ScopeError};
use crate::protocol::{
    ClientMessage, ErrorCode, FilesDelete, FilesDeleteResult, FilesItemResult, FilesMkdir, FilesMkdirResult, FilesRename, FilesRenameResult, ServerMessage,
};

/// 處理 `files.delete`／`files.rename`／`files.mkdir`;其他訊息不會來這裡。
pub fn handle(message: ClientMessage, scope: &FileScope, audit: &AuditLog, device_id: &str) -> ServerMessage {
    let context = Context { scope, audit, device_id };
    match message {
        ClientMessage::FilesDelete(request) => context.delete(request),
        ClientMessage::FilesRename(request) => context.rename(request),
        ClientMessage::FilesMkdir(request) => context.mkdir(request),
        _ => unreachable!("files_mutate 只收 delete、rename、mkdir"),
    }
}

struct Context<'a> {
    scope: &'a FileScope,
    audit: &'a AuditLog,
    device_id: &'a str,
}

impl Context<'_> {
    fn record(&self, action: &'static str, path: &str, destination_path: Option<String>, result: &Result<(), ErrorCode>) {
        self.audit.record(
            AuditEvent::FilesAction {
                device_id: self.device_id.to_owned(),
                action,
                path: path.to_owned(),
                destination_path,
                result: match result {
                    Ok(()) => "ok".to_owned(),
                    Err(code) => code_name(*code),
                },
                size: None,
            },
            SystemTime::now(),
        );
    }

    fn delete(&self, request: FilesDelete) -> ServerMessage {
        let dry_run = request.dry_run.unwrap_or(false);
        let results = request
            .paths
            .into_iter()
            .map(|path| {
                let outcome = self.delete_one(&path, dry_run);
                let audited = outcome.as_ref().map(|_| ()).map_err(|code| *code);
                self.record(if dry_run { "delete_dry_run" } else { "delete" }, &path, None, &audited);
                match outcome {
                    Ok(counts) => FilesItemResult {
                        path,
                        ok: true,
                        error_code: None,
                        destination_path: None,
                        files: dry_run.then_some(counts.files),
                        directories: dry_run.then_some(counts.directories),
                    },
                    Err(code) => FilesItemResult {
                        path,
                        ok: false,
                        error_code: Some(code),
                        destination_path: None,
                        files: None,
                        directories: None,
                    },
                }
            })
            .collect();
        ServerMessage::FilesDeleteResult(FilesDeleteResult {
            request_id: request.request_id,
            results,
        })
    }

    fn delete_one(&self, requested: &str, dry_run: bool) -> Result<Counts, ErrorCode> {
        let entry = self.locate_entry(requested)?;
        if self.scope.is_root(&entry) {
            return Err(ErrorCode::FilesOutOfScope);
        }
        let metadata = fs::symlink_metadata(&entry).map_err(io_code)?;
        if !metadata.file_type().is_dir() {
            if !dry_run {
                // Windows 的資料夾連結要用 remove_dir。
                fs::remove_file(&entry)
                    .or_else(|first| fs::remove_dir(&entry).map_err(|_| first))
                    .map_err(io_code)?;
            }
            return Ok(Counts { files: 1, directories: 0 });
        }
        let counts = self.scan(&entry)?;
        if !dry_run {
            // remove_dir_all 遇到 symlink 只刪連結,不跟進。
            fs::remove_dir_all(&entry).map_err(io_code)?;
        }
        Ok(counts)
    }

    /// 遞迴數資料夾內容(不跟隨 symlink)。裡面有受保護的項目就整個拒絕,什麼都不刪。
    fn scan(&self, directory: &Path) -> Result<Counts, ErrorCode> {
        let mut counts = Counts { files: 0, directories: 0 };
        for child in fs::read_dir(directory).map_err(io_code)? {
            let child = child.map_err(io_code)?;
            if self.scope.check_resolved(&child.path()).is_err() {
                return Err(ErrorCode::FilesPermissionDenied);
            }
            if child.file_type().map_err(io_code)?.is_dir() {
                let inner = self.scan(&child.path())?;
                counts.files += inner.files;
                counts.directories += inner.directories + 1;
            } else {
                counts.files += 1;
            }
        }
        Ok(counts)
    }

    fn rename(&self, request: FilesRename) -> ServerMessage {
        if !is_plain_name(&request.new_name) {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "new_name must be a single plain name");
        }
        let outcome = self.rename_one(&request.path, &request.new_name);
        let audited = outcome.as_ref().map(|_| ()).map_err(|code| *code);
        self.record("rename", &request.path, outcome.as_ref().ok().cloned(), &audited);
        match outcome {
            Ok(new_path) => ServerMessage::FilesRenameResult(FilesRenameResult {
                request_id: request.request_id,
                path: request.path,
                new_path,
            }),
            Err(code) => error(Some(request.request_id), code, "files.rename failed"),
        }
    }

    fn rename_one(&self, requested: &str, new_name: &str) -> Result<String, ErrorCode> {
        let entry = self.locate_entry(requested)?;
        if self.scope.is_root(&entry) {
            return Err(ErrorCode::FilesOutOfScope);
        }
        fs::symlink_metadata(&entry).map_err(io_code)?;
        let destination = entry.parent().ok_or(ErrorCode::FilesOutOfScope)?.join(new_name);
        self.scope.check_resolved(&destination).map_err(scope_code)?;
        ensure_absent(&destination)?;
        fs::rename(&entry, &destination).map_err(io_code)?;
        Ok(destination.to_string_lossy().into_owned())
    }

    fn mkdir(&self, request: FilesMkdir) -> ServerMessage {
        let outcome = self.mkdir_one(&request.path);
        self.record("mkdir", &request.path, None, &outcome);
        match outcome {
            Ok(()) => ServerMessage::FilesMkdirResult(FilesMkdirResult {
                request_id: request.request_id,
                path: request.path,
            }),
            Err(code) => error(Some(request.request_id), code, "files.mkdir failed"),
        }
    }

    fn mkdir_one(&self, requested: &str) -> Result<(), ErrorCode> {
        let entry = self.locate_entry(requested)?;
        let parent = entry.parent().ok_or(ErrorCode::FilesOutOfScope)?;
        if !parent.is_dir() {
            return Err(ErrorCode::FilesNotDirectory);
        }
        ensure_absent(&entry)?;
        fs::create_dir(&entry).map_err(io_code)
    }

    /// 請求的路徑對應的項目本身:上層資料夾解析 symlink 並過範圍檢查,最後一段名稱不跟隨(連結就是連結)。
    fn locate_entry(&self, requested: &str) -> Result<PathBuf, ErrorCode> {
        let normalized = file_scope::normalize(requested).ok_or(ErrorCode::InvalidMessage)?;
        let name = normalized.file_name().ok_or(ErrorCode::FilesOutOfScope)?.to_owned();
        let parent = normalized.parent().ok_or(ErrorCode::FilesOutOfScope)?;
        let parent = self.scope.resolve_existing(&parent.to_string_lossy()).map_err(scope_code)?;
        let entry = parent.resolved.join(name);
        self.scope.check_resolved(&entry).map_err(scope_code)?;
        Ok(entry)
    }
}

struct Counts {
    files: i64,
    directories: i64,
}

/// 目的地不能已有任何東西(含壞掉的 symlink)。
fn ensure_absent(path: &Path) -> Result<(), ErrorCode> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ErrorCode::FilesAlreadyExists),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_code(error)),
    }
}

/// 單一名稱:不空、不是 `.`／`..`、不含任一平台的路徑分隔符號與控制字元。
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']) && !name.chars().any(char::is_control)
}

fn scope_code(error: ScopeError) -> ErrorCode {
    match error {
        ScopeError::InvalidPath => ErrorCode::InvalidMessage,
        ScopeError::OutOfScope => ErrorCode::FilesOutOfScope,
        ScopeError::NotFound => ErrorCode::FilesNotFound,
        ScopeError::PermissionDenied => ErrorCode::FilesPermissionDenied,
    }
}

fn io_code(error: std::io::Error) -> ErrorCode {
    match error.kind() {
        ErrorKind::NotFound => ErrorCode::FilesNotFound,
        ErrorKind::PermissionDenied => ErrorCode::FilesPermissionDenied,
        _ => ErrorCode::InternalError,
    }
}

fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "internal_error".to_owned())
}

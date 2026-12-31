//! 主機檔案管理的刪除、重新命名、新增資料夾(`files.delete`、`files.rename`、`files.mkdir`;raychiutw/purrdr.host#301、ADR-0031)。
//!
//! 所有路徑一律經 `file_scope::FileScope`。這三個動作的最後一段路徑**不跟隨 symlink**:先解析上層資料夾(要在允許根目錄內、
//! 不在排除清單),再接上最後一段名稱,所以刪除或改名的是連結本身,不是它指到的東西。同名而且沒有指定怎麼處理時一律拒絕、不覆蓋。
//! 每個項目(批次逐項)都記一筆稽核,只記裝置、動作、路徑與結果,不記內容。

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::audit_log::AuditLog;
use crate::file_replacement::{self, RealDisk};
use crate::file_scope::FileScope;
use crate::files_api::{self, TreeCounts, code_name, error, io_code, scope_code};
use crate::files_transfer::{self, Mode};
use crate::folder_upload_policy::{is_impossible_name, is_usable_name};
use crate::protocol::{
    ClientMessage, ErrorCode, FileConflictChoice, FileConflictResult, FilesDelete, FilesDeleteResult, FilesItemResult, FilesMkdir, FilesMkdirResult,
    FilesRename, FilesRenameResult, ServerMessage,
};

/// 處理 `files.delete`／`files.rename`;其他訊息不會來這裡。
pub fn handle(message: ClientMessage, scope: &FileScope, audit: &AuditLog, device_id: &str) -> ServerMessage {
    let context = Context { scope, audit, device_id };
    match message {
        ClientMessage::FilesDelete(request) => context.delete(request),
        ClientMessage::FilesRename(request) => context.rename(request),
        _ => unreachable!("這裡只收 delete、rename"),
    }
}

/// 處理 `files.mkdir`。`landing`:要新增的資料夾在上傳的暫存位置裡時,它最後的位置;那裡也要能放。
pub fn make_folder(request: FilesMkdir, scope: &FileScope, audit: &AuditLog, device_id: &str, landing: Option<&Path>) -> ServerMessage {
    Context { scope, audit, device_id }.mkdir(request, landing)
}

struct Context<'a> {
    scope: &'a FileScope,
    audit: &'a AuditLog,
    device_id: &'a str,
}

impl Context<'_> {
    fn record(&self, action: &'static str, path: &str, result: &Result<(), ErrorCode>) {
        files_api::record_action(
            self.audit,
            self.device_id,
            action,
            path.to_owned(),
            None,
            result.as_ref().map_or_else(|code| code_name(*code), |()| "ok".to_owned()),
            None,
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
                self.record(if dry_run { "delete_dry_run" } else { "delete" }, &path, &audited);
                match outcome {
                    Ok(counts) => FilesItemResult {
                        path,
                        ok: true,
                        error_code: None,
                        error_reason: None,
                        destination_path: None,
                        files: dry_run.then_some(counts.files),
                        directories: dry_run.then_some(counts.directories),
                        conflict: None,
                    },
                    Err(code) => FilesItemResult {
                        path,
                        ok: false,
                        error_code: Some(code),
                        error_reason: None,
                        destination_path: None,
                        files: None,
                        directories: None,
                        conflict: None,
                    },
                }
            })
            .collect();
        ServerMessage::FilesDeleteResult(FilesDeleteResult {
            request_id: request.request_id,
            results,
        })
    }

    fn delete_one(&self, requested: &str, dry_run: bool) -> Result<TreeCounts, ErrorCode> {
        let entry = self.scope.resolve_entry(requested).map_err(scope_code)?;
        if self.scope.is_root(&entry) {
            return Err(ErrorCode::FilesOutOfScope);
        }
        let metadata = fs::symlink_metadata(&entry).map_err(|error| io_code(&error))?;
        if !metadata.file_type().is_dir() {
            if !dry_run {
                // Windows 的資料夾連結要用 remove_dir。
                fs::remove_file(&entry)
                    .or_else(|first| fs::remove_dir(&entry).map_err(|_| first))
                    .map_err(|error| io_code(&error))?;
            }
            return Ok(TreeCounts { files: 1, directories: 0 });
        }
        let counts = files_api::scan_tree(self.scope, &entry, None)?;
        if !dry_run {
            // remove_dir_all 遇到 symlink 只刪連結,不跟進。
            fs::remove_dir_all(&entry).map_err(|error| io_code(&error))?;
        }
        Ok(counts)
    }

    fn rename(&self, request: FilesRename) -> ServerMessage {
        if !is_plain_name(&request.new_name) {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "new_name must be a single plain name");
        }
        let outcome = self.rename_one(&request.path, &request.new_name, request.on_conflict);
        let (new_path, conflict) = outcome.as_ref().map_or((None, None), |(new_path, conflict)| (new_path.clone(), *conflict));
        files_api::record_action(
            self.audit,
            self.device_id,
            "rename",
            request.path.clone(),
            new_path,
            files_transfer::audit_result(outcome.as_ref().err().copied(), conflict),
            None,
        );
        match outcome {
            Ok((new_path, conflict)) => ServerMessage::FilesRenameResult(FilesRenameResult {
                request_id: request.request_id,
                new_path: new_path.unwrap_or_else(|| request.path.clone()),
                path: request.path,
                conflict,
            }),
            Err(code) => files_api::error_about(request.request_id, code, "files.rename failed", &request.path),
        }
    }

    /// 新的路徑(略過時沒有)與同名的處理結果。
    fn rename_one(
        &self,
        requested: &str,
        new_name: &str,
        on_conflict: Option<FileConflictChoice>,
    ) -> Result<(Option<String>, Option<FileConflictResult>), ErrorCode> {
        let missing = |code| files_api::blame_name(code, requested);
        let entry = self.scope.resolve_entry(requested).map_err(|error| missing(scope_code(error)))?;
        if self.scope.is_root(&entry) {
            return Err(ErrorCode::FilesOutOfScope);
        }
        let metadata = fs::symlink_metadata(&entry).map_err(|error| missing(io_code(&error)))?;
        if is_impossible_name(new_name, cfg!(windows)) {
            return Err(ErrorCode::InvalidMessage);
        }
        if metadata.is_dir() && file_replacement::holds_stage(self.scope.state_directory(), &entry) {
            return Err(ErrorCode::FilesInUse);
        }
        let destination = entry.parent().ok_or(ErrorCode::FilesOutOfScope)?.join(new_name);
        self.scope.check_resolved(&destination).map_err(scope_code)?;
        if !is_usable_name(new_name, cfg!(windows)) {
            return Err(ErrorCode::InvalidMessage);
        }
        if on_conflict.is_some() {
            let mut landing = None;
            let conflict = files_transfer::put(self.scope, Mode::Move, &entry, &metadata, &destination, on_conflict, &RealDisk, &mut landing)?;
            return Ok((landing.map(|path| path.to_string_lossy().into_owned()), conflict));
        }
        if metadata.file_type().is_dir() {
            // 子樹裡有受保護項目(含改名後會落在排除位置的)就整個拒絕,否則改名可繞過排除清單。
            files_api::scan_tree(self.scope, &entry, Some(&destination))?;
        }
        ensure_absent(&destination)?;
        fs::rename(&entry, &destination).map_err(|error| io_code(&error))?;
        Ok((Some(destination.to_string_lossy().into_owned()), None))
    }

    fn mkdir(&self, request: FilesMkdir, landing: Option<&Path>) -> ServerMessage {
        let outcome = self.mkdir_one(&request.path, landing);
        self.record("mkdir", &request.path, &outcome);
        match outcome {
            Ok(()) => ServerMessage::FilesMkdirResult(FilesMkdirResult {
                request_id: request.request_id,
                path: request.path,
            }),
            Err(code) => files_api::error_about(request.request_id, code, "files.mkdir failed", &request.path),
        }
    }

    fn mkdir_one(&self, requested: &str, landing: Option<&Path>) -> Result<(), ErrorCode> {
        if files_api::has_impossible_name(requested) {
            return Err(ErrorCode::InvalidMessage);
        }
        if let Some(landing) = landing {
            self.scope.check_resolved(landing).map_err(scope_code)?;
        }
        let entry = self.scope.resolve_entry(requested).map_err(scope_code)?;
        files_api::check_new_name(requested)?;
        let parent = entry.parent().ok_or(ErrorCode::FilesOutOfScope)?;
        if !parent.is_dir() {
            return Err(ErrorCode::FilesNotDirectory);
        }
        ensure_absent(&entry)?;
        fs::create_dir(&entry).map_err(|error| io_code(&error))
    }
}

/// 目的地不能已有任何東西(含壞掉的 symlink)。
fn ensure_absent(path: &Path) -> Result<(), ErrorCode> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ErrorCode::FilesAlreadyExists),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_code(&error)),
    }
}

/// 單一名稱:不空、不是 `.`／`..`、不含任一平台的路徑分隔符號與控制字元。
pub(crate) fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']) && !name.chars().any(char::is_control)
}

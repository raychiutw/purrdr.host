//! 主機檔案管理 `files.move`／`files.copy`(raychiutw/purrdr.host#302、ADR-0031)。
//!
//! 規則:
//! - 來源與目的資料夾都要在允許的根目錄內(可在不同根目錄);來源取「連結本身」(不跟隨 symlink),根目錄本身不能搬、不能複製。
//! - 目的已有同名項目一律 `files_already_exists`,不覆蓋、不合併;資料夾不能搬／複製進自己底下(回 `files_out_of_scope`)。
//! - 複製資料夾遞迴;遇 symlink 只複製連結本身,複製完成後連結實際指到哪都要還在允許的根目錄內,否則整項失敗。
//!   樹裡落在排除清單的項目(`.ssh`、`.env` 等)對 app 而言不存在,複製時略過。
//! - 複製先寫到目的資料夾內的暫存項目,全部完成才改成最終名稱;任何失敗都清掉暫存,不留半成品。
//! - 搬移先 rename;跨磁碟(`CrossesDevices`)退化為複製後刪來源。刪來源失敗時,檔案／連結回復目的(來源仍完整);
//!   資料夾可能已被刪一部分,此時保留完整的目的、回報失敗,資料不會遺失。
//! - 批次逐項處理、逐項回報,一項失敗不影響其他項;每項各進稽核一筆(`files_action`),不含內容。

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::audit_log::{AuditEvent, AuditLog};
use crate::file_scope::{self, FileScope, ScopeError};
use crate::host_files;
use crate::protocol::{ErrorCode, FilesCopyResult, FilesItemResult, FilesMoveResult, ServerMessage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Move,
    Copy,
}

impl Mode {
    fn action(self) -> &'static str {
        match self {
            Mode::Move => "move",
            Mode::Copy => "copy",
        }
    }
}

/// 一個項目的結果。`error` 為 `None` 表示成功;`destination` 成功時是實際落地的路徑,失敗時是原本要去的路徑(算得出來才有,只供稽核)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub path: String,
    pub destination: Option<PathBuf>,
    pub error: Option<ErrorCode>,
}

type Failure = ErrorCode;
type Rename<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// 連線層的入口:執行、逐項稽核、組出回應。
pub fn handle(
    mode: Mode,
    request_id: String,
    paths: &[String],
    destination_directory: &str,
    scope: &FileScope,
    audit: &AuditLog,
    device_id: &str,
) -> ServerMessage {
    let outcomes = transfer(scope, mode, paths, destination_directory);
    for outcome in &outcomes {
        audit.record(
            AuditEvent::FilesAction {
                device_id: device_id.to_owned(),
                action: mode.action(),
                path: outcome.path.clone(),
                destination_path: outcome.destination.as_ref().map(|path| path.to_string_lossy().into_owned()),
                result: outcome.error.map_or_else(|| "ok".to_owned(), error_name),
                size: None,
            },
            SystemTime::now(),
        );
    }
    let results = outcomes
        .into_iter()
        .map(|outcome| FilesItemResult {
            path: outcome.path,
            ok: outcome.error.is_none(),
            destination_path: outcome
                .error
                .is_none()
                .then(|| outcome.destination.map(|path| path.to_string_lossy().into_owned()))
                .flatten(),
            error_code: outcome.error,
            files: None,
            directories: None,
        })
        .collect();
    match mode {
        Mode::Move => ServerMessage::FilesMoveResult(FilesMoveResult { request_id, results }),
        Mode::Copy => ServerMessage::FilesCopyResult(FilesCopyResult { request_id, results }),
    }
}

fn error_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "internal_error".to_owned())
}

pub fn transfer(scope: &FileScope, mode: Mode, paths: &[String], destination_directory: &str) -> Vec<Outcome> {
    transfer_with(scope, mode, paths, destination_directory, &|from, to| std::fs::rename(from, to))
}

/// 同 `transfer`,但 rename 由呼叫端提供(測試用它模擬跨磁碟與其他失敗)。
pub fn transfer_with(scope: &FileScope, mode: Mode, paths: &[String], destination_directory: &str, rename: Rename) -> Vec<Outcome> {
    let directory = resolve_destination(scope, destination_directory);
    paths
        .iter()
        .map(|requested| {
            let mut outcome = Outcome {
                path: requested.clone(),
                destination: None,
                error: None,
            };
            let result = match &directory {
                Ok(directory) => run(scope, mode, requested, directory, rename, &mut outcome.destination),
                Err(code) => Err(*code),
            };
            if let Err(code) = result {
                outcome.error = Some(code);
            }
            outcome
        })
        .collect()
}

fn scope_code(error: ScopeError) -> ErrorCode {
    match error {
        ScopeError::InvalidPath => ErrorCode::InvalidMessage,
        ScopeError::OutOfScope => ErrorCode::FilesOutOfScope,
        ScopeError::NotFound => ErrorCode::FilesNotFound,
        ScopeError::PermissionDenied => ErrorCode::FilesPermissionDenied,
    }
}

fn io_code(error: &io::Error) -> ErrorCode {
    match error.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => ErrorCode::FilesPermissionDenied,
        ErrorKind::NotFound => ErrorCode::FilesNotFound,
        ErrorKind::AlreadyExists => ErrorCode::FilesAlreadyExists,
        ErrorKind::NotADirectory => ErrorCode::FilesNotDirectory,
        _ => ErrorCode::InternalError,
    }
}

fn resolve_destination(scope: &FileScope, requested: &str) -> Result<PathBuf, Failure> {
    let scoped = scope.resolve_existing(requested).map_err(scope_code)?;
    let metadata = std::fs::symlink_metadata(&scoped.resolved).map_err(|error| io_code(&error))?;
    if metadata.is_dir() {
        Ok(scoped.resolved)
    } else {
        Err(ErrorCode::FilesNotDirectory)
    }
}

/// 來源本身(不跟隨最後一段的 symlink):上層資料夾解析後接上名稱。
fn locate_source(scope: &FileScope, requested: &str) -> Result<PathBuf, Failure> {
    let normalized = file_scope::normalize(requested).ok_or(ErrorCode::InvalidMessage)?;
    let name = normalized.file_name().ok_or(ErrorCode::FilesOutOfScope)?.to_owned();
    let parent = normalized.parent().and_then(Path::to_str).ok_or(ErrorCode::FilesOutOfScope)?;
    let parent = scope.resolve_existing(parent).map_err(scope_code)?;
    let source = parent.resolved.join(name);
    scope.check_resolved(&source).map_err(scope_code)?;
    if scope.is_root(&source) {
        return Err(ErrorCode::FilesOutOfScope);
    }
    Ok(source)
}

fn run(scope: &FileScope, mode: Mode, requested: &str, directory: &Path, rename: Rename, attempted: &mut Option<PathBuf>) -> Result<(), Failure> {
    let source = locate_source(scope, requested)?;
    let metadata = std::fs::symlink_metadata(&source).map_err(|error| io_code(&error))?;
    let name = source.file_name().ok_or(ErrorCode::FilesOutOfScope)?.to_owned();
    let target = directory.join(name);
    *attempted = Some(target.clone());
    if metadata.is_dir() && host_files::is_under_or_same(directory, &source) {
        return Err(ErrorCode::FilesOutOfScope);
    }
    if exists(&target) {
        return Err(ErrorCode::FilesAlreadyExists);
    }
    match mode {
        Mode::Copy => copy_item(scope, &source, &target),
        Mode::Move => match rename(&source, &target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::CrossesDevices => {
                copy_item(scope, &source, &target)?;
                remove_source(&source, &metadata, &target)
            }
            Err(error) => Err(io_code(&error)),
        },
    }
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// 跨磁碟搬移的最後一步:刪來源。
fn remove_source(source: &Path, metadata: &std::fs::Metadata, target: &Path) -> Result<(), Failure> {
    let is_directory = metadata.is_dir();
    let removed = if is_directory {
        std::fs::remove_dir_all(source)
    } else {
        std::fs::remove_file(source)
    };
    match removed {
        Ok(()) => Ok(()),
        Err(error) => {
            if !is_directory {
                // 單一檔案／連結刪不掉就是整個沒動,回復目的,來源仍完整。
                remove_any(target);
            }
            Err(io_code(&error))
        }
    }
}

fn remove_any(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 複製到目的資料夾內的暫存項目,全部成功(含 symlink 檢查)才改成最終名稱。
fn copy_item(scope: &FileScope, source: &Path, target: &Path) -> Result<(), Failure> {
    let directory = target.parent().ok_or(ErrorCode::FilesOutOfScope)?;
    let stage = directory.join(format!(
        ".purrdr-transfer-{}-{}",
        std::process::id(),
        STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = stage_copy(scope, source, &stage).and_then(|()| {
        if exists(target) {
            return Err(ErrorCode::FilesAlreadyExists);
        }
        std::fs::rename(&stage, target).map_err(|error| io_code(&error))
    });
    if result.is_err() {
        remove_any(&stage);
    }
    result
}

fn stage_copy(scope: &FileScope, source: &Path, stage: &Path) -> Result<(), Failure> {
    let mut links = Vec::new();
    copy_entry(scope, source, stage, &mut links)?;
    // 連結等整棵樹都複製完才檢查:連結的目標可能是稍後才複製的項目。
    for (link, target) in links {
        check_link(scope, &link, &target)?;
    }
    Ok(())
}

fn copy_entry(scope: &FileScope, source: &Path, destination: &Path, links: &mut Vec<(PathBuf, PathBuf)>) -> Result<(), Failure> {
    let metadata = std::fs::symlink_metadata(source).map_err(|error| io_code(&error))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let link_target = std::fs::read_link(source).map_err(|error| io_code(&error))?;
        make_symlink(source, &link_target, destination).map_err(|error| io_code(&error))?;
        links.push((destination.to_owned(), link_target));
    } else if file_type.is_dir() {
        std::fs::create_dir(destination).map_err(|error| io_code(&error))?;
        for entry in std::fs::read_dir(source).map_err(|error| io_code(&error))? {
            let entry = entry.map_err(|error| io_code(&error))?;
            let child = entry.path();
            match scope.check_resolved(&child) {
                Ok(()) => {}
                Err(ScopeError::NotFound) => continue,
                Err(error) => return Err(scope_code(error)),
            }
            copy_entry(scope, &child, &destination.join(entry.file_name()), links)?;
        }
    } else if file_type.is_file() {
        std::fs::copy(source, destination).map_err(|error| io_code(&error))?;
    } else {
        return Err(ErrorCode::FilesNotFile);
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(_source: &Path, target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_symlink(source: &Path, target: &Path, link: &Path) -> io::Result<()> {
    if std::fs::metadata(source).map(|metadata| metadata.is_dir()).unwrap_or(false) {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// 剛建好的連結實際指到哪:存在就看真實路徑;懸空(目標還不存在)則目標不能含 `..`(無法可靠判斷),且落點要在根目錄內。
fn check_link(scope: &FileScope, link: &Path, target: &Path) -> Result<(), Failure> {
    let outside = ErrorCode::FilesOutOfScope;
    match std::fs::canonicalize(link) {
        Ok(real) => {
            let real = host_files::without_verbatim_prefix(&real).ok_or(outside)?;
            scope.check_resolved(&real).map_err(|_| outside)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if target.components().any(|component| matches!(component, std::path::Component::ParentDir)) {
                return Err(outside);
            }
            let base = link.parent().ok_or(outside)?;
            let landing = base.join(target);
            scope.resolve(landing.to_str().ok_or(outside)?).map(|_| ()).map_err(|_| outside)
        }
        Err(_) => Err(outside),
    }
}

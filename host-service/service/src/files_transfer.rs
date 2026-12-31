//! 主機檔案管理 `files.move`／`files.copy`(raychiutw/purrdr.host#302、ADR-0031)。
//!
//! 規則:
//! - 來源與目的資料夾都要在允許的根目錄內(可在不同根目錄);來源取「連結本身」(不跟隨 symlink),根目錄本身不能搬、不能複製。
//! - 目的已有同名項目而且沒有指定怎麼處理時一律 `files_already_exists`,不覆蓋、不合併;指定的處理在 `file_replacement`;資料夾不能搬／複製進自己底下(回 `files_out_of_scope`)。
//! - 複製資料夾遞迴;遇 symlink 只複製連結本身,複製完成後連結實際指到哪都要還在允許的根目錄內,否則整項失敗。
//!   樹裡落在排除清單的項目(`.ssh`、`.env` 等)對 app 而言不存在,複製時略過。
//! - 複製先寫到目的資料夾內的暫存項目,全部完成才改成最終名稱;任何失敗都清掉暫存,不留半成品。
//! - 搬移先 rename;跨磁碟(`CrossesDevices`)退化為複製後刪來源。刪來源失敗時,檔案／連結回復目的(來源仍完整);
//!   資料夾可能已被刪一部分,此時保留完整的目的、回報失敗,資料不會遺失。
//! - 批次逐項處理、逐項回報,一項失敗不影響其他項;每項各進稽核一筆(`files_action`),不含內容。

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::audit_log::AuditLog;
use crate::file_replacement::{self, Disk, Incoming, MAXIMUM_PLACEMENTS, RealDisk, Replacement};
use crate::file_scope::{FileScope, ScopeError};
use crate::files_api::{self, code_name, io_code, scope_code};
use crate::host_files;
use crate::protocol::{ErrorCode, FileConflictChoice, FileConflictResult, FilesCopyResult, FilesItemResult, FilesMoveResult, ServerMessage};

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
    /// 遇到同名項目而且指定了怎麼處理時的結果;略過時沒有 `destination`。
    pub conflict: Option<FileConflictResult>,
}

type Failure = ErrorCode;
type Rename<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// 給 `transfer_with`:只換掉改名。
struct RenamedBy<'a>(Rename<'a>);

impl Disk for RenamedBy<'_> {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        (self.0)(from, to)
    }
}

/// 一次 `files.move`／`files.copy` 要做的事。
#[derive(Debug)]
pub struct Transfer {
    pub mode: Mode,
    pub request_id: String,
    pub paths: Vec<String>,
    pub destination_directory: String,
    pub on_conflict: Option<FileConflictChoice>,
}

/// 稽核紀錄的 result。
pub(crate) fn audit_result(error: Option<ErrorCode>, conflict: Option<FileConflictResult>) -> String {
    match (error, conflict) {
        (Some(code), _) => code_name(code),
        (None, Some(FileConflictResult::Replaced)) => "replaced".to_owned(),
        (None, Some(FileConflictResult::KeptBoth)) => "kept_both".to_owned(),
        (None, Some(FileConflictResult::Skipped)) => "skipped".to_owned(),
        (None, Some(FileConflictResult::Unrecognized) | None) => "ok".to_owned(),
    }
}

/// 連線層的入口:執行、逐項稽核、組出回應。
pub fn handle(transfer: Transfer, scope: &FileScope, audit: &AuditLog, device_id: &str) -> ServerMessage {
    let Transfer {
        mode,
        request_id,
        paths,
        destination_directory,
        on_conflict,
    } = transfer;
    let outcomes = transfer_on(scope, mode, &paths, &destination_directory, on_conflict, &RealDisk);
    for outcome in &outcomes {
        files_api::record_action(
            audit,
            device_id,
            mode.action(),
            outcome.path.clone(),
            outcome.destination.as_ref().map(|path| path.to_string_lossy().into_owned()),
            audit_result(outcome.error, outcome.conflict),
            None,
        );
    }
    let results = outcomes
        .into_iter()
        .map(|outcome| FilesItemResult {
            ok: outcome.error.is_none(),
            destination_path: outcome
                .error
                .is_none()
                .then(|| outcome.destination.map(|path| path.to_string_lossy().into_owned()))
                .flatten(),
            error_code: outcome.error,
            error_reason: outcome
                .error
                .and_then(|code| files_api::reason_about_existing(code, &[&outcome.path, &destination_directory])),
            files: None,
            directories: None,
            conflict: outcome.conflict,
            deleted: None,
            remaining: None,
            path: outcome.path,
        })
        .collect();
    match mode {
        Mode::Move => ServerMessage::FilesMoveResult(FilesMoveResult { request_id, results }),
        Mode::Copy => ServerMessage::FilesCopyResult(FilesCopyResult { request_id, results }),
    }
}

/// 沒有指定同名怎麼處理,rename 由呼叫端提供(測試用它模擬跨磁碟與其他失敗)。
pub fn transfer_with(scope: &FileScope, mode: Mode, paths: &[String], destination_directory: &str, rename: Rename) -> Vec<Outcome> {
    transfer_on(scope, mode, paths, destination_directory, None, &RenamedBy(rename))
}

pub fn transfer_on(
    scope: &FileScope,
    mode: Mode,
    paths: &[String],
    destination_directory: &str,
    on_conflict: Option<FileConflictChoice>,
    disk: &dyn Disk,
) -> Vec<Outcome> {
    let directory = resolve_destination(scope, destination_directory);
    let mut landed = Vec::new();
    paths
        .iter()
        .map(|requested| {
            let mut outcome = Outcome {
                path: requested.clone(),
                destination: None,
                error: None,
                conflict: None,
            };
            let result = match &directory {
                Ok(directory) => run(scope, mode, requested, directory, on_conflict, disk, &landed, &mut outcome.destination),
                Err(code) => Err(*code),
            };
            match result {
                Ok(conflict) => {
                    outcome.conflict = conflict;
                    landed.extend(outcome.destination.clone());
                }
                Err(code) => outcome.error = Some(code),
            }
            outcome
        })
        .collect()
}

fn resolve_destination(scope: &FileScope, requested: &str) -> Result<PathBuf, Failure> {
    let scoped = scope
        .resolve_existing(requested)
        .map_err(|error| files_api::blame_name(scope_code(error), requested))?;
    let metadata = std::fs::symlink_metadata(&scoped.resolved).map_err(|error| io_code(&error))?;
    if metadata.is_dir() {
        Ok(scoped.resolved)
    } else {
        Err(ErrorCode::FilesNotDirectory)
    }
}

/// 來源本身;允許的根目錄不能搬也不能複製。
fn locate_source(scope: &FileScope, requested: &str) -> Result<PathBuf, Failure> {
    let source = scope
        .resolve_entry(requested)
        .map_err(|error| files_api::blame_name(scope_code(error), requested))?;
    if scope.is_root(&source) {
        return Err(ErrorCode::FilesOutOfScope);
    }
    Ok(source)
}

/// `landed`:這一批前面的項目放到的位置;要取代的是它們時就拒絕,不然兩個來源都搬走了只剩一個。
#[allow(clippy::too_many_arguments)]
fn run(
    scope: &FileScope,
    mode: Mode,
    requested: &str,
    directory: &Path,
    on_conflict: Option<FileConflictChoice>,
    disk: &dyn Disk,
    landed: &[PathBuf],
    attempted: &mut Option<PathBuf>,
) -> Result<Option<FileConflictResult>, Failure> {
    let source = locate_source(scope, requested)?;
    let metadata = std::fs::symlink_metadata(&source).map_err(|error| files_api::blame_name(io_code(&error), requested))?;
    if mode == Mode::Move && metadata.is_dir() && file_replacement::holds_stage(scope.state_directory(), &source) {
        return Err(ErrorCode::FilesInUse);
    }
    let name = source.file_name().ok_or(ErrorCode::FilesOutOfScope)?.to_owned();
    let target = directory.join(name);
    *attempted = Some(target.clone());
    if metadata.is_dir() && host_files::is_under_or_same(directory, &source) {
        return Err(ErrorCode::FilesOutOfScope);
    }
    // 目的本身不能落在排除位置(搬進 .config 的 gh 之類)。
    scope.check_resolved(&target).map_err(scope_code)?;
    if on_conflict == Some(FileConflictChoice::Replace) && landed.iter().any(|earlier| file_replacement::is_same_entry(earlier, &target)) {
        return Err(ErrorCode::FilesAlreadyExists);
    }
    put(scope, mode, &source, &metadata, &target, on_conflict, disk, attempted)
}

/// 把 `source` 放到 `target`(已過範圍檢查),同名照 `on_conflict`。`attempted` 改成實際的落點,略過時清空。
#[allow(clippy::too_many_arguments)]
pub(crate) fn put(
    scope: &FileScope,
    mode: Mode,
    source: &Path,
    metadata: &std::fs::Metadata,
    target: &Path,
    on_conflict: Option<FileConflictChoice>,
    disk: &dyn Disk,
    attempted: &mut Option<PathBuf>,
) -> Result<Option<FileConflictResult>, Failure> {
    let mut tries = if on_conflict.is_some() { MAXIMUM_PLACEMENTS } else { 1 };
    loop {
        tries -= 1;
        match put_once(scope, mode, source, metadata, target, on_conflict, disk, attempted) {
            Err(ErrorCode::FilesAlreadyExists) if tries > 0 => {}
            result => return result,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn put_once(
    scope: &FileScope,
    mode: Mode,
    source: &Path,
    metadata: &std::fs::Metadata,
    target: &Path,
    on_conflict: Option<FileConflictChoice>,
    disk: &dyn Disk,
    attempted: &mut Option<PathBuf>,
) -> Result<Option<FileConflictResult>, Failure> {
    let incoming = Incoming {
        source: Some(source),
        is_directory: metadata.is_dir(),
        source_stays: mode == Mode::Copy,
    };
    let (landing, conflict) = file_replacement::place(scope, incoming, target, on_conflict)?.into_parts();
    attempted.clone_from(&landing);
    let Some(target) = landing else { return Ok(conflict) };
    if mode == Mode::Move && metadata.is_dir() {
        // 搬移不略過任何東西:子樹有受保護項目(含搬完會落在排除位置的)就整個拒絕,否則搬移可繞過排除清單。
        files_api::scan_tree(scope, source, Some(&target))?;
    }
    if conflict == Some(FileConflictResult::Replaced) {
        let mut replacement = Replacement::begin(scope, &target, (mode == Mode::Move).then_some(source))?;
        let replaced = prepare(scope, mode, source, &mut replacement, disk).and_then(|()| replacement.put_in_place(scope, disk));
        replacement.tidy(disk);
        return Ok(replaced?.then_some(FileConflictResult::Replaced));
    }
    let land: Rename = if on_conflict.is_some() {
        &|from, to| disk.rename_new(from, to)
    } else {
        &|from, to| disk.rename(from, to)
    };
    let finish: Rename = if on_conflict.is_some() { land } else { &rename_if_absent };
    match mode {
        Mode::Copy => copy_item(scope, source, &target, disk, finish)?,
        Mode::Move => match land(source, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::CrossesDevices => {
                copy_item(scope, source, &target, disk, finish)?;
                let folder = target.parent().ok_or(ErrorCode::FilesOutOfScope)?;
                if let Err(error) = disk.sync_tree(&target).and_then(|()| disk.sync_folder(folder)) {
                    file_replacement::remove_any(&target);
                    return Err(io_code(&error));
                }
                remove_source(source, metadata, &target)?;
            }
            Err(error) => return Err(io_code(&error)),
        },
    }
    Ok(conflict)
}

fn prepare(scope: &FileScope, mode: Mode, source: &Path, replacement: &mut Replacement, disk: &dyn Disk) -> Result<(), Failure> {
    if mode == Mode::Move {
        match disk.rename(source, replacement.stage()) {
            Err(error) if error.kind() == ErrorKind::CrossesDevices => replacement.source_is_elsewhere()?,
            renamed => return renamed.map_err(|error| io_code(&error)),
        }
    }
    stage_copy(scope, source, replacement.stage(), disk)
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
                file_replacement::remove_any(target);
            }
            Err(io_code(&error))
        }
    }
}

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn rename_if_absent(from: &Path, to: &Path) -> io::Result<()> {
    if file_replacement::exists(to) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

/// 複製到目的資料夾內的暫存項目,全部成功(含 symlink 檢查)才以 `finish` 改成最終名稱。
fn copy_item(scope: &FileScope, source: &Path, target: &Path, disk: &dyn Disk, finish: Rename) -> Result<(), Failure> {
    let directory = target.parent().ok_or(ErrorCode::FilesOutOfScope)?;
    let stage = directory.join(format!(
        ".purrdr-transfer-{}-{}",
        std::process::id(),
        STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = stage_copy(scope, source, &stage, disk).and_then(|()| finish(&stage, target).map_err(|error| io_code(&error)));
    if result.is_err() {
        file_replacement::remove_any(&stage);
    }
    result
}

fn stage_copy(scope: &FileScope, source: &Path, stage: &Path, disk: &dyn Disk) -> Result<(), Failure> {
    let mut links = Vec::new();
    copy_entry(scope, source, stage, disk, &mut links)?;
    // 連結等整棵樹都複製完才檢查:連結的目標可能是稍後才複製的項目。
    for (link, target) in links {
        check_link(scope, &link, &target)?;
    }
    Ok(())
}

fn copy_entry(scope: &FileScope, source: &Path, destination: &Path, disk: &dyn Disk, links: &mut Vec<(PathBuf, PathBuf)>) -> Result<(), Failure> {
    let metadata = std::fs::symlink_metadata(source).map_err(|error| io_code(&error))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let link_target = std::fs::read_link(source).map_err(|error| io_code(&error))?;
        make_symlink(source, &link_target, destination).map_err(|error| io_code(&error))?;
        links.push((destination.to_owned(), link_target));
    } else if file_type.is_dir() {
        std::fs::create_dir(destination).map_err(|error| io_code(&error))?;
        let staged = file_replacement::staged_in(scope.state_directory(), source);
        for entry in std::fs::read_dir(source).map_err(|error| io_code(&error))? {
            let entry = entry.map_err(|error| io_code(&error))?;
            let child = entry.path();
            if staged.iter().any(|name| entry.file_name() == name.as_str()) {
                continue;
            }
            match scope.check_resolved(&child) {
                Ok(()) => {}
                Err(ScopeError::NotFound) => continue,
                Err(error) => return Err(scope_code(error)),
            }
            copy_entry(scope, &child, &destination.join(entry.file_name()), disk, links)?;
        }
    } else if file_type.is_file() {
        disk.copy(source, destination).map_err(|error| io_code(&error))?;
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
